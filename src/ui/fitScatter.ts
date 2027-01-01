import {
  attachResizeRedraw,
  attachScatterTooltip,
  attachZoomPan,
  canvasFont,
  faciesColor,
  fitCanvasBackingStore,
  limitCounts,
  PlotCanvas,
  readTheme,
  SAMPLE_BOX_TOP,
  type Viewport,
  type ViewportRef,
} from "./plotCanvas";
import { buildImageExportButtons } from "./plotExport";
import { setStatus } from "../state";
import { applyPlotRecordLimit } from "./plotLimits";
import type { PlotReductionExport } from "./plotTypes";

/** QC scatter for a calibration fit — shared by the RtC and S-factor dialogs.
 *
 *  A calibration reduces a core or a water leg to two or three numbers, and R² alone cannot tell
 *  you *how* it failed. Curvature, a single well sitting off the trend, a cluster of plugs the
 *  fit is being dragged by: all of those read instantly from the scatter and not at all from the
 *  coefficient table above it. That is the whole reason both backends return their points.
 *
 *  Two rules that are specific to a FIT scatter and are the point of sharing this code:
 *
 *  **The reference line's slope must be honest on screen.** For a measured-vs-fitted plot the
 *  axes are forced to the SAME range so the 1:1 line lands at 45° — scale them independently and
 *  a perfect fit looks biased, or a biased one looks perfect, purely from the aspect ratio.
 *
 *  **A through-the-origin fit must show the origin.** Proportionality is the model's claim, so
 *  cropping to the data hides whether the cloud actually heads for zero, which is the one thing
 *  that would falsify it.
 *
 *  **A comparison of two DIFFERENT quantities gets no reference line and independent axes.** Put a
 *  1:1 line between a thin-section pore diameter and a capillary-pressure throat radius and the
 *  picture asserts an equality nobody claims — bodies are larger than the throats that drain them,
 *  always, so every point sitting below the line would read as a disagreement when it is the
 *  physics. `{kind: "none"}` is that case, and it is why the plug QC pane defaults to it.
 */
export interface FitScatterPoint {
  x: number;
  y: number;
  /** Colour key — the well, so a single well pulling the calibration is visible. */
  group: string;
  /** Tooltip lines for this point. */
  detail: string[];
}

export type FitScatterLine =
  /** y = x. Measured against fitted; axes are forced square. */
  | { kind: "identity" }
  /** y = slope·x. Axes are forced to include the origin. */
  | { kind: "origin"; slope: number }
  /** Two different quantities. No line, axes independent — see the module note. */
  | { kind: "none" };

export interface FitScatterSpec {
  points: FitScatterPoint[];
  xLabel: string;
  yLabel: string;
  line: FitScatterLine;
  caption: string;
  /** Base name for the exported image file. */
  exportName: string;
  /** Decade axis. A value at or below zero has no place on one and is SKIPPED, not floored. */
  logX?: boolean;
  logY?: boolean;
}

/** Can this point be drawn on these axes? A value at or below zero has no position on a decade
 *  axis, and flooring it to the smallest positive value would state a magnitude it does not have. */
function usable(p: FitScatterPoint, spec: FitScatterSpec): boolean {
  if (!Number.isFinite(p.x) || !Number.isFinite(p.y)) return false;
  if (spec.logX && !(p.x > 0)) return false;
  if (spec.logY && !(p.y > 0)) return false;
  return true;
}

/** Value to plot space and back: a decade axis is padded and sampled in log10. */
const fwd = (v: number, log: boolean): number => (log ? Math.log10(v) : v);
const inv = (v: number, log: boolean): number => (log ? Math.pow(10, v) : v);

