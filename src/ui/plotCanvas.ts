import type { PlotRangePolicyReport } from "./plotRangePolicy";

/** Shared Canvas-2D plot scaffolding for the parameter-selection tools (histogram,
 *  crossplot, Pickett). Handles margins, linear/log axes, inverted axes, ticks/grid,
 *  and data↔pixel transforms. Colors come from the CSS theme variables so plots follow
 *  light/dark mode. */

export interface AxisSpec {
  label: string;
  min: number;
  max: number;
  log: boolean;
  invert: boolean;
}

export interface PlotTheme {
  bg: string;
  grid: string;
  axis: string;
  text: string;
  accent: string;
  accent2: string;
  /** DATA-series colours. Separate from `accent`/`accent2` on purpose: those are CHROME,
   *  re-rolled by every colour theme, and a plotted mark is data. See the --plot-series-*
   *  block in styles.css for the measured reason. */
  series1: string;
  series2: string;
  warn: string;
  /** Canvas font family from --font-canvas — use via [`canvasFont`], never a literal. */
  fontFamily: string;
}

/** The one canvas typography token: weight/size steps over the theme's --font-canvas
 *  family. Every ctx.font in the app goes through this so plots, dialogs, and overlays
 *  share a face (and a branded skin can restyle text by overriding one variable). */
export function canvasFont(theme: PlotTheme, sizePx: number, weight = 500): string {
  return `${weight} ${sizePx}px ${theme.fontFamily}`;
}

export function readTheme(el: HTMLElement): PlotTheme {
  // Inactive dockview tabs are detached from the DOM; computed styles there come back
  // empty and every color would fall through to the light-theme literals. Read from the
  // root element instead so a redraw while hidden still picks up the active palette.
  let s = getComputedStyle(el);
  if (!s.getPropertyValue("--bg-app").trim()) s = getComputedStyle(document.documentElement);
  const v = (name: string, fallback: string) => s.getPropertyValue(name).trim() || fallback;
  return {
    // Organic 1c: the plot area sits on its own surface tokens (warm neutral
    // ground, white gridlines on light themes); older fallbacks keep a canvas
    // readable if a stripped-down page ever lacks the token.
    bg: v("--plot-bg", "") || v("--bg-app", "#f2ebdc"),
    grid: v("--plot-grid", "") || v("--border", "#ddd0af"),
    axis: v("--border-strong", "#c2ac81"),
    text: v("--text-dim", "#7c6b52"),
    accent: v("--accent", "#b5651d"),
    accent2: v("--accent2", "#5f7350"),
    series1: v("--plot-series-1", "#4e79a7"),
    series2: v("--plot-series-2", "#b2622d"),
    warn: v("--warn", "#a83e2c"),
    fontFamily: v("--font-canvas", "system-ui, sans-serif"),
  };
}

/** The theme's "no data" marker: --text-dim at the given alpha, so NaN points dim into the
 *  palette instead of a fixed mid-gray that vanishes on dark/brand themes. Read ONCE per
 *  ramp call (not per point) — pass the returned string into the loop. */
function dimRgba(alpha: number): string {
  const raw = getComputedStyle(document.documentElement).getPropertyValue("--text-dim").trim() || "#7c6b52";
  const hex = /^#([0-9a-fA-F]{6})$/.exec(raw)?.[1] ?? (/^#([0-9a-fA-F]{3})$/.exec(raw)?.[1] ?? "")
    .split("")
    .map((c) => c + c)
    .join("");
  if (hex.length !== 6) return `rgba(128,128,128,${alpha})`;
  const r = parseInt(hex.slice(0, 2), 16);
  const g = parseInt(hex.slice(2, 4), 16);
  const b = parseInt(hex.slice(4, 6), 16);
  return `rgba(${r},${g},${b},${alpha})`;
}

const MARGIN = { left: 52, right: 14, top: 10, bottom: 34 };

export type PlotMargin = typeof MARGIN;

/** Sizes a canvas's backing store to its on-screen (CSS) size × devicePixelRatio so it
 *  renders crisply at the panel's real dimensions instead of being a fixed bitmap that CSS
 *  up-scales (the "looks like a screenshot" problem). Returns the dpr actually used. An
 *  off-screen canvas (clientWidth 0 — e.g. unit tests) is left at its attribute size with
 *  dpr 1. Call this immediately before constructing a PlotCanvas for the redraw. */
export function fitCanvasBackingStore(canvas: HTMLCanvasElement): number {
  const cssW = canvas.clientWidth;
  const cssH = canvas.clientHeight;
  if (cssW <= 0 || cssH <= 0) return 1;
  const dpr = Math.min(window.devicePixelRatio || 1, 2.5);
  const w = Math.round(cssW * dpr);
  const h = Math.round(cssH * dpr);
  if (canvas.width !== w) canvas.width = w;
  if (canvas.height !== h) canvas.height = h;
  return dpr;
}

export class PlotCanvas {
  readonly canvas: HTMLCanvasElement;
  readonly ctx: CanvasRenderingContext2D;
  x: AxisSpec;
  y: AxisSpec;
  theme: PlotTheme;
  /** Logical (CSS-pixel) drawing size; all draw coordinates are in these units. */
  readonly width: number;
  readonly height: number;
  readonly dpr: number;
  /** Effective margins; callers can widen them (e.g. marginal-histogram strips). */
  readonly margin: PlotMargin;

  constructor(canvas: HTMLCanvasElement, x: AxisSpec, y: AxisSpec, margin?: Partial<PlotMargin>) {
    this.canvas = canvas;
    this.margin = { ...MARGIN, ...margin };
    // Vector export binds a recording 2D context on the canvas (see svgExport.ts); when it is
    // present the same draw code paints into the recorder instead of a raster context. Private
    // contract — kept off the public constructor signature.
    const override = (canvas as unknown as { __recordingCtx2d?: CanvasRenderingContext2D }).__recordingCtx2d;
    const ctx = override ?? canvas.getContext("2d");
    if (!ctx) throw new Error("2D canvas unavailable");
    this.ctx = ctx;
    this.x = x;
    this.y = y;
    this.theme = readTheme(canvas);
    // Logical size = CSS size when on-screen, else the attribute size (off-screen/tests).
    // The backing store is assumed already sized (fitCanvasBackingStore); scale the context
    // so every draw call works in logical pixels regardless of dpr.
    const cssW = canvas.clientWidth;
    this.dpr = cssW > 0 ? canvas.width / cssW : 1;
    this.width = cssW > 0 ? cssW : canvas.width;
    this.height = canvas.clientHeight > 0 ? canvas.clientHeight : canvas.height;
    ctx.setTransform(this.dpr, 0, 0, this.dpr, 0, 0);
  }

  get plotRect(): { x0: number; y0: number; w: number; h: number } {
    return {
      x0: this.margin.left,
      y0: this.margin.top,
      w: this.width - this.margin.left - this.margin.right,
      h: this.height - this.margin.top - this.margin.bottom,
    };
  }

  private frac(spec: AxisSpec, v: number): number {
    let f: number;
    if (spec.log) {
      const lmin = Math.log10(spec.min);
      const lmax = Math.log10(spec.max);
      f = (Math.log10(v) - lmin) / (lmax - lmin);
    } else {
      f = (v - spec.min) / (spec.max - spec.min);
    }
    return spec.invert ? 1 - f : f;
  }

  private unfrac(spec: AxisSpec, f: number): number {
    if (spec.invert) f = 1 - f;
    if (spec.log) {
      const lmin = Math.log10(spec.min);
      const lmax = Math.log10(spec.max);
      return Math.pow(10, lmin + f * (lmax - lmin));
    }
    return spec.min + f * (spec.max - spec.min);
  }

  toPx(vx: number, vy: number): [number, number] {
    const r = this.plotRect;
    return [r.x0 + this.frac(this.x, vx) * r.w, r.y0 + (1 - this.frac(this.y, vy)) * r.h];
  }

  toData(px: number, py: number): [number, number] {
    const r = this.plotRect;
    return [this.unfrac(this.x, (px - r.x0) / r.w), this.unfrac(this.y, 1 - (py - r.y0) / r.h)];
  }

  inPlot(px: number, py: number): boolean {
    const r = this.plotRect;
    return px >= r.x0 && px <= r.x0 + r.w && py >= r.y0 && py <= r.y0 + r.h;
  }

  private ticks(spec: AxisSpec): number[] {
    if (spec.log) {
      const out: number[] = [];
      const lo = Math.floor(Math.log10(spec.min));
      const hi = Math.ceil(Math.log10(spec.max));
      for (let e = lo; e <= hi; e++) {
        const v = Math.pow(10, e);
        if (v >= spec.min && v <= spec.max) out.push(v);
      }
      // A window of less than two decades shows one decade mark or none, and an axis with one
      // number on it cannot be read: there the 2 and the 5 of each decade are marked as well.
      if (out.length < 2) {
        for (let e = lo - 1; e <= hi; e++) {
          for (const rung of [2, 5]) {
            const v = rung * Math.pow(10, e);
            if (v >= spec.min && v <= spec.max) out.push(v);
          }
        }
        out.sort((a, b) => a - b);
      }
      return out;
    }
    const span = spec.max - spec.min;
    const rawStep = span / 6;
    const mag = Math.pow(10, Math.floor(Math.log10(Math.abs(rawStep))));
    const norm = rawStep / mag;
    const step = (norm < 1.5 ? 1 : norm < 3.5 ? 2 : norm < 7.5 ? 5 : 10) * mag;
    const out: number[] = [];
    for (let v = Math.ceil(spec.min / step) * step; v <= spec.max + step / 1e6; v += step) {
      out.push(Math.abs(v) < step / 1e6 ? 0 : v);
    }
    return out;
  }

