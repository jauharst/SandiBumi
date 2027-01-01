import type { BlindPlot } from "../ipc";
import { setStatus } from "../state";
import {
  attachResizeRedraw,
  attachScatterTooltip,
  attachZoomPan,
  FACIES_PALETTE,
  fitCanvasBackingStore,
  limitCounts,
  PlotCanvas,
  SAMPLE_BOX_TOP,
  type LimitCounts,
  type Viewport,
  type ViewportRef,
} from "./plotCanvas";
import { buildImageExportButtons } from "./plotExport";
import { renderPlotToPaperSvg } from "./svgExport";

/**
 * The two pictures of an ML score, drawn on the application's own plot canvas.
 *
 * Jauhar, 2027-01-01, on the first version (two small SVG drawings with a sentence under each):
 * *"For xplot and histogram, put grid with different background color, also adjustable scale ...
 * instead of sentence, use box style for samples showed in xplot or histogram"*. They are built
 * on `PlotCanvas` so that a plot in the ML pane is the plot every other pane has, and cannot come
 * to differ from it: the gridded plot area on its own ground, Ctrl+wheel to zoom, drag to pan,
 * double-click for the automatic scale, and the sample box above the top right corner. The typed
 * limits under each plot are the same viewport the mouse moves.
 */

/** Per-well colour for the crossplot. Reads from the app's own facies palette so a well keeps a
 *  recognisable colour beside the facies tracks, and cycles rather than running out. */
export function wellColor(i: number): string {
  return FACIES_PALETTE[i % FACIES_PALETTE.length];
}

/** A number with its sign always shown, for an error: which way a model misses is the reading. */
export const fmtSigned = (v: number): string =>
  (v > 0 ? "+" : "") + (Math.abs(v) >= 5e-5 || v === 0 ? v.toFixed(4) : v.toExponential(1));

const PLOT_ATTR = "data-ml-plot";
const disposers = new WeakMap<Element, () => void>();

/** Ends every live plot under `root`. A plot listens on the window (a pan is finished wherever the
 *  mouse is let go) and watches its own size, so a host is cleared through this and never by
 *  emptying it alone. */
export function disposeMlPlots(root: Element): void {
  root.querySelectorAll(`[${PLOT_ATTR}]`).forEach((el) => {
    disposers.get(el)?.();
    disposers.delete(el);
  });
}

type Rect = { x0: number; y0: number; w: number; h: number };
type Drawn = { plot: PlotCanvas; box: Rect } | null;

/** The limits of both axes as fields, over the viewport the mouse moves. */
function buildScaleFields(
  getPlot: () => PlotCanvas | null,
  view: ViewportRef,
  redraw: () => void,
): { el: HTMLElement; sync: () => void } {
  const el = document.createElement("div");
  el.className = "ml-plot-scale";
  const num = (label: string): HTMLInputElement => {
    const i = document.createElement("input");
    i.type = "number";
    i.step = "any";
    i.className = "form-control ml-scale-num";
    i.setAttribute("aria-label", label);
    return i;
  };
  const tag = (text: string): HTMLElement => {
    const s = document.createElement("span");
    s.className = "ml-scale-tag";
    s.textContent = text;
    return s;
  };
  const xMin = num("X axis, lower limit");
  const xMax = num("X axis, upper limit");
  const yMin = num("Y axis, lower limit");
  const yMax = num("Y axis, upper limit");
  const auto = document.createElement("button");
  auto.type = "button";
  auto.className = "btn";
  auto.textContent = "Auto";
  auto.title = "Back to the automatic scale (double-click the plot does the same)";
  el.append(tag("X"), xMin, tag("to"), xMax, tag("Y"), yMin, tag("to"), yMax, auto);

  const read = (i: HTMLInputElement): number => (i.value.trim() === "" ? NaN : Number(i.value));
  const apply = (): void => {
    const v = [xMin, xMax, yMin, yMax].map(read);
    xMax.setCustomValidity("");
    yMax.setCustomValidity("");
    if (!v.every(Number.isFinite)) return;
    // Two limits that are not a range are refused at the field, with the reason, and the plot
    // keeps the scale it had.
    const bad = !(v[0] < v[1]) ? xMax : !(v[2] < v[3]) ? yMax : null;
    if (bad) {
      bad.setCustomValidity("The upper limit must be above the lower limit.");
      bad.reportValidity();
      return;
    }
    view.current = { xMin: v[0], xMax: v[1], yMin: v[2], yMax: v[3] };
    redraw();
  };
  for (const i of [xMin, xMax, yMin, yMax]) i.addEventListener("change", apply);
  auto.addEventListener("click", () => {
    view.current = null;
    redraw();
  });

  const show = (v: number): string => String(Number(v.toPrecision(4)));
  const sync = (): void => {
    const p = getPlot();
    if (!p) return;
    const set = (i: HTMLInputElement, v: number): void => {
      if (document.activeElement !== i) i.value = show(v);
    };
    set(xMin, p.x.min);
    set(xMax, p.x.max);
    set(yMin, p.y.min);
    set(yMax, p.y.max);
  };
  return { el, sync };
}