/** The window the plot opens on, in data values - or null where no point can be drawn. */
function autoWindow(spec: FitScatterSpec): Viewport | null {
  const lx = !!spec.logX;
  const ly = !!spec.logY;
  const pts = spec.points.filter((p) => usable(p, spec));
  if (!pts.length) return null;
  let xmin = Math.min(...pts.map((p) => fwd(p.x, lx)));
  let xmax = Math.max(...pts.map((p) => fwd(p.x, lx)));
  let ymin = Math.min(...pts.map((p) => fwd(p.y, ly)));
  let ymax = Math.max(...pts.map((p) => fwd(p.y, ly)));

  if (spec.line.kind === "identity") {
    // Same window on both axes, or the 1:1 line is not at 45 degrees and the eye reads a bias
    // that is an artefact of the aspect ratio.
    const lo = Math.min(xmin, ymin);
    const hi = Math.max(xmax, ymax);
    xmin = ymin = lo;
    xmax = ymax = hi;
  } else if (spec.line.kind === "origin") {
    // Proportionality is the claim being made, so the origin has to be on the page - except on a
    // decade axis, where zero is infinitely far away and the demand is meaningless.
    if (!lx) {
      xmin = Math.min(0, xmin);
      xmax = Math.max(0, xmax);
    }
    if (!ly) {
      ymin = Math.min(0, ymin);
      ymax = Math.max(0, ymax);
    }
  }
  // `none`: two different quantities, so each axis is left to frame its own data.
  const padX = (xmax - xmin) * 0.04 || 1;
  const padY = (ymax - ymin) * 0.04 || 1;
  return {
    xMin: inv(xmin - padX, lx),
    xMax: inv(xmax + padX, lx),
    yMin: inv(ymin - padY, ly),
    yMax: inv(ymax + padY, ly),
  };
}

/** Draws the scatter on the shared plot canvas: the gridded plot area, the reference line, the
 *  points by well, and the sample box. `view` is a zoomed window; null is the opening one.
 *  Returns null where there is nothing to draw. */
function draw(canvas: HTMLCanvasElement, spec: FitScatterSpec, view: Viewport | null): PlotCanvas | null {
  fitCanvasBackingStore(canvas);
  const auto = autoWindow(spec);
  const win = view ?? auto;
  if (!win) {
    const theme = readTheme(canvas);
    const ctx = canvas.getContext("2d");
    if (!ctx) return null;
    const w = canvas.clientWidth || 380;
    const h = canvas.clientHeight || 220;
    ctx.setTransform(canvas.width / w, 0, 0, canvas.height / h, 0, 0);
    ctx.clearRect(0, 0, w, h);
    ctx.fillStyle = theme.text;
    ctx.font = canvasFont(theme, 11, 400);
    ctx.textAlign = "center";
    ctx.fillText("no points returned", w / 2, h / 2);
    return null;
  }
  const plot = new PlotCanvas(
    canvas,
    { label: spec.xLabel, min: win.xMin, max: win.xMax, log: !!spec.logX, invert: false },
    { label: spec.yLabel, min: win.yMin, max: win.yMax, log: !!spec.logY, invert: false },
    { top: SAMPLE_BOX_TOP.xy },
  );
  plot.drawFrame();

  // The reference line, drawn UNDER the points so a dense cloud is not hidden by it. Sampled
  // across the window rather than drawn end to end: on a decade axis y = slope*x is not a straight
  // line in plot space, and sampling is the one version that is right on every axis combination.
  const slope = spec.line.kind === "identity" ? 1 : spec.line.kind === "origin" ? spec.line.slope : NaN;
  if (Number.isFinite(slope)) {
    const lx = !!spec.logX;
    const x0 = fwd(plot.x.min, lx);
    const x1 = fwd(plot.x.max, lx);
    const line: [number, number][] = [];
    for (let i = 0; i <= 64; i++) {
      const vx = inv(x0 + ((x1 - x0) * i) / 64, lx);
      const vy = slope * vx;
      if (Number.isFinite(vy) && (!spec.logY || vy > 0)) line.push([vx, vy]);
    }
    plot.drawLine(line, plot.theme.accent, 1.6, spec.line.kind === "identity" ? [5, 4] : []);
  }

  // Points, coloured by well. A point outside the window is not drawn and not moved to an edge:
  // it is counted in the sample box on the side it falls off.
  const groups = [...new Set(spec.points.map((p) => p.group))];
  const colorOf = new Map(groups.map((g, i) => [g, faciesColor(i)]));
  const xs = spec.points.map((p) => p.x);
  const ys = spec.points.map((p) => p.y);
  plot.drawScatter(xs, ys, spec.points.map((p) => colorOf.get(p.group) ?? plot.theme.accent2), 2.1);
  plot.drawSampleBox(limitCounts(xs, ys, plot.x, plot.y));
  return plot;
}