  private fmtTick(v: number): string {
    if (v === 0) return "0";
    const a = Math.abs(v);
    if (a >= 10000 || a < 0.01) return v.toExponential(0);
    return String(Math.round(v * 1000) / 1000);
  }

  /** Clears everything and draws background, grid, axes, tick labels, and axis labels. */
  drawFrame(): void {
    this.theme = readTheme(this.canvas);
    const { ctx } = this;
    const r = this.plotRect;
    ctx.clearRect(0, 0, this.width, this.height);
    ctx.fillStyle = this.theme.bg;
    ctx.fillRect(r.x0, r.y0, r.w, r.h);

    ctx.font = canvasFont(this.theme, 10);
    ctx.strokeStyle = this.theme.grid;
    ctx.fillStyle = this.theme.text;
    ctx.lineWidth = 1;

    for (const v of this.ticks(this.x)) {
      const [px] = this.toPx(v, this.y.min);
      ctx.beginPath();
      ctx.moveTo(px, r.y0);
      ctx.lineTo(px, r.y0 + r.h);
      ctx.stroke();
      ctx.textAlign = "center";
      ctx.fillText(this.fmtTick(v), px, r.y0 + r.h + 14);
    }
    for (const v of this.ticks(this.y)) {
      const [, py] = this.toPx(this.x.min, v);
      ctx.beginPath();
      ctx.moveTo(r.x0, py);
      ctx.lineTo(r.x0 + r.w, py);
      ctx.stroke();
      ctx.textAlign = "right";
      ctx.fillText(this.fmtTick(v), r.x0 - 6, py + 3);
    }

    // Minor log decade gridlines (2–9).
    for (const spec of [this.x, this.y]) {
      if (!spec.log) continue;
      ctx.save();
      ctx.strokeStyle = this.theme.grid;
      ctx.globalAlpha = 0.4;
      const lo = Math.floor(Math.log10(spec.min));
      const hi = Math.ceil(Math.log10(spec.max));
      for (let e = lo; e < hi; e++) {
        for (let mult = 2; mult <= 9; mult++) {
          const v = mult * Math.pow(10, e);
          if (v <= spec.min || v >= spec.max) continue;
          ctx.beginPath();
          if (spec === this.x) {
            const [px] = this.toPx(v, this.y.min);
            ctx.moveTo(px, r.y0);
            ctx.lineTo(px, r.y0 + r.h);
          } else {
            const [, py] = this.toPx(this.x.min, v);
            ctx.moveTo(r.x0, py);
            ctx.lineTo(r.x0 + r.w, py);
          }
          ctx.stroke();
        }
      }
      ctx.restore();
    }

    ctx.strokeStyle = this.theme.axis;
    ctx.strokeRect(r.x0, r.y0, r.w, r.h);

    ctx.fillStyle = this.theme.text;
    ctx.textAlign = "center";
    ctx.fillText(this.x.label, r.x0 + r.w / 2, this.height - 6);
    ctx.save();
    ctx.translate(12, r.y0 + r.h / 2);
    ctx.rotate(-Math.PI / 2);
    ctx.fillText(this.y.label, 0, 0);
    ctx.restore();
  }

  /** Scatter with optional colors: per-point array, one uniform color, or the DATA-series
   *  colour when omitted (NOT the theme accent - a plotted mark must not change colour
   *  because the application skin did). Clips to the plot area. */
  drawScatter(xs: ArrayLike<number>, ys: ArrayLike<number>, colors?: string[] | string, radius = 1.6): void {
    const { ctx } = this;
    const r = this.plotRect;
    const uniform = typeof colors === "string" ? colors : colors ? null : this.theme.series1;
    ctx.save();
    ctx.beginPath();
    ctx.rect(r.x0, r.y0, r.w, r.h);
    ctx.clip();
    for (let i = 0; i < xs.length; i++) {
      const vx = xs[i];
      const vy = ys[i];
      if (!Number.isFinite(vx) || !Number.isFinite(vy)) continue;
      if (this.x.log && vx <= 0) continue;
      if (this.y.log && vy <= 0) continue;
      const [px, py] = this.toPx(vx, vy);
      ctx.fillStyle = uniform ?? (colors as string[])[i];
      ctx.beginPath();
      ctx.arc(px, py, radius, 0, Math.PI * 2);
      ctx.fill();
    }
    ctx.restore();
  }

  /** Polyline through data points (clipped). */
  drawLine(points: [number, number][], color: string, width = 1.5, dash: number[] = []): void {
    if (points.length < 2) return;
    const { ctx } = this;
    const r = this.plotRect;
    ctx.save();
    ctx.beginPath();
    ctx.rect(r.x0, r.y0, r.w, r.h);
    ctx.clip();
    ctx.strokeStyle = color;
    ctx.lineWidth = width;
    ctx.setLineDash(dash);
    ctx.beginPath();
    points.forEach(([vx, vy], i) => {
      const [px, py] = this.toPx(vx, vy);
      if (i === 0) ctx.moveTo(px, py);
      else ctx.lineTo(px, py);
    });
    ctx.stroke();
    ctx.restore();
  }

  /** Vertical marker line at data-x with a small label. */
  drawVMarker(vx: number, color: string, label?: string): void {
    const r = this.plotRect;
    const [px] = this.toPx(vx, this.y.min);
    if (px < r.x0 || px > r.x0 + r.w) return;
    const { ctx } = this;
    ctx.save();
    ctx.strokeStyle = color;
    ctx.lineWidth = 1.5;
    ctx.setLineDash([5, 3]);
    ctx.beginPath();
    ctx.moveTo(px, r.y0);
    ctx.lineTo(px, r.y0 + r.h);
    ctx.stroke();
    if (label) {
      ctx.setLineDash([]);
      ctx.fillStyle = color;
      ctx.font = canvasFont(this.theme, 10);
      ctx.textAlign = "left";
      ctx.fillText(label, px + 4, r.y0 + 12);
    }
    ctx.restore();
  }

  /** Diamond-marker scatter (clipped), visually distinct from the round `drawScatter`
   *  dots — used for overlaying a second, independently-sourced data set (e.g. core
   *  plug measurements over log-derived crossplot points). */
  drawDiamonds(xs: ArrayLike<number>, ys: ArrayLike<number>, color: string, radius = 4): void {
    const { ctx } = this;
    const r = this.plotRect;
    ctx.save();
    ctx.beginPath();
    ctx.rect(r.x0, r.y0, r.w, r.h);
    ctx.clip();
    ctx.fillStyle = color;
    ctx.strokeStyle = this.theme.bg;
    ctx.lineWidth = 1;
    for (let i = 0; i < xs.length; i++) {
      const vx = xs[i];
      const vy = ys[i];
      if (!Number.isFinite(vx) || !Number.isFinite(vy)) continue;
      if (this.x.log && vx <= 0) continue;
      if (this.y.log && vy <= 0) continue;
      const [px, py] = this.toPx(vx, vy);
      ctx.beginPath();
      ctx.moveTo(px, py - radius);
      ctx.lineTo(px + radius, py);
      ctx.lineTo(px, py + radius);
      ctx.lineTo(px - radius, py);
      ctx.closePath();
      ctx.fill();
      ctx.stroke();
    }
    ctx.restore();
  }

  /** Labeled reference point (crossplot matrix points). */
  drawRefPoint(vx: number, vy: number, label: string): void {
    const [px, py] = this.toPx(vx, vy);
    const { ctx } = this;
    ctx.save();
    ctx.fillStyle = this.theme.warn;
    ctx.strokeStyle = this.theme.bg;
    ctx.lineWidth = 1;
    ctx.beginPath();
    ctx.arc(px, py, 4, 0, Math.PI * 2);
    ctx.fill();
    ctx.stroke();
    ctx.font = canvasFont(this.theme, 10, 700);
    ctx.textAlign = "left";
    ctx.fillText(label, px + 6, py - 5);
    ctx.restore();
  }

  /** One line of small text in the top margin, from the left edge of the plot, cut off at
   *  `endX`: the note shares that margin with the sample box and must stop before it, or in a
   *  narrow pane a long note runs under the box's numbers. */
  drawTopNote(text: string, endX: number): void {
    const { ctx } = this;
    const r = this.plotRect;
    ctx.save();
    ctx.beginPath();
    ctx.rect(r.x0, 0, Math.max(0, endX - r.x0), this.margin.top);
    ctx.clip();
    ctx.font = canvasFont(this.theme, 9);
    ctx.fillStyle = this.theme.axis;
    ctx.textAlign = "left";
    ctx.fillText(text, r.x0 + 4, this.margin.top - 7);
    ctx.restore();
  }