/** Canvas, scale fields, export buttons, zoom and pan, hover readout: everything the two plots
 *  share. `draw` paints one canvas at one viewport and is also what the vector export replays. */
function buildShell(opts: {
  draw: (canvas: HTMLCanvasElement, view: ViewportRef) => Drawn;
  axes: "both" | "x";
  hit: (plot: PlotCanvas, px: number, py: number) => string[] | null;
  boxLines: () => string[];
  exportName: string;
  label: string;
}): HTMLElement {
  const el = document.createElement("div");
  el.className = "ml-plot";
  el.setAttribute(PLOT_ATTR, "");
  const canvas = document.createElement("canvas");
  canvas.className = "plot-canvas ml-plot-canvas";
  canvas.setAttribute("role", "img");
  canvas.setAttribute("aria-label", opts.label);
  const view: ViewportRef = { current: null };
  let drawn: Drawn = null;

  const redraw = (): void => {
    fitCanvasBackingStore(canvas);
    drawn = opts.draw(canvas, view);
    scale.sync();
  };
  const scale = buildScaleFields(() => drawn?.plot ?? null, view, redraw);
  const exportBar = buildImageExportButtons(
    () => canvas,
    opts.exportName,
    setStatus,
    (scope) => (drawn ? renderPlotToPaperSvg(drawn.plot.width, drawn.plot.height, (c) => opts.draw(c, view)?.plot ?? null, scope) : null),
    undefined,
    undefined,
    () => ({ wellIds: [], curves: [] }),
  );
  exportBar.classList.add("ml-chart-export");
  const foot = document.createElement("div");
  foot.className = "ml-plot-foot";
  foot.append(scale.el, exportBar);
  el.append(canvas, foot);

  const offs = [
    attachZoomPan({ canvas, getPlot: () => drawn?.plot ?? null, view, redraw, axes: opts.axes }),
    attachResizeRedraw(canvas, redraw),
    attachScatterTooltip(canvas, (px, py) => {
      if (!drawn) return null;
      const b = drawn.box;
      if (px >= b.x0 && px <= b.x0 + b.w && py >= b.y0 && py <= b.y0 + b.h) return opts.boxLines();
      return drawn.plot.inPlot(px, py) ? opts.hit(drawn.plot, px, py) : null;
    }),
  ];
  disposers.set(el, () => offs.forEach((off) => off()));
  // The first paint, as soon as the caller has put the element where it goes. Not left to the
  // size watcher alone: that paints through an animation frame, which a window in the background
  // does not get.
  queueMicrotask(redraw);
  return el;
}

/**
 * Predicted against measured, coloured by well, with the 1:1 line.
 *
 * **One range on both axes, in a square plot area**, so the dashed line starts at 45 degrees: two
 * axes scaled apart would draw a model that reads high everywhere as a perfect fit. A zoom keeps
 * the two spans equal; typed limits are the user's own and may not.
 *
 * **The box counts what is drawn over the rows in all.** The plot may hold a sample of the rows
 * (`total` is every row), so the upper cell is the drawn rows inside the limits and the numbers
 * around the box are drawn rows past each limit; the hover over the box says so in words.
 */