/** Legend of the wells contributing points, in the same colour order the canvas uses. */
function buildLegend(points: FitScatterPoint[]): HTMLElement {
  const el = document.createElement("div");
  el.className = "fit-scatter-legend";
  const groups = [...new Set(points.map((p) => p.group))];
  // A legend of ninety wells is noise, not information — the colours still separate them on the
  // canvas, so name what fits and report displayed/original group counts.
  const limited = applyPlotRecordLimit("fit_scatter_legend_rows", groups, "well_legend");
  for (let i = 0; i < limited.displayed.length; i++) {
    const item = document.createElement("span");
    item.className = "fit-scatter-legend-item";
    const sw = document.createElement("span");
    sw.className = "fit-scatter-swatch";
    sw.style.background = faciesColor(i);
    item.appendChild(sw);
    item.appendChild(document.createTextNode(limited.displayed[i]));
    el.appendChild(item);
  }
  if (limited.item) {
    const more = document.createElement("span");
    more.className = "fit-scatter-legend-item";
    more.textContent = `legend: ${limited.item.displayed_count} of ${limited.item.original_count} groups`;
    el.appendChild(more);
  }
  return el;
}

function fitScatterReductionExport(spec: FitScatterSpec): PlotReductionExport | null {
  const groups = [...new Set(spec.points.map((point) => point.group))];
  const limited = applyPlotRecordLimit("fit_scatter_legend_rows", groups, "well_legend");
  if (!limited.item) return null;
  return {
    schema_version: 1,
    plot_type: "fit_scatter",
    items: [limited.item],
    absent: [],
    refusal: null,
  };
}

export interface FitScatter {
  el: HTMLElement;
  /** Draw now. Call it once after inserting `el` — see the note in `buildFitScatter`. */
  redraw: () => void;
  dispose: () => void;
}

/** Builds the QC scatter, its caption, export buttons, hover readout and well legend. */
export function buildFitScatter(spec: FitScatterSpec): FitScatter {
  const wrap = document.createElement("div");
  wrap.className = "mc-hist-wrap";

  const head = document.createElement("div");
  head.className = "mc-plot-head";
  const cap = document.createElement("div");
  cap.className = "mc-hist-caption";
  cap.textContent = spec.caption;
  head.appendChild(cap);

  const canvas = document.createElement("canvas");
  canvas.className = "mc-hist mc-xy plot-canvas";
  head.appendChild(buildImageExportButtons(
    () => canvas,
    spec.exportName,
    setStatus,
    undefined,
    undefined,
    () => fitScatterReductionExport(spec),
    () => ({ wellIds: [], curves: [] }),
  ));
  wrap.appendChild(head);
  wrap.appendChild(canvas);
  wrap.appendChild(buildLegend(spec.points));

  // The same plot every other pane has: Ctrl+wheel to zoom, drag to pan, double-click for the
  // opening window again.
  const view: ViewportRef = { current: null };
  let plot: PlotCanvas | null = null;
  const redraw = () => {
    plot = draw(canvas, spec, view.current);
  };
  // The FIRST paint is the caller's, synchronously after inserting `el`, and deliberately NOT
  // deferred to requestAnimationFrame: rAF only fires while the tab is compositing, so in an
  // occluded or background window the plot would stay blank until something resized it - and
  // `attachResizeRedraw` schedules through rAF too, so there is no fallback. Reading clientWidth
  // after insertion forces layout, which is all the first draw needs.
  const stopResize = attachResizeRedraw(canvas, redraw);
  const stopZoom = attachZoomPan({ canvas, getPlot: () => plot, view, redraw });

  // Hover readout: which well and depth a point came from. On a calibration this is the question
  // that follows "one of these is off the trend" - and the answer is not in the table.
  const stopTip = attachScatterTooltip(canvas, (px, py) => {
    if (!plot || !plot.inPlot(px, py)) return null;
    let best: FitScatterPoint | null = null;
    let bestD = 81; // 9 px, squared - beyond that the pointer is not on a point
    for (const p of spec.points) {
      if (!usable(p, spec)) continue;
      const [qx, qy] = plot.toPx(p.x, p.y);
      const d = (qx - px) * (qx - px) + (qy - py) * (qy - py);
      if (d < bestD) {
        bestD = d;
        best = p;
      }
    }
    return best ? best.detail : null;
  });

  return {
    el: wrap,
    redraw,
    dispose: () => {
      stopResize();
      stopZoom();
      stopTip();
    },
  };
}