  /**
   * The sample box, above the top right corner of the plot: rows drawn over rows in all, in two
   * stacked cells, with the rows past each axis limit written on the side they fall off.
   *
   * Jauhar, 2027-01-01, on a crossplot that stated its counts as a sentence under the plot:
   * *"instead of sentence, use box style for samples showed in xplot or histogram"*, pointing at
   * the reference suite's own plots. The layout is that suite's: a count is read where the eye
   * already is, and a row that fell off the left is written on the left.
   *
   * It is drawn in the TOP MARGIN, never over the plot area, so it cannot cover a point; the
   * caller gives the plot the margin it needs ([`SAMPLE_BOX_TOP`]). `rightEdge` moves it where
   * the corner above the plot is taken. Returns its rectangle, for a hover readout.
   */
  drawSampleBox(c: LimitCounts, rightEdge?: number): { x0: number; y0: number; w: number; h: number } {
    const { ctx } = this;
    const r = this.plotRect;
    const fmt = (n: number) => n.toLocaleString("en-US");
    const twoAxes = c.above != null && c.below != null;
    ctx.save();
    ctx.font = canvasFont(this.theme, 10, 600);
    const wOf = (s: string) => ctx.measureText(s).width;
    const shown = fmt(c.shown);
    const total = fmt(c.total);
    const left = fmt(c.left);
    const right = fmt(c.right);
    const cellW = Math.max(30, Math.ceil(Math.max(wOf(shown), wOf(total))) + 10);
    const sideW = Math.ceil(Math.max(wOf(left), wOf(right))) + 4;
    const x1 = (rightEdge ?? r.x0 + r.w) - sideW;
    const x0 = x1 - cellW;
    const yBase = r.y0 - 4 - (twoAxes ? SAMPLE_BOX_NUM : 0);
    const y0 = yBase - 2 * SAMPLE_BOX_ROW;
    const mid = (x0 + x1) / 2;

    ctx.setLineDash([]);
    ctx.lineWidth = 1;
    ctx.strokeStyle = this.theme.text;
    ctx.strokeRect(x0 + 0.5, y0 + 0.5, cellW, 2 * SAMPLE_BOX_ROW);
    ctx.beginPath();
    ctx.moveTo(x0, y0 + SAMPLE_BOX_ROW + 0.5);
    ctx.lineTo(x1, y0 + SAMPLE_BOX_ROW + 0.5);
    ctx.stroke();

    ctx.fillStyle = this.theme.text;
    ctx.textAlign = "center";
    ctx.fillText(shown, mid, y0 + SAMPLE_BOX_ROW - 4);
    ctx.fillText(total, mid, y0 + 2 * SAMPLE_BOX_ROW - 4);
    ctx.textAlign = "right";
    ctx.fillText(left, x0 - 4, y0 + SAMPLE_BOX_ROW + 4);
    ctx.textAlign = "left";
    ctx.fillText(right, x1 + 5, y0 + SAMPLE_BOX_ROW + 4);
    if (twoAxes) {
      ctx.textAlign = "center";
      ctx.fillText(fmt(c.above as number), mid, y0 - 3);
      ctx.fillText(fmt(c.below as number), mid, yBase + SAMPLE_BOX_NUM - 2);
    }
    ctx.restore();
    const top = y0 - (twoAxes ? SAMPLE_BOX_NUM : 0);
    return { x0: x0 - sideW, y0: top, w: cellW + 2 * sideW, h: r.y0 - 4 - top };
  }
}

const SAMPLE_BOX_ROW = 14;
const SAMPLE_BOX_NUM = 12;

/** The top margin a plot needs for its sample box: `xy` with two data axes (a count above and
 *  below the box as well), `x` with one (a histogram). */
export const SAMPLE_BOX_TOP = {
  xy: 4 + 2 * SAMPLE_BOX_NUM + 2 * SAMPLE_BOX_ROW + 2,
  x: 4 + 2 * SAMPLE_BOX_ROW + 2,
} as const;

/** What a plot's sample box states: rows drawn inside the axis limits, rows in all, and the rows
 *  past each limit. `above` and `below` are null on a plot with one data axis (a histogram). */
export interface LimitCounts {
  shown: number;
  total: number;
  left: number;
  right: number;
  above: number | null;
  below: number | null;
}

/**
 * Counts rows against the limits of the axes they are drawn on, for the sample box.
 *
 * Three rules, and the sum `shown + left + right + above + below = total` is what they keep.
 * **A missing value is not a row**: it is in no count, because "not measured" is not "off the
 * plot". **A side is the side of the DRAWING**: on a reversed axis a value above the upper limit
 * falls off the left, and that is where it is counted. **A row past a corner is counted once, by
 * its x** - this last one is a choice made here and was not read off another product.
 *
 * On a decade axis a value at or below zero has no place; it is counted past the low end.
 * `indices` restricts the count to a population chosen elsewhere (a plot's analysis rows).
 */
export function limitCounts(
  xs: ArrayLike<number>,
  ys: ArrayLike<number> | null,
  x: AxisSpec,
  y: AxisSpec | null,
  indices?: ArrayLike<number>,
): LimitCounts {
  const side = (spec: AxisSpec, v: number): number => {
    const lo = Math.min(spec.min, spec.max);
    const hi = Math.max(spec.min, spec.max);
    const s = v < lo || (spec.log && !(v > 0)) ? -1 : v > hi ? 1 : 0;
    return s !== 0 && spec.invert ? -s : s;
  };
  const two = !!ys && !!y;
  const c: LimitCounts = { shown: 0, total: 0, left: 0, right: 0, above: two ? 0 : null, below: two ? 0 : null };
  const n = indices ? indices.length : xs.length;
  for (let k = 0; k < n; k++) {
    const i = indices ? indices[k] : k;
    const vx = xs[i];
    if (!Number.isFinite(vx)) continue;
    const vy = two ? (ys as ArrayLike<number>)[i] : 0;
    if (!Number.isFinite(vy)) continue;
    c.total++;
    const sx = side(x, vx);
    if (sx < 0) c.left++;
    else if (sx > 0) c.right++;
    else {
      const sy = two ? side(y as AxisSpec, vy) : 0;
      if (sy > 0) c.above = (c.above ?? 0) + 1;
      else if (sy < 0) c.below = (c.below ?? 0) + 1;
      else c.shown++;
    }
  }
  return c;
}

/** Whether a plot writes its record lines on its face: the axis-range note above the plot
 *  and the line of counts under it. They are the record of what was plotted, not something a
 *  plot is read by, so they follow the application's one Sources switch and are off unless it
 *  is on. The sample box is not one of them: it is always drawn. */
export function recordsShown(): boolean {
  return typeof document !== "undefined" && document.documentElement.hasAttribute("data-show-sources");
}

/** A zoom/pan window in data space (min < max even for inverted axes). Null = auto range. */
export interface Viewport {
  xMin: number;
  xMax: number;
  yMin: number;
  yMax: number;
}

/** Mutable holder so a panel and its event handlers share one viewport reference. */
export interface ViewportRef {
  current: Viewport | null;
}

const tf = (log: boolean, v: number): number => (log ? Math.log10(v) : v);
const itf = (log: boolean, t: number): number => (log ? Math.pow(10, t) : t);

/** Wires wheel-zoom (around the cursor), drag-to-pan, and double-click-reset onto a plot
 *  canvas, driving a shared {@link ViewportRef}. Zooming/panning happen in each axis's
 *  transformed space, so log axes (por–perm, Pickett) behave correctly. `axes:"x"` locks
 *  the Y range (histograms). `onPanStart` lets a caller veto a pan (e.g. when a drag began
 *  on a draggable handle). Returns a disposer. */
