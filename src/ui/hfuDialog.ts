import { runHfuCluster, type HfuMethod, type HfuResult } from "../ipc";
import { attachPlot, faciesColor, limitCounts, openingLimits, plotAxis, PlotCanvas, SAMPLE_BOX_TOP, type Viewport } from "./plotCanvas";
import { recordProcess } from "../processLog";
import { buildWellScope } from "./wellScope";
import { formRow, paneNote } from "./modal";

/** Hydraulic Flow Unit clustering (Wave B item 8, increment 2 — data-driven rock typing). Reads
 *  the scoped wells' core φ-k, computes FZI = 0.0314·√(k/φ)/(φ/(1−φ)), and partitions log10(FZI)
 *  into HFUs (Ward exact min-variance, or histogram antimodes). Shows the per-HFU table, the
 *  RQI–φz unit-slope crossplot coloured by HFU, and the log10-FZI histogram with the cluster cuts. */
export async function buildHfuContent(
  setStatus: (text: string) => void,
): Promise<{ el: HTMLElement; dispose: () => void }> {
  const scope = await buildWellScope();

  const content = document.createElement("div");
  content.className = "mc-dialog";
  content.appendChild(scope.el);

  const kInput = document.createElement("input");
  kInput.type = "number";
  kInput.min = "2";
  kInput.max = "12";
  kInput.step = "1";
  kInput.value = "5";
  // A field takes the themed class, or it is drawn as the browser's own white box.
  kInput.className = "form-control";
  kInput.style.maxWidth = "72px";

  const methodSel = document.createElement("select");
  methodSel.className = "form-control";
  methodSel.style.maxWidth = "240px"; // two short options: as wide as its longest, not as the pane
  for (const [val, label] of [
    ["ward", "Ward (min-variance)"],
    ["histogram", "Histogram (antimodes)"],
  ] as const) {
    const o = document.createElement("option");
    o.value = val;
    o.textContent = label;
    methodSel.appendChild(o);
  }

  content.appendChild(
    formRow("HFUs (K)", kInput, "Target number of hydraulic flow units (2–12). Capped to the distinct FZI levels present."),
  );
  content.appendChild(
    formRow("Method", methodSel, "Ward = exact minimum-variance partition. Histogram = boundaries at the log-FZI histogram valleys."),
  );

  const runBtn = document.createElement("button");
  runBtn.type = "button";
  runBtn.textContent = "Cluster HFUs";
  runBtn.classList.add("primary");
  const statusLine = document.createElement("div");
  statusLine.className = "mc-status";
  const runRow = document.createElement("div");
  runRow.className = "mc-run-row";
  runRow.append(runBtn, statusLine);
  content.appendChild(runRow);

  const results = document.createElement("div");
  results.className = "mc-results";
  content.appendChild(results);

  const hint = document.createElement("div");
  hint.className = "mc-chain-note pane-note";
  hint.textContent =
    "Clusters the core φ-k cloud (routine core analysis) — not log curves — so the HFU boundaries " +
    "come from the data, unlike the fixed GHE bins in the Rock Typing module. HFU 1 = lowest FZI " +
    "(poorest). Each HFU gets the Amaefule perm transform k = 1014.24·FZI_gm²·φ³/(1−φ)²; its R² " +
    "(log-k) shows how tightly that one FZI_gm reproduces the members' measured k. Import core data first.";
  content.appendChild(hint);

  // Cleanup for the current render's canvas resize observers (replaced on each run, run on dispose).
  let detachRender: (() => void) | null = null;

  runBtn.addEventListener("click", async () => {
    const wellIds = scope.getWellIds();
    if (wellIds.length === 0) {
      setStatus("No wells in scope — pick a group, pin/select wells, or choose All");
      return;
    }
    const k = Math.round(Number(kInput.value));
    if (!Number.isFinite(k) || k < 2) {
      setStatus("HFUs (K) must be at least 2");
      return;
    }
    const method = methodSel.value as HfuMethod;
    runBtn.disabled = true;
    statusLine.textContent = "Clustering…";
    const t0 = performance.now();
    try {
      const res = await runHfuCluster(scope.backend(), k, method);
      const ms = Math.round(performance.now() - t0);
      // Tear down the previous render's resize observers before replacing the results DOM.
      detachRender?.();
      detachRender = null;
      if (res.error) {
        statusLine.textContent = `Failed: ${res.error}`;
        results.innerHTML = "";
      } else {
        const skipNote = res.skipped > 0 ? `, ${res.skipped} plug(s) skipped` : "";
        statusLine.textContent = `${res.clusters.length} HFU(s) from ${res.n_plugs} plug(s)${skipNote} • ${ms} ms`;
        recordProcess("RockType", `HFU cluster (${res.method}): ${res.clusters.length} unit(s), ${res.n_plugs} plug(s)`);
        detachRender = renderHfu(results, res, res.clusters.length < k);
      }
    } catch (e) {
      statusLine.textContent = `Failed: ${e}`;
    } finally {
      runBtn.disabled = false;
    }
  });

  return {
    el: content,
    dispose: () => {
      detachRender?.();
      scope.dispose();
    },
  };
}