export function buildXyPlot(spec: {
  actual: (number | null)[];
  pred: (number | null)[];
  wellOf: string[];
  wells: string[];
  labelOf?: (well: string) => string;
  yTitle: string;
  total: number;
  exportName: string;
}): HTMLElement {
  const xs: number[] = [];
  const ys: number[] = [];
  const colors: string[] = [];
  const who: string[] = [];
  for (let i = 0; i < spec.actual.length; i++) {
    const x = spec.actual[i];
    const y = spec.pred[i];
    if (x == null || y == null || !Number.isFinite(x) || !Number.isFinite(y)) continue;
    xs.push(x);
    ys.push(y);
    const w = spec.wellOf[i] ?? "";
    colors.push(wellColor(Math.max(0, spec.wells.indexOf(w))));
    who.push(spec.labelOf?.(w) ?? w);
  }
  let lo = Infinity;
  let hi = -Infinity;
  for (let i = 0; i < xs.length; i++) {
    lo = Math.min(lo, xs[i], ys[i]);
    hi = Math.max(hi, xs[i], ys[i]);
  }
  const pad = (hi - lo) * 0.05 || 1e-6;
  const a = lo - pad;
  const b = hi + pad;
  let counts: LimitCounts | null = null;

  return buildShell({
    axes: "both",
    exportName: spec.exportName,
    label: `Crossplot of ${spec.yTitle} against measured, ${xs.length.toLocaleString()} points`,
    draw: (canvas, view) => {
      if (xs.length === 0) return null;
      const v = view.current;
      const plot = new PlotCanvas(
        canvas,
        { label: "measured", min: v?.xMin ?? a, max: v?.xMax ?? b, log: false, invert: false },
        { label: spec.yTitle, min: v?.yMin ?? a, max: v?.yMax ?? b, log: false, invert: false },
        // The plot's margins are left 52 and bottom 34. A right margin of top + 34 - 52 makes the
        // two sums equal, so a square canvas holds a square plot area.
        { top: SAMPLE_BOX_TOP.xy, right: SAMPLE_BOX_TOP.xy - 18 },
      );
      plot.drawFrame();
      const d0 = Math.min(plot.x.min, plot.y.min);
      const d1 = Math.max(plot.x.max, plot.y.max);
      plot.drawLine([[d0, d0], [d1, d1]], plot.theme.text, 1, [4, 3]);
      plot.ctx.save();
      plot.ctx.globalAlpha = 0.62;
      plot.drawScatter(xs, ys, colors, 1.9);
      plot.ctx.restore();
      counts = { ...limitCounts(xs, ys, plot.x, plot.y), total: spec.total };
      return { plot, box: plot.drawSampleBox(counts) };
    },
    boxLines: () => {
      if (!counts) return [];
      const lines = [
        `${counts.shown.toLocaleString()} drawn inside the axis limits`,
        `${counts.total.toLocaleString()} rows in all`,
      ];
      if (xs.length < spec.total) {
        lines.push(`the plot draws ${xs.length.toLocaleString()} of them, evenly spaced`);
      }
      lines.push("around the box: drawn rows past each limit");
      return lines;
    },
    hit: (plot, px, py) => {
      let best = -1;
      let bestD = 81; // 9 px, squared: beyond that the pointer is not on a point
      for (let i = 0; i < xs.length; i++) {
        const [qx, qy] = plot.toPx(xs[i], ys[i]);
        const d = (qx - px) * (qx - px) + (qy - py) * (qy - py);
        if (d < bestD) {
          bestD = d;
          best = i;
        }
      }
      if (best < 0) return null;
      return [who[best], `measured ${xs[best].toFixed(4)}`, `predicted ${ys[best].toFixed(4)}`];
    },
  });
}

/**
 * Counts for the sample box of a histogram that arrives already binned.
 *
 * A bin is inside the window when its centre is. The rows the backend left out of every bin
 * (`below`, `above`) are past the ends whatever the window, so `shown + left + right` is every row.
 */