export function attachZoomPan(opts: {
  canvas: HTMLCanvasElement;
  getPlot: () => PlotCanvas | null;
  view: ViewportRef;
  redraw: () => void;
  axes?: "both" | "x";
  onPanStart?: (px: number, py: number) => boolean;
}): () => void {
  const { canvas, getPlot, view, redraw } = opts;
  const axes = opts.axes ?? "both";

  const pxOf = (e: MouseEvent | WheelEvent): [number, number] => {
    const rect = canvas.getBoundingClientRect();
    return [e.clientX - rect.left, e.clientY - rect.top];
  };
  const seed = (plot: PlotCanvas): Viewport => ({
    xMin: Math.min(plot.x.min, plot.x.max),
    xMax: Math.max(plot.x.min, plot.x.max),
    yMin: Math.min(plot.y.min, plot.y.max),
    yMax: Math.max(plot.y.min, plot.y.max),
  });

  const onWheel = (e: WheelEvent) => {
    // Zoom only on Ctrl+wheel — a plain wheel must keep scrolling the page/panel,
    // otherwise a plot that fills the pane traps the user (Jauhar 2026-07-19).
    if (!e.ctrlKey) return;
    const plot = getPlot();
    if (!plot) return;
    const [px, py] = pxOf(e);
    if (!plot.inPlot(px, py)) return;
    e.preventDefault();
    const v = view.current ?? seed(plot);
    const [dx, dy] = plot.toData(px, py);
    const f = e.deltaY < 0 ? 0.83 : 1.2; // in = shrink window, out = grow
    const zoom = (lo: number, hi: number, cur: number, log: boolean): [number, number] => {
      const tLo = tf(log, lo);
      const tHi = tf(log, hi);
      const tCur = tf(log, log ? Math.max(cur, 1e-30) : cur);
      return [itf(log, tCur - (tCur - tLo) * f), itf(log, tCur + (tHi - tCur) * f)];
    };
    [v.xMin, v.xMax] = zoom(v.xMin, v.xMax, dx, plot.x.log);
    if (axes === "both") [v.yMin, v.yMax] = zoom(v.yMin, v.yMax, dy, plot.y.log);
    view.current = { ...v };
    redraw();
  };

  let panning = false;
  let last: [number, number] | null = null;
  const onDown = (e: MouseEvent) => {
    if (e.button !== 0) return;
    const plot = getPlot();
    if (!plot) return;
    const [px, py] = pxOf(e);
    if (!plot.inPlot(px, py)) return;
    if (opts.onPanStart && !opts.onPanStart(px, py)) return; // handle grabbed the press
    panning = true;
    last = [px, py];
    // Note: the viewport is only seeded on the first actual move, so a pure click (no
    // drag) never freezes auto-ranging — it stays a click for the panel's pick handler.
  };
  const onMove = (e: MouseEvent) => {
    if (!panning || !last) return;
    const plot = getPlot();
    if (!plot) return;
    if (!view.current) view.current = seed(plot);
    canvas.style.cursor = "grabbing";
    const [px, py] = pxOf(e);
    const [d0x, d0y] = plot.toData(last[0], last[1]);
    const [d1x, d1y] = plot.toData(px, py);
    const v = view.current;
    const shift = (lo: number, hi: number, a: number, b: number, log: boolean): [number, number] => {
      const d = tf(log, log ? Math.max(a, 1e-30) : a) - tf(log, log ? Math.max(b, 1e-30) : b);
      return [itf(log, tf(log, lo) + d), itf(log, tf(log, hi) + d)];
    };
    [v.xMin, v.xMax] = shift(v.xMin, v.xMax, d0x, d1x, plot.x.log);
    if (axes === "both") [v.yMin, v.yMax] = shift(v.yMin, v.yMax, d0y, d1y, plot.y.log);
    view.current = { ...v };
    last = [px, py];
    redraw();
  };
  const endPan = () => {
    // Only a pan changed the cursor, so only a pan gives it back: a pane may have set its own
    // (a plot whose drag moves a level), and this runs on every mouse-up in the window.
    if (panning) canvas.style.cursor = "";
    panning = false;
    last = null;
  };
  const onDbl = () => {
    if (!view.current) return;
    view.current = null;
    redraw();
  };

  canvas.addEventListener("wheel", onWheel, { passive: false });
  canvas.addEventListener("mousedown", onDown);
  window.addEventListener("mousemove", onMove);
  window.addEventListener("mouseup", endPan);
  canvas.addEventListener("dblclick", onDbl);
  // The record lines come and go with the Sources switch, which is flipped somewhere else.
  window.addEventListener("sandibumi:sources-shown", redraw);
  return () => {
    window.removeEventListener("sandibumi:sources-shown", redraw);
    canvas.removeEventListener("wheel", onWheel);
    canvas.removeEventListener("mousedown", onDown);
    window.removeEventListener("mousemove", onMove);
    window.removeEventListener("mouseup", endPan);
    canvas.removeEventListener("dblclick", onDbl);
  };
}

/** Marks a plot canvas up for assistive tech: `role="img"` with a text `label` describing the chart,
 *  and `tabindex=0` so it can take keyboard focus (for {@link attachKeyboardPanZoom}). Re-set the
 *  `aria-label` when the plotted curves change so the description stays accurate. */
export function makeCanvasAccessible(surface: HTMLElement, label: string): void {
  surface.setAttribute("role", "img");
  surface.setAttribute("aria-label", label);
  if (!surface.hasAttribute("tabindex")) surface.tabIndex = 0;
}

export type PlotViewKeyboardCommand =
  | { kind: "pan"; axis: "x" | "y"; direction: -1 | 1; large: boolean }
  | { kind: "zoom"; direction: "in" | "out" }
  | { kind: "reset" };

export interface PlotAccessibilityBinding {
  /** Re-reads the current chart identity after a curve, zone or chart-type change. */
  refresh(): void;
  /** Removes the keyboard handler; required when the panel or generated canvas is replaced. */
  dispose(): void;
}

/**
 * One non-pointer contract shared by every interactive plot surface. Arrow/+/-/Home change the
 * view, P reaches Properties and E reaches export. The callbacks keep canvas-specific rendering
 * outside this accessibility shell while one handler owns focus, labels, shortcuts and teardown.
 */
export function attachAccessiblePlotKeyboard(opts: {
  surface: HTMLElement;
  getLabel: () => string;
  changeView: (command: PlotViewKeyboardCommand) => boolean;
  openProperties: () => void;
  focusExport: () => void;
}): PlotAccessibilityBinding {
  const { surface } = opts;
  const refresh = (): void => {
    makeCanvasAccessible(surface, opts.getLabel());
    surface.setAttribute(
      "aria-keyshortcuts",
      "ArrowLeft ArrowRight ArrowUp ArrowDown + - Home P E",
    );
    surface.setAttribute(
      "aria-description",
      "Arrow keys pan, plus and minus zoom, Home resets, P opens Properties, and E moves to export controls.",
    );
  };
  const onKey = (event: KeyboardEvent): void => {
    const key = event.key.length === 1 ? event.key.toLowerCase() : event.key;
    if (key === "p") {
      opts.openProperties();
      event.preventDefault();
      return;
    }
    if (key === "e") {
      opts.focusExport();
      event.preventDefault();
      return;
    }
    let command: PlotViewKeyboardCommand | null = null;
    switch (event.key) {
      case "ArrowLeft":
        command = { kind: "pan", axis: "x", direction: -1, large: event.shiftKey };
        break;
      case "ArrowRight":
        command = { kind: "pan", axis: "x", direction: 1, large: event.shiftKey };
        break;
      case "ArrowUp":
        command = { kind: "pan", axis: "y", direction: 1, large: event.shiftKey };
        break;
      case "ArrowDown":
        command = { kind: "pan", axis: "y", direction: -1, large: event.shiftKey };
        break;
      case "+":
      case "=":
        command = { kind: "zoom", direction: "in" };
        break;
      case "-":
      case "_":
        command = { kind: "zoom", direction: "out" };
        break;
      case "0":
      case "Home":
        command = { kind: "reset" };
        break;
      default:
        break;
    }
    if (!command || !opts.changeView(command)) return;
    refresh();
    event.preventDefault();
  };
  refresh();
  surface.addEventListener("keydown", onKey);
  return {
    refresh,
    dispose: () => surface.removeEventListener("keydown", onKey),
  };
}

/** Keyboard pan/zoom for a focused plot canvas, mirroring {@link attachZoomPan}: arrow keys pan
 *  (Shift = larger step), +/- zoom around centre, 0 or Home resets. Drives the same
 *  {@link ViewportRef} in each axis's transformed space (log-safe). `axes:"x"` locks Y (histograms).
 *  Only acts on keys it handles, so Tab/Enter/etc. still work. Returns a disposer. */
export function attachKeyboardPanZoom(opts: {
  canvas: HTMLCanvasElement;
  getPlot: () => PlotCanvas | null;
  view: ViewportRef;
  redraw: () => void;
  axes?: "both" | "x";
  getLabel: () => string;
  openProperties: () => void;
  focusExport: () => void;
}): PlotAccessibilityBinding {
  const { canvas, getPlot, view, redraw } = opts;
  const axes = opts.axes ?? "both";
  const seed = (plot: PlotCanvas): Viewport => ({
    xMin: Math.min(plot.x.min, plot.x.max),
    xMax: Math.max(plot.x.min, plot.x.max),
    yMin: Math.min(plot.y.min, plot.y.max),
    yMax: Math.max(plot.y.min, plot.y.max),
  });
  const pan = (lo: number, hi: number, log: boolean, dir: number, step: number): [number, number] => {
    const a = tf(log, lo);
    const b = tf(log, hi);
    const d = (b - a) * step * dir;
    return [itf(log, a + d), itf(log, b + d)];
  };
  const zoom = (lo: number, hi: number, log: boolean, factor: number): [number, number] => {
    const a = tf(log, lo);
    const b = tf(log, hi);
    const c = (a + b) / 2;
    const half = ((b - a) / 2) * factor;
    return [itf(log, c - half), itf(log, c + half)];
  };
  return attachAccessiblePlotKeyboard({
    surface: canvas,
    getLabel: opts.getLabel,
    openProperties: opts.openProperties,
    focusExport: opts.focusExport,
    changeView: (command) => {
    const plot = getPlot();
    if (!plot) return false;
    if (command.kind === "reset") {
      if (view.current) {
        view.current = null;
        redraw();
        return true;
      }
      return false;
    }
    const v = view.current ?? seed(plot);
    if (command.kind === "pan") {
      const step = command.large ? 0.2 : 0.08;
      if (command.axis === "x") {
        [v.xMin, v.xMax] = pan(v.xMin, v.xMax, plot.x.log, command.direction, step);
      } else if (axes === "both") {
        [v.yMin, v.yMax] = pan(v.yMin, v.yMax, plot.y.log, command.direction, step);
      } else {
        return false;
      }
    } else {
      const factor = command.direction === "in" ? 0.83 : 1.2;
      [v.xMin, v.xMax] = zoom(v.xMin, v.xMax, plot.x.log, factor);
      if (axes === "both") [v.yMin, v.yMax] = zoom(v.yMin, v.yMax, plot.y.log, factor);
    }
    view.current = { ...v };
    redraw();
    return true;
    },
  });
}