/** Renders the results and returns a cleanup that detaches the plots' resize observers. */
function renderHfu(host: HTMLElement, res: HfuResult, fellShort: boolean): () => void {
  host.innerHTML = "";
  let selected = -1; // -1 = none highlighted

  if (res.note) {
    // The warning colour is for a run that gave fewer units than were asked for. The note that
    // only names which criterion ran is information, and is drawn dim like any other.
    const note = document.createElement("div");
    note.className = fellShort ? "mc-chain-note" : "sm-hint";
    if (fellShort) note.style.color = "var(--warn)";
    note.textContent = `Note: ${res.note}`;
    host.appendChild(note);
  }

  const table = document.createElement("table");
  table.className = "mc-table";
  const head = document.createElement("tr");
  for (const h of ["", "HFU", "n", "FZI min", "FZI max", "FZI gm", "φ mean", "k(φ) R²"]) {
    const th = document.createElement("th");
    th.textContent = h;
    head.appendChild(th);
  }
  table.appendChild(head);

  const rqiCanvas = document.createElement("canvas");
  rqiCanvas.className = "mc-hist mc-xy plot-canvas";
  const histCanvas = document.createElement("canvas");
  histCanvas.className = "mc-hist mc-strip plot-canvas";

  const bodyRows: HTMLTableRowElement[] = [];
  // Wired once the canvases are in the pane: a plot is drawn at the size it has there.
  let plots: Array<{ redraw: () => void; dispose: () => void }> = [];
  const redraw = () => {
    bodyRows.forEach((tr, i) => tr.classList.toggle("ml-diag", i === selected));
    plots.forEach((plot) => plot.redraw());
  };

  res.clusters.forEach((c, i) => {
    const tr = document.createElement("tr");
    tr.style.cursor = "pointer";
    // Colour swatch matching the plots.
    const swatchTd = document.createElement("td");
    const sw = document.createElement("span");
    sw.style.display = "inline-block";
    sw.style.width = "0.8rem";
    sw.style.height = "0.8rem";
    sw.style.borderRadius = "2px";
    sw.style.background = faciesColor(c.hfu - 1);
    swatchTd.appendChild(sw);
    tr.appendChild(swatchTd);

    const cells = [
      String(c.hfu),
      String(c.n),
      c.fzi_min.toFixed(3),
      c.fzi_max.toFixed(3),
      c.fzi_gm.toFixed(3),
      c.poro_mean.toFixed(3),
      c.perm_r2.toFixed(3),
    ];
    for (const cell of cells) {
      const td = document.createElement("td");
      td.textContent = cell;
      tr.appendChild(td);
    }
    tr.addEventListener("click", () => {
      selected = selected === i ? -1 : i;
      redraw();
    });
    bodyRows.push(tr);
    table.appendChild(tr);
  });
  host.appendChild(table);

  const cap1 = document.createElement("div");
  cap1.className = "mc-hist-caption";
  cap1.textContent = "RQI against the porosity index, by flow unit";
  host.appendChild(cap1);
  host.appendChild(rqiCanvas);

  const cap2 = document.createElement("div");
  cap2.className = "mc-hist-caption";
  cap2.textContent = "Flow zone indicator, with the cuts between units";
  host.appendChild(cap2);
  host.appendChild(histCanvas);
  host.appendChild(paneNote("Both axes of the first plot are decade axes, and each flow unit has a line of slope one at its mean flow zone indicator. Click a row of the table to keep one unit bright."));

  // Each reads the live `selected`. Ctrl+wheel zooms, a drag pans, a double-click gives the
  // opening window again; the histogram keeps its count axis.
  plots = [
    attachPlot(rqiCanvas, (view) => drawRqiPhiz(rqiCanvas, res, selected, view)),
    attachPlot(histCanvas, (view) => drawFziHist(histCanvas, res, selected, view), { axes: "x" }),
  ];
  redraw();
  return () => plots.forEach((plot) => plot.dispose());
}

/** RQI against the normalised porosity index on two decade axes, coloured by flow unit, with
 *  one unit-slope line per flow unit at its mean flow zone indicator. */
