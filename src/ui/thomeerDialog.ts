import { paneNote } from "./modal";
import { runThomeerFit, type ThomeerResult, type ThomeerSampleFit } from "../ipc";
import { attachPlot, limitCounts, openingLimits, plotAxis, PlotCanvas, SAMPLE_BOX_TOP, type Viewport } from "./plotCanvas";
import { recordProcess } from "../processLog";
import { buildWellScope } from "./wellScope";

/** Thomeer Pc hyperbola fitting (Wave B item 8, increment 2 — MICP side). Fits
 *  Bv = Bv∞·exp(−G/log10(Pc/Pd)) per plug over the scoped wells' imported SCAL Pc
 *  points (Bv = φ·(1−Sw)) and shows the per-plug parameter table, the Pc–Bv curve QC
 *  plot for the selected plug, and the Pd–G plane used for Thomeer-class rock typing. */
export async function buildThomeerContent(
  setStatus: (text: string) => void,
): Promise<{ el: HTMLElement; dispose: () => void }> {
  const scope = await buildWellScope();

  const content = document.createElement("div");
  content.className = "mc-dialog";
  content.appendChild(scope.el);

  const runBtn = document.createElement("button");
  runBtn.type = "button";
  runBtn.textContent = "Fit Thomeer";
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
    "One pore system per plug (multi-modal stacking is a later increment). Needs imported SCAL Pc " +
    "points with plug porosity — Bv = φ·(1−Sw). Pc is standardized to Hg-air equivalent (×367/σcosθ " +
    "from the import's fluid system) so plugs from different lab systems share one Pd–G plane; " +
    "'(raw)' rows lack a recorded σcosθ and fit unconverted. G typ. 0.1–1, lower = better sorted. " +
    "Swanson k constants are literature values — verify before field release.";
  content.appendChild(hint);

  // One handle for the plots currently on screen. Each run replaces the results, so the previous
  // render's resize observers are released first rather than stacking one set per fit.
  let detachPlots: (() => void) | null = null;

  runBtn.addEventListener("click", async () => {
    const wellIds = scope.getWellIds();
    if (wellIds.length === 0) {
      setStatus("No wells in scope — pick a group, pin/select wells, or choose All");
      return;
    }
    runBtn.disabled = true;
    statusLine.textContent = "Fitting…";
    const t0 = performance.now();
    try {
      const res = await runThomeerFit(scope.backend());
      const ms = Math.round(performance.now() - t0);
      detachPlots?.();
      detachPlots = null;
      if (res.error) {
        statusLine.textContent = `Failed: ${res.error}`;
        results.innerHTML = "";
      } else {
        const skipNote = res.skipped > 0 ? ` (${res.skipped} plug(s) skipped — no φ or too few points)` : "";
        statusLine.textContent = `${res.fits.length} plug(s) fitted${skipNote} • ${ms} ms`;
        recordProcess("RockType", `Thomeer fit: ${res.fits.length} plug(s)${skipNote}`);
        detachPlots = renderThomeer(results, res);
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
      detachPlots?.();
      scope.dispose();
    },
  };
}

function renderThomeer(host: HTMLElement, res: ThomeerResult): () => void {
  host.innerHTML = "";
  let selected = 0;

  // Per-plug parameter table; a row click selects the plug for the QC plot.
  const table = document.createElement("table");
  table.className = "mc-table";
  const head = document.createElement("tr");
  for (const h of ["Well", "Sample", "Depth", "φ", "k mD", "System", "Pd psi", "G", "Bv∞", "R²", "n", "Swanson k"]) {
    const th = document.createElement("th");
    th.textContent = h;
    head.appendChild(th);
  }
  table.appendChild(head);

  const pcCanvas = document.createElement("canvas");
  pcCanvas.className = "mc-hist mc-xy plot-canvas";
  const pdgCanvas = document.createElement("canvas");
  // Both axes of the Pd-G plane are data, so it is a crossplot and is marked as one: it stays
  // roughly square instead of filling a wide pane. The Pc curve above it is read left to right
  // against a single axis and is free to fill.
  pdgCanvas.className = "mc-hist mc-xy mc-hist-plane plot-canvas";

  const bodyRows: HTMLTableRowElement[] = [];
  // Wired once the canvases are in the pane: a plot is drawn at the size it has there.
  let plots: Array<{ redraw: () => void; dispose: () => void }> = [];
  const redraw = () => {
    bodyRows.forEach((tr, i) => tr.classList.toggle("ml-diag", i === selected));
    plots.forEach((plot) => plot.redraw());
  };
  res.fits.forEach((f, i) => {
    const tr = document.createElement("tr");
    tr.style.cursor = "pointer";
    const cells = [
      f.well_name,
      f.sample_no != null ? String(f.sample_no) : "—",
      f.depth != null ? f.depth.toFixed(1) : "—",
      Number.isFinite(f.poro) ? f.poro.toFixed(3) : "—",
      f.perm != null && Number.isFinite(f.perm) ? f.perm.toFixed(1) : "—",
      // "(raw)" = no σcosθ recorded on the points → Pc NOT standardized to Hg-air.
      (f.system ?? "—") + (f.standardized ? "" : " (raw)"),
      // ⚠ = Pd pinned at a search bound (entry-truncated curve) — an artifact.
      f.pd.toFixed(2) + (f.pd_at_bound ? " ⚠" : ""),
      f.g.toFixed(3),
      f.bv_inf.toFixed(4),
      f.r2.toFixed(3),
      String(f.n),
      f.swanson_k != null && Number.isFinite(f.swanson_k) ? f.swanson_k.toFixed(1) : "—",
    ];
    for (const c of cells) {
      const td = document.createElement("td");
      td.textContent = c;
      tr.appendChild(td);
    }
    if (f.pd_at_bound) {
      tr.title = "Pd pinned at a search bound — the curve is entry-truncated or barely invaded; treat Pd as unresolved.";
    }
    tr.addEventListener("click", () => {
      selected = i;
      redraw();
    });
    bodyRows.push(tr);
    table.appendChild(tr);
  });
  host.appendChild(table);

  const cap1 = document.createElement("div");
  cap1.className = "mc-hist-caption";
  cap1.textContent = "Selected plug: Bv against Pc";
  host.appendChild(cap1);
  host.appendChild(pcCanvas);

  const cap2 = document.createElement("div");
  cap2.className = "mc-hist-caption";
  cap2.textContent = "Pd-G plane, all plugs";
  queueMicrotask(() => cap2.after(paneNote("The upper plot is the chosen plug with its fitted curve and its entry pressure; the lower one is every plug by entry pressure and pore geometrical factor, the chosen one ringed. Click a row of the table to choose a plug.")));
  host.appendChild(cap2);
  host.appendChild(pdgCanvas);

  // Each reads the live `selected`. Ctrl+wheel zooms, a drag pans, a double-click gives the
  // opening window again. The pane no longer caps at the form-column width, so these canvases
  // really do change size, and each is drawn again when it does.
  plots = [
    attachPlot(pcCanvas, (view) => drawPcCurve(pcCanvas, res.fits[selected], view)),
    attachPlot(pdgCanvas, (view) => drawPdG(pdgCanvas, res.fits, selected, view)),
  ];
  redraw();
  return attachAll(plots.map((plot) => plot.dispose));
}

/** Collapse several detachers into one, so a caller holds a single handle per render. */
function attachAll(detachers: Array<() => void>): () => void {
  return () => {
    for (const d of detachers) d();
  };
}

/** The selected plug: bulk volume occupied against capillary pressure (a decade axis), with
 *  the fitted curve and the entry pressure marked. */
function drawPcCurve(canvas: HTMLCanvasElement, fit: ThomeerSampleFit | undefined, view: Viewport | null): PlotCanvas | null {
  if (!fit) return null;
  const pc = fit.scatter.map(([p]) => p);
  const bv = fit.scatter.map(([, b]) => b);
  const ox = openingLimits([...pc, ...fit.curve.map(([p]) => p)], true);
  if (!ox) return null;
  const top = Math.max(...bv, fit.bv_inf) * 1.05 || 1;
  const plot = new PlotCanvas(
    canvas,
    plotAxis("capillary pressure (psi)", view?.xMin ?? ox[0], view?.xMax ?? ox[1], true),
    plotAxis("bulk volume occupied (v/v)", view?.yMin ?? 0, view?.yMax ?? top),
    { top: SAMPLE_BOX_TOP.xy },
  );
  plot.drawFrame();
  plot.drawVMarker(fit.pd, plot.theme.text, "Pd");
  plot.drawScatter(pc, bv, plot.theme.series1, 1.8);
  plot.drawLine(fit.curve.filter(([p]) => p > 0), plot.theme.accent, 2);
  plot.drawSampleBox(limitCounts(pc, bv, plot.x, plot.y));
  return plot;
}

/** Every plug by its entry pressure (a decade axis) and its pore geometrical factor; the
 *  selected plug is ringed. */
function drawPdG(canvas: HTMLCanvasElement, fits: ThomeerSampleFit[], selected: number, view: Viewport | null): PlotCanvas | null {
  const pd = fits.map((f) => f.pd);
  const g = fits.map((f) => f.g);
  const ox = openingLimits(pd, true, 0.2);
  if (!ox) return null;
  const plot = new PlotCanvas(
    canvas,
    plotAxis("entry pressure Pd (psi)", view?.xMin ?? ox[0], view?.xMax ?? ox[1], true),
    plotAxis("pore geometrical factor G", view?.yMin ?? 0, view?.yMax ?? Math.max(...g, 1) * 1.1),
    { top: SAMPLE_BOX_TOP.xy },
  );
  plot.drawFrame();
  plot.drawScatter(pd, g, plot.theme.series1, 2.4);
  const chosen = fits[selected];
  if (chosen && chosen.pd > 0) {
    const [px, py] = plot.toPx(chosen.pd, chosen.g);
    if (plot.inPlot(px, py)) {
      const { ctx } = plot;
      ctx.fillStyle = plot.theme.accent;
      ctx.strokeStyle = plot.theme.accent;
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.arc(px, py, 4, 0, Math.PI * 2);
      ctx.fill();
      ctx.beginPath();
      ctx.arc(px, py, 7, 0, Math.PI * 2);
      ctx.stroke();
    }
  }
  plot.drawSampleBox(limitCounts(pd, g, plot.x, plot.y));
  return plot;
}