/** ResizeObserver → rAF-debounced redraw, so a plot re-renders at the panel's real size.
 *  Returns a disposer. */
export function attachResizeRedraw(canvas: HTMLCanvasElement, redraw: () => void): () => void {
  let raf = 0;
  let lastW = canvas.clientWidth;
  let lastH = canvas.clientHeight;
  const ro = new ResizeObserver(() => {
    if (canvas.clientWidth === lastW && canvas.clientHeight === lastH) return;
    lastW = canvas.clientWidth;
    lastH = canvas.clientHeight;
    if (raf) return;
    raf = requestAnimationFrame(() => {
      raf = 0;
      redraw();
    });
  });
  ro.observe(canvas);
  return () => {
    ro.disconnect();
    if (raf) cancelAnimationFrame(raf);
  };
}

/** The values two curves hold at the SAME depth, as two lists of equal length, in the second
 *  curve's order. Paired by depth and never by position: two curves of one well need not start
 *  at the same depth or hold the same number of samples, and paired by position a curve is set
 *  against its neighbour's value a few samples away with nothing to show it. A depth only one
 *  of them holds, or where either value is missing, gives no pair. */
export function pairByDepth(
  aDepth: ArrayLike<number>,
  aValue: ArrayLike<number>,
  bDepth: ArrayLike<number>,
  bValue: ArrayLike<number>,
): [number[], number[]] {
  const at = new Map<number, number>();
  for (let i = 0; i < aDepth.length; i++) at.set(aDepth[i], aValue[i]);
  const a: number[] = [];
  const b: number[] = [];
  for (let i = 0; i < bDepth.length; i++) {
    const va = at.get(bDepth[i]);
    const vb = bValue[i];
    if (va !== undefined && Number.isFinite(va) && Number.isFinite(vb)) {
      a.push(va);
      b.push(vb);
    }
  }
  return [a, b];
}

/** An axis of a [`PlotCanvas`]: its label, its two limits, and whether it is a decade axis. */
export function plotAxis(label: string, min: number, max: number, log = false): AxisSpec {
  return { label, min, max, log, invert: false };
}

/** The two limits a set of values opens on: the smallest and the largest, with `pad` of room
 *  either side - a share of the span, or of a decade on a decade axis, where only values above
 *  zero count. Null where no value can be placed.
 *
 *  With no room asked for, the limits are the smallest and the largest value THEMSELVES, never
 *  a value worked back from a logarithm: that comes out a hair off, and the sample sitting on
 *  the limit is then counted as past it while it is drawn inside. */
export function openingLimits(values: ArrayLike<number>, log = false, pad = 0.04): [number, number] | null {
  let lo = Infinity;
  let hi = -Infinity;
  for (let i = 0; i < values.length; i++) {
    const v = values[i];
    if (!Number.isFinite(v) || (log && !(v > 0))) continue;
    if (v < lo) lo = v;
    if (v > hi) hi = v;
  }
  if (!(hi >= lo)) return null;
  if (log) return pad > 0 ? [Math.pow(10, Math.log10(lo) - pad), Math.pow(10, Math.log10(hi) + pad)] : [lo, hi];
  const room = (hi - lo) * pad || Math.abs(hi) * pad || (pad > 0 ? 1 : 0);
  return [lo - room, hi + room];
}

/** Wires one plot drawn on the shared canvas: its zoom window, Ctrl+wheel to zoom, drag to pan,
 *  double-click for the opening window again, and a redraw when the canvas changes size.
 *
 *  `draw` is given the zoomed window (null = the plot's own opening window), draws, and returns
 *  the plot it drew - or null where there was nothing to draw, in which case the canvas is left
 *  clear. The first draw is made here, at once: a draw put off to the next frame never happens
 *  in a window that is not being shown.
 *
 *  `axes: "x"` keeps the vertical range (a histogram). `pan: false` leaves a drag to the pane,
 *  for a plot where dragging already means something; the wheel and the double-click stay. */
export function attachPlot(
  canvas: HTMLCanvasElement,
  draw: (view: Viewport | null) => PlotCanvas | null,
  opts: { axes?: "both" | "x"; pan?: boolean } = {},
): { redraw: () => void; plot: () => PlotCanvas | null; dispose: () => void } {
  const view: ViewportRef = { current: null };
  let plot: PlotCanvas | null = null;
  const redraw = () => {
    fitCanvasBackingStore(canvas);
    const ctx = canvas.getContext("2d");
    if (ctx) {
      ctx.setTransform(1, 0, 0, 1, 0, 0);
      ctx.clearRect(0, 0, canvas.width, canvas.height);
    }
    plot = draw(view.current);
  };
  redraw();
  const offZoom = attachZoomPan({
    canvas,
    getPlot: () => plot,
    view,
    redraw,
    axes: opts.axes,
    onPanStart: opts.pan === false ? () => false : undefined,
  });
  const offResize = attachResizeRedraw(canvas, redraw);
  return {
    redraw,
    plot: () => plot,
    dispose: () => {
      offZoom();
      offResize();
    },
  };
}

/** Compact numeric label for tooltips/legends: 4 significant figures, trailing zeros trimmed,
 *  non-finite → "—". Keeps "0.182", "12.4", "1.05e+4" readable without axis-tick machinery. */
export function fmtValue(v: number): string {
  if (!Number.isFinite(v)) return "—";
  if (v === 0) return "0";
  const a = Math.abs(v);
  if (a >= 1e5 || a < 1e-3) return v.toExponential(2);
  const s = v.toPrecision(4);
  return s.includes(".") ? s.replace(/\.?0+$/, "") : s;
}

/** Continuous colour-bar legend for a Z-coloured scatter: a horizontal ramp in `map` from
 *  `lo`→`hi` with min / label / max captions, drawn top-right inside the plot rect. Extracted so
 *  every ramp chart (crossplot, Pickett, HFU, …) shows the same bar instead of a bespoke copy. */
export function drawColorbar(
  plot: PlotCanvas,
  opts: { map: ColormapName; lo: number; hi: number; label: string; log?: boolean },
): void {
  const { ctx } = plot;
  const r = plot.plotRect;
  const barW = 90;
  const barX = r.x0 + r.w - barW - 8;
  const barY = r.y0 + 8;
  for (let i = 0; i < barW; i++) {
    ctx.fillStyle = colormapColor(opts.map, i / (barW - 1));
    ctx.fillRect(barX + i, barY, 1, 8);
  }
  ctx.save();
  ctx.fillStyle = plot.theme.text;
  ctx.font = canvasFont(plot.theme, 9);
  ctx.textAlign = "center";
  ctx.fillText(opts.lo.toPrecision(3), barX, barY + 18);
  ctx.fillText(opts.log ? `${opts.label} (log)` : opts.label, barX + barW / 2, barY + 18);
  ctx.fillText(opts.hi.toPrecision(3), barX + barW, barY + 18);
  ctx.restore();
}

/** Wires a hover tooltip bubble onto a plot canvas. On every mouse move, `hit(px, py)` (canvas
 *  CSS-pixel coords) returns the lines to show for the sample under the cursor, or null to hide.
 *  The bubble is a `pointer-events:none` DOM node appended to `<body>` and positioned near the
 *  cursor (clamped to the viewport), so it never steals the canvas's own mouse events. Returns a
 *  disposer that removes the listeners and the node. Colours come from the `.plot-tooltip` CSS. */
export function attachScatterTooltip(
  canvas: HTMLCanvasElement,
  hit: (px: number, py: number) => string[] | null,
): () => void {
  const tip = document.createElement("div");
  tip.className = "plot-tooltip";
  tip.style.position = "fixed";
  tip.style.pointerEvents = "none";
  tip.style.zIndex = "9000";
  tip.style.display = "none";
  document.body.appendChild(tip);

  const onMove = (e: MouseEvent) => {
    const rect = canvas.getBoundingClientRect();
    const lines = hit(e.clientX - rect.left, e.clientY - rect.top);
    if (!lines || !lines.length) {
      tip.style.display = "none";
      return;
    }
    tip.textContent = "";
    for (const ln of lines) {
      const row = document.createElement("div");
      row.textContent = ln;
      tip.appendChild(row);
    }
    tip.style.display = "block";
    const pad = 14;
    let left = e.clientX + pad;
    let top = e.clientY + pad;
    if (left + tip.offsetWidth > window.innerWidth - 4) left = e.clientX - pad - tip.offsetWidth;
    if (top + tip.offsetHeight > window.innerHeight - 4) top = e.clientY - pad - tip.offsetHeight;
    tip.style.left = `${Math.max(4, left)}px`;
    tip.style.top = `${Math.max(4, top)}px`;
  };
  const onLeave = () => {
    tip.style.display = "none";
  };
  canvas.addEventListener("mousemove", onMove);
  canvas.addEventListener("mouseleave", onLeave);
  return () => {
    canvas.removeEventListener("mousemove", onMove);
    canvas.removeEventListener("mouseleave", onLeave);
    tip.remove();
  };
}

/** Blue→green→yellow→red color ramp for Z-colored crossplots; NaN → dim gray. */
export function colorRamp(values: ArrayLike<number>, min: number, max: number): string[] {
  const out: string[] = new Array(values.length);
  const nan = dimRgba(0.35);
  for (let i = 0; i < values.length; i++) {
    const v = values[i];
    if (!Number.isFinite(v)) {
      out[i] = nan;
      continue;
    }
    const t = Math.max(0, Math.min(1, (v - min) / (max - min)));
    // Piecewise hue: 220° (blue) → 0° (red).
    const hue = 220 * (1 - t);
    out[i] = `hsl(${hue.toFixed(0)}, 75%, 45%)`;
  }
  return out;
}