function drawRqiPhiz(canvas: HTMLCanvasElement, res: HfuResult, selected: number, view: Viewport | null): PlotCanvas | null {
  const xs = res.points.map((p) => p.phiz);
  const ys = res.points.map((p) => p.rqi);
  // Room of 0.15 of a decade round the data, so a flow unit's line is seen past its own plugs.
  const ox = openingLimits(xs, true, 0.15);
  const oy = openingLimits(ys, true, 0.15);
  if (!ox || !oy) return null;
  const plot = new PlotCanvas(
    canvas,
    plotAxis("normalised porosity index", view?.xMin ?? ox[0], view?.xMax ?? ox[1], true),
    plotAxis("RQI (µm)", view?.yMin ?? oy[0], view?.yMax ?? oy[1], true),
    { top: SAMPLE_BOX_TOP.xy },
  );
  plot.drawFrame();
  const { ctx } = plot;
  const chosen = selected >= 0 ? res.clusters[selected]?.hfu : undefined;

  // RQI = FZI x the porosity index: a straight line of slope one on two decade axes.
  for (const c of res.clusters) {
    const dim = chosen !== undefined && chosen !== c.hfu;
    ctx.globalAlpha = dim ? 0.25 : 0.9;
    plot.drawLine([[plot.x.min, c.fzi_gm * plot.x.min], [plot.x.max, c.fzi_gm * plot.x.max]], faciesColor(c.hfu - 1), dim ? 1 : 2);
  }
  // The plugs of the other flow units first and faint, the chosen unit's over them.
  for (const front of [false, true]) {
    const part = res.points.filter((p) => (chosen === undefined || chosen === p.hfu) === front);
    ctx.globalAlpha = front ? 1 : 0.2;
    plot.drawScatter(part.map((p) => p.phiz), part.map((p) => p.rqi), part.map((p) => faciesColor(p.hfu - 1)), front ? 2.4 : 1.6);
  }
  ctx.globalAlpha = 1;
  plot.drawSampleBox(limitCounts(xs, ys, plot.x, plot.y));
  return plot;
}

/** Histogram of the flow zone indicator on a decade axis, each bar in the colour of the flow
 *  unit its middle falls in, with the cuts between units. The bars are counted over the whole
 *  range of the data whatever the window shows. */
function drawFziHist(canvas: HTMLCanvasElement, res: HfuResult, selected: number, view: Viewport | null): PlotCanvas | null {
  const fzi = res.points.map((p) => p.fzi);
  const logs = fzi.filter((v) => v > 0).map((v) => Math.log10(v));
  // The window opens on the smallest and the largest value themselves, so every plug that is
  // in a bar is inside the axis; one value alone gets half a decade either side.
  const ends = openingLimits(fzi, true, 0);
  if (!ends) return null;
  const open = ends[1] > ends[0] ? ends : openingLimits(fzi, true, 0.5)!;
  const xmin = Math.log10(open[0]);
  const xmax = Math.log10(open[1]);
  // Same clamp as the backend histogram_boundaries (8..40) so bars and cut lines share resolution.
  const bins = Math.min(40, Math.max(8, Math.round(Math.sqrt(logs.length))));
  const width = (xmax - xmin) / bins;
  const counts = new Array<number>(bins).fill(0);
  for (const x of logs) counts[Math.min(bins - 1, Math.floor((x - xmin) / width))]++;
  const cuts = res.boundaries.map((b) => Math.log10(b));
  // The flow unit (counted from one) whose interval holds x: one more than the cuts at or below it.
  const hfuAt = (x: number) => 1 + cuts.filter((b) => x >= b).length;
  const chosen = selected >= 0 ? res.clusters[selected]?.hfu : undefined;

  const plot = new PlotCanvas(
    canvas,
    plotAxis("flow zone indicator (µm)", view?.xMin ?? open[0], view?.xMax ?? open[1], true),
    plotAxis("plugs", 0, Math.max(...counts, 1) * 1.05),
    { top: SAMPLE_BOX_TOP.x },
  );
  plot.drawFrame();
  const { ctx } = plot;
  const r = plot.plotRect;
  ctx.save();
  ctx.beginPath();
  ctx.rect(r.x0, r.y0, r.w, r.h);
  ctx.clip();
  for (let b = 0; b < bins; b++) {
    if (counts[b] === 0) continue;
    const hfu = hfuAt(xmin + (b + 0.5) * width);
    const [x0, y1] = plot.toPx(Math.pow(10, xmin + b * width), counts[b]);
    const [x1, y0] = plot.toPx(Math.pow(10, xmin + (b + 1) * width), 0);
    ctx.fillStyle = faciesColor(hfu - 1);
    ctx.globalAlpha = chosen !== undefined && chosen !== hfu ? 0.25 : 0.9;
    ctx.fillRect(x0 + 0.5, y1, Math.max(1, x1 - x0 - 1), y0 - y1);
  }
  ctx.restore();
  for (const b of res.boundaries) plot.drawVMarker(b, plot.theme.warn);
  plot.drawSampleBox(limitCounts(fzi, null, plot.x, null));
  return plot;
}