export function binnedLimitCounts(hist: BlindPlot["hist"], xMin: number, xMax: number): LimitCounts {
  const n = hist.counts.length;
  const bw = n > 0 ? (hist.hi - hist.lo) / n : 0;
  const c: LimitCounts = { shown: 0, total: 0, left: hist.below ?? 0, right: hist.above ?? 0, above: null, below: null };
  for (let i = 0; i < n; i++) {
    const mid = hist.lo + (i + 0.5) * bw;
    if (mid < xMin) c.left += hist.counts[i];
    else if (mid > xMax) c.right += hist.counts[i];
    else c.shown += hist.counts[i];
  }
  c.total = c.shown + c.left + c.right;
  return c;
}

/**
 * Predicted minus measured over EVERY row. The dashed line is zero; the solid one is the mean
 * error, so a model that reads high or low everywhere shows as the two lines apart.
 *
 * **The window never leaves the binned range.** The rows past it are counted and not binned, so
 * an axis pulled further out would show empty room where there are rows; the window is held
 * inside the range and those rows are the numbers beside the sample box.
 */
export function buildErrorHistPlot(spec: { plot: BlindPlot; bias: number | null; exportName: string }): HTMLElement {
  const { lo, hi, counts } = spec.plot.hist;
  const n = counts.length;
  const bw = n > 0 ? (hi - lo) / n : 0;
  const peak = Math.max(...counts, 1);
  let box: LimitCounts | null = null;

  return buildShell({
    axes: "x",
    exportName: spec.exportName,
    label: `Histogram of predicted minus measured, ${spec.plot.total.toLocaleString()} rows`,
    draw: (canvas, view) => {
      if (n === 0 || !(hi > lo)) return null;
      const v = view.current;
      if (v) {
        // Held inside the binned range, keeping the width of the window where it fits.
        const span = Math.min(v.xMax - v.xMin, hi - lo);
        const x0 = Math.min(Math.max(v.xMin, lo), hi - span);
        view.current = { ...v, xMin: x0, xMax: x0 + span, yMin: Math.max(0, v.yMin) } as Viewport;
      }
      const w = view.current;
      const plot = new PlotCanvas(
        canvas,
        { label: "predicted − measured", min: w?.xMin ?? lo, max: w?.xMax ?? hi, log: false, invert: false },
        { label: "samples", min: w?.yMin ?? 0, max: w?.yMax ?? peak * 1.06, log: false, invert: false },
        // The taller margin of the crossplot beside it, so the two plot areas start level.
        { top: SAMPLE_BOX_TOP.xy },
      );
      plot.drawFrame();
      const { ctx } = plot;
      const r = plot.plotRect;
      ctx.save();
      ctx.beginPath();
      ctx.rect(r.x0, r.y0, r.w, r.h);
      ctx.clip();
      ctx.fillStyle = plot.theme.text;
      ctx.globalAlpha = 0.7;
      for (let i = 0; i < n; i++) {
        if (!counts[i]) continue;
        const [xa, yTop] = plot.toPx(lo + i * bw, counts[i]);
        const [xb, yBase] = plot.toPx(lo + (i + 1) * bw, 0);
        ctx.fillRect(xa + 0.5, yTop, Math.max(1, xb - xa - 1), yBase - yTop);
      }
      ctx.restore();
      // Zero is a plain line and the mean error a labelled marker: the gap between them is the
      // reading, and the label is what used to be a sentence under the plot.
      plot.drawLine([[0, plot.y.min], [0, plot.y.max]], plot.theme.text, 1);
      if (spec.bias != null) plot.drawVMarker(spec.bias, plot.theme.accent, "mean error");
      box = binnedLimitCounts(spec.plot.hist, plot.x.min, plot.x.max);
      return { plot, box: plot.drawSampleBox(box) };
    },
    boxLines: () => {
      if (!box) return [];
      return [
        `${box.shown.toLocaleString()} rows inside the axis limits`,
        `${box.total.toLocaleString()} rows in all`,
        "beside the box: rows past each end of the axis",
      ];
    },
    hit: (plot, px, py) => {
      const [dx] = plot.toData(px, py);
      const i = Math.floor((dx - lo) / bw);
      if (i < 0 || i >= n) return null;
      const from = lo + i * bw;
      return [`${fmtSigned(from)} to ${fmtSigned(from + bw)}`, `${counts[i].toLocaleString()} samples`];
    },
  });
}