export type ColormapName = "rainbow" | "viridis";

/** Viridis anchor colors (perceptually uniform — readable where the rainbow's hue
 *  wheel loses order, and safe for log-scaled Z). Linear interpolation between stops. */
const VIRIDIS: [number, number, number][] = [
  [68, 1, 84], [72, 40, 120], [62, 74, 137], [49, 104, 142], [38, 130, 142],
  [31, 158, 137], [53, 183, 121], [109, 205, 89], [180, 222, 44], [253, 231, 37],
];

/** Color at t ∈ [0,1] for a named colormap. */
export function colormapColor(map: ColormapName, t: number): string {
  const tc = Math.max(0, Math.min(1, t));
  if (map === "rainbow") {
    return `hsl(${(220 * (1 - tc)).toFixed(0)}, 75%, 45%)`;
  }
  const f = tc * (VIRIDIS.length - 1);
  const i = Math.min(VIRIDIS.length - 2, Math.floor(f));
  const u = f - i;
  const c = VIRIDIS[i].map((v, k) => Math.round(v + (VIRIDIS[i + 1][k] - v) * u));
  return `rgb(${c[0]}, ${c[1]}, ${c[2]})`;
}

/** Pale sand to dark shale. Lightness falls by an even step from one anchor to the next (OKLab L
 *  0.956 down to 0.305), which is what lets more read as more. The same anchors as
 *  `PALETTE_EARTH` in `composite.rs`. */
const EARTH: [number, number, number][] = [
  [251, 241, 199], [240, 217, 137], [223, 184, 90], [201, 146, 67],
  [169, 111, 56], [132, 83, 47], [95, 60, 39], [61, 42, 32],
];

/** The colours one ramp is cut into. A shading coloured by a curve takes one of these per sample
 *  interval, on screen (one draw per colour) and in print alike (`PALETTE_STEPS` in
 *  `composite.rs`), so the two paint a value the same colour and not merely a similar one. */
export const PALETTE_STEPS = 32;

/** Which of the `PALETTE_STEPS` colours a position along the colouring curve's scale takes. A
 *  position past either end takes the end colour. `palette_bin` in `composite.rs`. */
export function paletteBin(t: number): number {
  return Math.min(PALETTE_STEPS - 1, Math.floor(Math.max(0, Math.min(1, t)) * PALETTE_STEPS));
}

/** The colour of one step of a named ramp, read at the middle of the step. An unknown or missing
 *  name is viridis. `palette_hex` in `composite.rs`; the two are pinned to the same colours. */
export function paletteHex(name: string | undefined, bin: number): string {
  const anchors = name === "earth" ? EARTH : VIRIDIS;
  const t = (Math.min(PALETTE_STEPS - 1, bin) + 0.5) / PALETTE_STEPS;
  const f = t * (anchors.length - 1);
  const i = Math.min(anchors.length - 2, Math.floor(f));
  const u = f - i;
  return "#" + anchors[i].map((v, k) => Math.round(v + (anchors[i + 1][k] - v) * u).toString(16).padStart(2, "0")).join("");
}

/** Opacity of a shading coloured by a curve when its style names none: the colour is the
 *  reading, so it is drawn solid enough to be told from its neighbours. */
export const COLOUR_FILL_OPACITY = 0.85;

/** Opacity of a shading to a track edge, and of one between two curves, when the style names
 *  none. Stated once on this side; the print states the same two (`EDGE_FILL_OPACITY` and
 *  `CROSSOVER_FILL_OPACITY` in `composite.rs`), and its header test reads these lines. */
export const EDGE_FILL_OPACITY = 0.25;
export const CROSSOVER_FILL_OPACITY = 0.3;

/** The curve that colours a curve's shading, when it has one: `fill_by`, and only on a shading to
 *  a track edge. The ONE place that question is answered on the screen side
 *  (`CurveStyle::colour_by` in `layout.rs` for the print). */
export function fillColourBy(style: { fill?: string; fill_by?: string }): string | null {
  if (style.fill !== "left" && style.fill !== "right") return null;
  return style.fill_by?.trim() || null;
}

/** Per-point colors for a continuous Z with colormap choice and optional log scaling
 *  (t computed in log10 space — a linear ramp on a log-distributed Z like permeability
 *  crams everything into one end). NaN → dim gray; log-illegal (≤0) too. */
export function colorRampEx(
  values: ArrayLike<number>,
  min: number,
  max: number,
  map: ColormapName,
  log: boolean,
): string[] {
  const lo = log ? Math.log10(min) : min;
  const hi = log ? Math.log10(max) : max;
  const out: string[] = new Array(values.length);
  const nan = dimRgba(0.35);
  for (let i = 0; i < values.length; i++) {
    const v = values[i];
    if (!Number.isFinite(v) || (log && v <= 0)) {
      out[i] = nan;
      continue;
    }
    const tv = log ? Math.log10(v) : v;
    out[i] = colormapColor(map, (tv - lo) / (hi - lo));
  }
  return out;
}

/** Fixed qualitative palette for discrete facies / cluster coloring (Tableau-10 + spares,
 *  wraps beyond 12). Distinct hues so adjacent facies are easy to tell apart. */
export const FACIES_PALETTE: string[] = [
  // Ordered as a NESTED FAMILY, and the order is load-bearing: `faciesColor` maps class i to
  // slot i, so a run with K classes shows exactly slots 0..K-1 and K defaults to 5. Each slot
  // is therefore chosen to stay separable from every slot BEFORE it, which is why the strong,
  // widely-spaced hues come first and the near-neighbours sit at the tail where only a high-K
  // run reaches them.
  "#edc948", "#2a78d6", "#e34948", "#76b7b2", "#b07aa1", "#f28e2b",
  "#8cd17d", "#9c755f", "#4e79a7", "#d37295", "#59a14f", "#ff9da7",
];

/** Neutral grey for a REJECTED sample (SB-MLA-021), deliberately outside the qualitative palette
 *  so it cannot be read as one of the clusters.
 *  Keep in sync with FACIES_REJECT_COLOR in src-tauri/src/composite.rs. */
export const REJECT_COLOR = "#9aa0a6";

/** Whether a curve is placed on a log axis: its own `scale` when it names one, otherwise the
 *  track's. Ask through this, never by comparing `scale_type` at a call site - a curve that
 *  names its own axis would then be drawn on one axis and read on the other.
 *  Mirrored by `layout.rs::CurveStyle::scale_in`. */
export function curveIsLog(trackScale: string | undefined, curveScale: string | undefined | null): boolean {
  return (curveScale === "log" || curveScale === "linear" ? curveScale : trackScale) === "log";
}

/** Line thickness as a multiple of the standard curve line: 1 when none is given or the value
 *  is not a usable number. Mirrored by `layout.rs::CurveStyle::line_width_factor`. */
export function lineWidthFactor(width: number | undefined | null): number {
  return typeof width === "number" && Number.isFinite(width) && width > 0 ? Math.min(8, Math.max(0.25, width)) : 1;
}

/** A line's dash as [drawn, gap] in CSS pixels, or `null` for a solid line. A thicker line gets
 *  a proportionally longer dash, or its gaps close up. The print converts the same two numbers
 *  to millimetres. Mirrored by `layout.rs::CurveStyle::dash_px`. */
export function lineDashPx(dash: string | undefined | null, width: number | undefined | null): [number, number] | null {
  const base = dash === "dash" ? [6, 4] : dash === "dot" ? [1.5, 3] : null;
  if (!base) return null;
  const k = Math.max(1, lineWidthFactor(width));
  return [base[0] * k, base[1] * k];
}

/** Whether a track of this kind draws point series: a point-data track, and a curve track,
 *  where they sit over the curves. Mirrored by `composite.rs::track_draws_points`. */
export function trackDrawsPoints(trackKind: string | undefined): boolean {
  const kind = trackKind ?? "curves";
  return kind === "point_data" || kind === "curves";
}

/** How a point series is drawn in a track of this kind. A point-data track gives it the display
 *  it asks for. A curve track draws it as POINTS over the curves whatever it asks for: a box or
 *  a histogram per depth bin takes the whole track width and would bury the curves, and a text
 *  label has no value to place it by. Mirrored by `composite.rs::point_display_in`. */
export function pointDisplayIn(trackKind: string | undefined, display: string | undefined): string {
  return (trackKind ?? "curves") === "point_data" ? (display ?? "points") : "points";
}

/** Where a value sits across a track, 0 at `min` and 1 at `max` — or `null` where it has no
 *  position at all.
 *
 *  **The twin of `composite.rs::value_frac`, and it must stay identical to it.** The log-view
 *  renderer used to substitute `Math.max(v, 1e-6)` instead: a permeability written as exactly 0
 *  over a tight streak then drew a continuous dip to the track edge, and the crossover shading
 *  filled the interval, while the print showed an honest gap. Zero is not a small permeability;
 *  on a log axis it has no position, and drawing one states a measurement that was never made.
 *
 *  A track whose own min or max is non-positive is refused for the same reason rather than
 *  rendered against a substituted decade, which is what made the screen and the print disagree
 *  about a whole track rather than about one sample.
 *
 *  Deliberately NOT clamped to [0, 1]: an off-scale sample is the caller's decision — a
 *  continuous curve clamps at the track edge, a point sample is skipped. */
export function valueFrac(v: number, min: number, max: number, isLog: boolean): number | null {
  if (!Number.isFinite(v)) return null;
  // A scale end that is not a number places nothing either - without this the arithmetic below
  // returned NaN, which is not null, and a builder pushed NaN vertices for it.
  if (!Number.isFinite(min) || !Number.isFinite(max)) return null;
  if (isLog) {
    if (v <= 0 || min <= 0 || max <= 0) return null;
    const span = Math.log(max) - Math.log(min);
    if (Math.abs(span) < 1e-12) return null;
    return (Math.log(v) - Math.log(min)) / span;
  }
  if (Math.abs(max - min) < 1e-12) return null;
  return (v - min) / (max - min);
}

/** Whether a scale can place ANY value: false for a non-positive end on a log axis, a scale with
 *  no span, or an end that is not a number. A builder asks this once per series so a scale that
 *  places nothing is skipped as a whole, the way the print skips it. */
export function scaleHasPositions(min: number, max: number, isLog: boolean): boolean {
  return valueFrac(min, min, max, isLog) != null;
}

/** Color for a single facies/cluster index (rounded, wraps). A NEGATIVE class is one the algorithm
 *  REJECTED — DBSCAN noise — not one of the clusters, and the wrap below would otherwise fold it
 *  back onto a real cluster's colour and draw an outlier as a legitimate facies. Any negative, not
 *  just CLUSTER_REJECT: a code this renderer does not recognise must not be painted as rock it
 *  is not. */
export function faciesColor(index: number): string {
  const i = Math.round(index);
  if (i < 0) return REJECT_COLOR;
  const n = FACIES_PALETTE.length;
  return FACIES_PALETTE[((i % n) + n) % n];
}

/** `fill: "flag"` - the colour of one class of a yes/no curve. Not zero is ON and takes the
 *  fill colour (the curve's own when none is given); zero is OFF and takes the second fill
 *  colour, or null - not painted - when none is given. A missing sample never reaches here:
 *  `classRuns` gives it no run, so "not evaluated" cannot be painted as "off". Mirrored by
 *  `composite.rs::flag_color`. */
export function flagColor(style: { color: string; fill_color?: string; fill_color2?: string }, cls: number): string | null {
  return cls !== 0 ? (style.fill_color ?? style.color) : (style.fill_color2 ?? null);
}

/** A curve drawn by CLASS rather than by value - facies blocks or a flag. It has no value axis
 *  and is never decimated. Mirrored by `CurveStyle::is_class_display` in `layout.rs`. */
export function isClassDisplay(fill: string | undefined | null): boolean {
  return fill === "blocks" || fill === "flag";
}

/** One contiguous same-class interval of a discrete class curve. */
export interface ClassRun {
  cls: number;
  top: number;
  bottom: number;
}

/** The runs a blocks track is made of, as ONE definition.
 *
 *  AUDIT-2026-08-20 finding 43. The WebGPU renderer and `composite::draw_class_blocks` each
 *  built these, and disagreed twice. Both are degenerate cases, and both would have shown up as
 *  a print that did not match the screen with nothing on either to explain why — which is the
 *  hardest kind of disagreement to chase, because each side looks internally consistent.
 *
 *  ROUNDING. `Math.round` is half-UP and Rust's `f32::round` is half-away-from-zero, so a value
 *  of exactly −0.5 was facies 0 on screen and −1 — reject grey — in print. They agree over every
 *  value a class curve is supposed to hold (`facies.rs` writes 0..K−1), so this is settled on
 *  the VIEWER's rule: a facies scheme is inspected and tuned on screen, and the print's job is
 *  to reproduce what was inspected. Rust matches with `(v + 0.5).floor()`.
 *
 *  THE LAST RUN. It extends one average sample step past its final sample, and with a single
 *  sample there is no measured step to extend by. The screen used to invent one unit — which is
 *  a metre or a foot depending on the project, so it was not even one consistent thickness —
 *  while the print drew nothing. Settled on the PRINT's rule: a lone sample states a class at a
 *  depth, not a class over an interval, and a block of invented height is a thickness the data
 *  never had. */
export function classRuns(depth: ArrayLike<number>, value: ArrayLike<number>): ClassRun[] {
  const n = Math.min(depth.length, value.length);
  const out: ClassRun[] = [];
  let runClass: number | null = null;
  let runTop = 0;
  for (let i = 0; i < n; i++) {
    const v = value[i];
    const cls = Number.isFinite(v) ? Math.round(v) : null;
    if (cls === runClass) continue;
    if (runClass !== null) out.push({ cls: runClass, top: runTop, bottom: depth[i] });
    runClass = cls;
    runTop = depth[i];
  }
  if (runClass !== null && n > 1) {
    const avgStep = (depth[n - 1] - depth[0]) / (n - 1);
    out.push({ cls: runClass, top: runTop, bottom: depth[n - 1] + avgStep });
  }
  return out;
}

/** Legend label for a facies/cluster class. A negative is the reject code (SB-MLA-021) and is
 *  named rather than numbered: "F-1" reads as a facies with a strange id, which is exactly the
 *  reading this class exists to prevent. Beside `faciesColor` so a legend cannot draw the grey
 *  swatch and label it as rock. */
export function faciesLabel(index: number): string {
  const i = Math.round(index);
  return i < 0 ? "Rejected" : `F${i}`;
}

/** Per-point categorical colors for a discrete curve (NaN → faint gray). */
export function categoricalColors(values: ArrayLike<number>): string[] {
  const out: string[] = new Array(values.length);
  const nan = dimRgba(0.35);
  for (let i = 0; i < values.length; i++) {
    const v = values[i];
    out[i] = Number.isNaN(v) ? nan : faciesColor(v);
  }
  return out;
}

/** Heuristic: does this curve look like discrete class labels (small integers, 2–16 distinct)?
 *  Used to auto-switch crossplot coloring to categorical.
 *
 *  −1 is admitted because it is the reject code (SB-MLA-021): a DBSCAN facies curve carrying even
 *  one rejected sample is still a class curve, and excluding it here would silently drop the whole
 *  curve back to a continuous colour ramp — the one presentation that makes class codes meaningless.
 *  Only −1, not any negative: the floor is what keeps this a heuristic about class labels rather
 *  than one that accepts a signed measurement. */
export function looksDiscrete(values: ArrayLike<number>): boolean {
  const seen = new Set<number>();
  let any = false;
  for (let i = 0; i < values.length; i++) {
    const v = values[i];
    if (Number.isNaN(v)) continue;
    any = true;
    if (!Number.isInteger(v) || v < -1 || v > 50) return false;
    seen.add(v);
    if (seen.size > 16) return false;
  }
  return any && seen.size >= 2 && seen.size <= 16;
}

/** Sorted distinct non-NaN integer values (facies indices actually present). */
export function distinctValues(values: ArrayLike<number>): number[] {
  const seen = new Set<number>();
  for (let i = 0; i < values.length; i++) {
    const v = values[i];
    if (!Number.isNaN(v)) seen.add(Math.round(v));
  }
  return [...seen].sort((a, b) => a - b);
}

export interface BasicStats {
  count: number;
  mean: number;
  std: number;
  min: number;
  max: number;
  p5: number;
  p25: number;
  p50: number;
  p75: number;
  p95: number;
}

export type StatisticsPopulation = "active_well" | "pooled";
export type StatisticsSelectionKind = "all_eligible" | "named";
export type StandardDeviationChoice = "sample_n_minus_one" | "population_n";

export interface PlotStatisticsInterval {
  low: number | null;
  high: number | null;
  closure: "[lo,hi)" | "[lo,+inf)" | "(-inf,hi)" | "all";
}

export interface PlotStatisticsSelection {
  kind: StatisticsSelectionKind;
  selection_id: string | null;
  label: string;
  applied: boolean;
}

export interface PlotStatisticsExclusions {
  input_count: number;
  non_finite: number;
  log_domain: number;
  validity: number;
  selection: number;
  unpaired_or_unclassified: number;
  display_hidden: number;
}

/** Complete statistics custody used by the screen and every plot-export route. */
export interface PlotStatisticsRecord {
  schema_version: 1;
  binding_channel: string;
  channel: string;
  population: StatisticsPopulation;
  well_ids: string[];
  interval: PlotStatisticsInterval;
  selection: PlotStatisticsSelection;
  finite_pair_count: number;
  exclusions: PlotStatisticsExclusions;
  percentile_interpolation: "linear_index_n_minus_one";
  standard_deviation: StandardDeviationChoice;
  values: BasicStats;
}

export interface PlotStatisticsContext {
  binding_channel: string;
  channel: string;
  population: StatisticsPopulation;
  well_ids: string[];
  interval: PlotStatisticsInterval;
  selection: PlotStatisticsSelection;
  policy: PlotRangePolicyReport;
  selection_excluded: number;
  unpaired_or_unclassified_excluded: number;
  standard_deviation: StandardDeviationChoice;
}

/** NaN-skipping summary statistics with an explicit standard-deviation estimator. */
export function basicStats(
  values: ArrayLike<number>,
  standardDeviation: StandardDeviationChoice = "sample_n_minus_one",
): BasicStats {
  let n = 0;
  let sum = 0;
  let sumSq = 0;
  let min = Infinity;
  let max = -Infinity;
  for (let i = 0; i < values.length; i++) {
    const v = values[i];
    // Reject ±Infinity too (not just NaN): a Python equation like 1/phi at phi=0 emits
    // inf into computed_curves, and one inf makes mean/max read "Infinity" and std NaN.
    if (!Number.isFinite(v)) continue;
    n++;
    sum += v;
    sumSq += v * v;
    if (v < min) min = v;
    if (v > max) max = v;
  }
  const mean = n > 0 ? sum / n : NaN;
  const divisor = standardDeviation === "sample_n_minus_one" ? n - 1 : n;
  const std = divisor > 0 ? Math.sqrt(Math.max(0, (sumSq - n * mean * mean) / divisor)) : NaN;
  return {
    count: n,
    mean,
    std,
    min: n > 0 ? min : NaN,
    max: n > 0 ? max : NaN,
    p5: percentile(values, 5),
    p25: percentile(values, 25),
    p50: percentile(values, 50),
    p75: percentile(values, 75),
    p95: percentile(values, 95),
  };
}

/** Build one internally consistent record from the already-screened analysis population. */
export function buildPlotStatisticsRecord(
  eligibleValues: ArrayLike<number>,
  context: PlotStatisticsContext,
): PlotStatisticsRecord {
  if (context.well_ids.length === 0 || context.well_ids.some((wellId) => wellId.trim() === "")) {
    throw new Error("plot statistics require every represented well identity");
  }
  if (new Set(context.well_ids).size !== context.well_ids.length) {
    throw new Error("plot statistics cannot repeat a represented well identity");
  }
  if (context.binding_channel.trim() === "") throw new Error("plot statistics require a binding channel");
  if (context.channel.trim() === "") throw new Error("plot statistics require a channel identity");
  if (context.population === "active_well" && context.well_ids.length !== 1) {
    throw new Error("active-well statistics require exactly one represented well");
  }
  if (context.population === "pooled" && context.well_ids.length < 2) {
    throw new Error("pooled statistics require at least two represented wells");
  }
  const { low, high, closure } = context.interval;
  if (closure === "[lo,hi)") {
    if (low === null || high === null || !Number.isFinite(low) || !Number.isFinite(high) || low >= high) {
      throw new Error("plot statistics interval requires increasing finite limits");
    }
  } else if (closure === "[lo,+inf)") {
    if (low === null || !Number.isFinite(low) || high !== null) {
      throw new Error("lower-bounded plot statistics require one finite low limit");
    }
  } else if (closure === "(-inf,hi)") {
    if (low !== null || high === null || !Number.isFinite(high)) {
      throw new Error("upper-bounded plot statistics require one finite high limit");
    }
  } else if (low !== null || high !== null) {
    throw new Error("all-depth statistics cannot carry numeric interval limits");
  }
  if (context.selection.label.trim() === "") throw new Error("plot statistics selection requires a label");
  if (context.selection.kind === "named" && !context.selection.selection_id?.trim()) {
    throw new Error("named plot statistics selection requires an identity");
  }
  if (context.selection.kind === "all_eligible" && context.selection.selection_id !== null) {
    throw new Error("all-eligible plot statistics selection cannot carry an identity");
  }
  if (context.selection.kind === "named" && !context.selection.applied) {
    throw new Error("a named statistics selection must be applied to its population");
  }
  if (!Number.isInteger(context.selection_excluded) || context.selection_excluded < 0) {
    throw new Error("plot statistics selection exclusion count must be a non-negative integer");
  }
  if (!Number.isInteger(context.unpaired_or_unclassified_excluded)
    || context.unpaired_or_unclassified_excluded < 0) {
    throw new Error("plot statistics unpaired/unclassified exclusion count must be a non-negative integer");
  }
  const values = basicStats(eligibleValues, context.standard_deviation);
  if (values.count + context.selection_excluded !== context.policy.analysisCount
    || values.count !== eligibleValues.length) {
    throw new Error("plot statistics values do not match the governed analysis population");
  }
  return {
    schema_version: 1,
    binding_channel: context.binding_channel,
    channel: context.channel,
    population: context.population,
    well_ids: [...context.well_ids],
    interval: { ...context.interval },
    selection: { ...context.selection },
    finite_pair_count: values.count,
    exclusions: {
      input_count: context.policy.inputCount + context.unpaired_or_unclassified_excluded,
      non_finite: context.policy.nonFiniteExcluded,
      log_domain: context.policy.logDomainExcluded,
      validity: context.policy.validityExcluded,
      selection: context.selection_excluded,
      unpaired_or_unclassified: context.unpaired_or_unclassified_excluded,
      display_hidden: context.policy.displayHidden,
    },
    percentile_interpolation: "linear_index_n_minus_one",
    standard_deviation: context.standard_deviation,
    values,
  };
}

export function plotStatisticsInterval(low: number | null, high: number | null): PlotStatisticsInterval {
  if (low !== null && !Number.isFinite(low)) throw new Error("plot statistics low interval limit must be finite");
  if (high !== null && !Number.isFinite(high)) throw new Error("plot statistics high interval limit must be finite");
  if (low !== null && high !== null) {
    if (low >= high) throw new Error("plot statistics interval limits must increase");
    return { low, high, closure: "[lo,hi)" };
  }
  if (low !== null) return { low, high: null, closure: "[lo,+inf)" };
  if (high !== null) return { low: null, high, closure: "(-inf,hi)" };
  return { low: null, high: null, closure: "all" };
}

/** Compact human-readable form for the live panel; exports retain the full structured record. */
export function formatPlotStatisticsRecord(record: PlotStatisticsRecord): string {
  const population = record.population === "active_well" ? "active well" : "pooled";
  const interval = record.interval.closure === "[lo,hi)"
    ? `[${record.interval.low},${record.interval.high})`
    : record.interval.closure === "[lo,+inf)"
      ? `[${record.interval.low},+inf)`
      : record.interval.closure === "(-inf,hi)"
        ? `(-inf,${record.interval.high})`
        : "all";
  const std = record.standard_deviation === "sample_n_minus_one" ? "sample (n-1)" : "population (n)";
  const excluded = record.exclusions;
  return `statistics[${record.channel}]: ${population} · interval=${interval} · selection=${record.selection.label}`
    + ` (applied=${record.selection.applied})`
    + ` · finite pairs=${record.finite_pair_count}`
    + ` · exclusions input=${excluded.input_count}, non-finite=${excluded.non_finite}, log-domain=${excluded.log_domain},`
    + ` validity=${excluded.validity}, selection=${excluded.selection},`
    + ` unpaired/unclassified=${excluded.unpaired_or_unclassified}, display-hidden=${excluded.display_hidden}`
    + ` · percentile=linear index (n-1) · std=${std}`;
}

export interface LinearFit {
  a: number;
  b: number;
  r2: number;
  n: number;
}

/** Least-squares fit y' = a + b·x' over valid pairs, where x'/y' are log10-transformed
 *  when the matching axis is log (so the fitted line is straight on the plot). NaN pairs
 *  and log-illegal (≤0) values are skipped. Needs ≥3 points and non-degenerate x. */
export function linearFit(
  xs: ArrayLike<number>,
  ys: ArrayLike<number>,
  xLog: boolean,
  yLog: boolean,
): LinearFit | null {
  let n = 0;
  let sx = 0;
  let sy = 0;
  let sxx = 0;
  let syy = 0;
  let sxy = 0;
  const len = Math.min(xs.length, ys.length);
  for (let i = 0; i < len; i++) {
    let x = xs[i];
    let y = ys[i];
    // Reject ±Infinity as well as NaN — one inf pair corrupts the regression sums
    // (den = n·sxx − sx² becomes NaN, so the fit silently vanishes).
    if (!Number.isFinite(x) || !Number.isFinite(y)) continue;
    if (xLog) {
      if (x <= 0) continue;
      x = Math.log10(x);
    }
    if (yLog) {
      if (y <= 0) continue;
      y = Math.log10(y);
    }
    n++;
    sx += x;
    sy += y;
    sxx += x * x;
    syy += y * y;
    sxy += x * y;
  }
  if (n < 3) return null;
  const den = n * sxx - sx * sx;
  if (Math.abs(den) < 1e-12) return null;
  const b = (n * sxy - sx * sy) / den;
  const a = (sy - b * sx) / n;
  const r2Den = den * (n * syy - sy * sy);
  const r2 = r2Den > 0 ? Math.pow(n * sxy - sx * sy, 2) / r2Den : 0;
  return { a, b, r2, n };
}

/** Percentile (p in 0–100) over a Float32Array, skipping non-finite (NaN/±Infinity) values. */
export function percentile(values: ArrayLike<number>, p: number): number {
  const clean: number[] = [];
  for (let i = 0; i < values.length; i++) {
    const v = values[i];
    if (Number.isFinite(v)) clean.push(v);
  }
  if (clean.length === 0) return NaN;
  clean.sort((a, b) => a - b);
  const idx = ((clean.length - 1) * p) / 100;
  const lo = Math.floor(idx);
  const hi = Math.ceil(idx);
  return clean[lo] + (clean[hi] - clean[lo]) * (idx - lo);
}
