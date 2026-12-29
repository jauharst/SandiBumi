import { M_PER_FT } from "./units";

/** A depth scale placed among the tracks (`Track.kind === "depth"`): where its marks go and what
 *  it counts in. Display arithmetic only - nothing here writes or re-frames a stored curve. The
 *  print draws the same scale from `composite.rs` (`depth_scale_ticks`, `depth_scale_span`,
 *  `depth_scale_step`), and the two are pinned to the same numbers. */

interface DepthSeries {
  depth: ArrayLike<number>;
  value: ArrayLike<number>;
}

interface ReferenceTrack {
  kind?: string;
  curves: ReadonlyArray<{ curve_name: string; set_name?: string | null }>;
}

/** What a depth-scale track counts in: its first curve that has a name, or `null` for measured
 *  depth. The ONE place that question is answered on the screen side
 *  (`Track::depth_reference` in `layout.rs` for the print). */
export function depthReference<T extends ReferenceTrack>(track: T): T["curves"][number] | null {
  if (track.kind !== "depth") return null;
  return track.curves.find((curve) => curve.curve_name.trim() !== "") ?? null;
}

interface Piece {
  d0: number;
  v0: number;
  d1: number;
  v1: number;
  /** The two samples hold one value. Read off the samples themselves, before any cut, so a
   *  sliver left by a window edge is never mistaken for a level stretch. */
  flat: boolean;
  /** This piece is the first of a run - nothing arrives at its near end - and the window's top did
   *  not cut it, so its near end is the first sample the reference has there. (A sample exactly
   *  on the window's top needs no case of its own: the piece above ends there, is kept as a
   *  sliver, and marks it if it climbs or falls to it and not if it held it.) */
  starts: boolean;
  /** The window's top cut this piece, so its near end is a point INSIDE the piece. */
  cut: boolean;
}

/** The pieces of a reference that lie inside a depth window, edges included. A piece needs two
 *  neighbouring samples that are both present, so nothing crosses a gap and nothing reaches
 *  past the first or last sample. */
function pieces(series: DepthSeries, top: number, bottom: number): Piece[] {
  const { depth, value } = series;
  const n = Math.min(depth.length, value.length);
  const whole = (i: number): boolean =>
    i >= 0 &&
    i + 1 < n &&
    Number.isFinite(depth[i]) &&
    Number.isFinite(depth[i + 1]) &&
    Number.isFinite(value[i]) &&
    Number.isFinite(value[i + 1]) &&
    depth[i + 1] > depth[i];
  const out: Piece[] = [];
  for (let i = 0; i < n - 1; i++) {
    if (!whole(i)) continue;
    let d0 = depth[i];
    let d1 = depth[i + 1];
    let v0 = value[i];
    let v1 = value[i + 1];
    if (d1 < top || d0 > bottom) continue;
    const slope = (v1 - v0) / (d1 - d0);
    const flat = v1 === v0;
    const cut = d0 < top;
    const starts = !cut && !whole(i - 1);
    if (cut) {
      v0 += slope * (top - d0);
      d0 = top;
    }
    if (d1 > bottom) {
      v1 -= slope * (d1 - bottom);
      d1 = bottom;
    }
    out.push({ d0, v0, d1, v1, flat, starts, cut });
  }
  return out;
}

/** What the reference covers inside a depth window: its smallest and largest value, and the
 *  first and last depth it has a value at - `[lo, hi, first, last]`. `null` where the window
 *  holds none of it. The step is taken over `first..last`, not over the whole window. */
export function depthScaleSpan(series: DepthSeries, top: number, bottom: number): [number, number, number, number] | null {
  const found = pieces(series, top, bottom);
  if (found.length === 0) return null;
  let lo = Infinity;
  let hi = -Infinity;
  for (const { v0, v1 } of found) {
    lo = Math.min(lo, v0, v1);
    hi = Math.max(hi, v0, v1);
  }
  return [lo, hi, found[0].d0, found[found.length - 1].d1];
}

/** Most marks one depth scale may have. A reference that needs more is not a depth, and the
 *  caller says so instead of drawing the part that fitted. */
export const DEPTH_SCALE_MAX_TICKS = 2000;

/** Where a depth scale puts its marks: `[measured depth, value]` for every multiple of `step` the
 *  reference takes inside the window, in depth order - or `null` when there would be more than
 *  `DEPTH_SCALE_MAX_TICKS`. Each mark sits where the reference REACHES that value by a straight
 *  line between two neighbouring samples. Never across a gap or past the reference's ends; a
 *  value reached more than once is marked every time; a value exactly on a sample is marked
 *  once; a value HELD over several samples is marked where it first gets there, never where it
 *  leaves and never where a window happens to open inside the hold. The number of marks in a
 *  piece is counted before any is made, so a value too large to step through ends the work
 *  instead of never ending it. */
export function depthScaleTicks(series: DepthSeries, top: number, bottom: number, step: number): [number, number][] | null {
  const ticks: [number, number][] = [];
  if (!(Number.isFinite(step) && step > 0)) return ticks;
  const tol = step * 1e-9;
  for (const { d0, v0, d1, v1, flat, starts, cut } of pieces(series, top, bottom)) {
    const lo = Math.min(v0, v1);
    const hi = Math.max(v0, v1);
    const first = Math.ceil((lo - tol) / step);
    const count = Math.floor((hi + tol) / step) - first + 1;
    if (!(count >= 1)) continue;
    if (count > DEPTH_SCALE_MAX_TICKS) return null;
    for (let j = 0; j < count; j++) {
      const u = (first + j) * step;
      if (flat || Math.abs(u - v0) <= tol) {
        // The near end. The piece that arrived here has marked it already, and a level piece only
        // holds a value. It is marked here only when the reference gets to it at this very
        // sample, or the window's top cut a sloping piece on the value.
        if (starts || (cut && !flat)) ticks.push([d0, u]);
      } else {
        ticks.push([Math.min(d1, Math.max(d0, d0 + ((u - v0) / (v1 - v0)) * (d1 - d0))), u]);
      }
    }
    if (ticks.length > DEPTH_SCALE_MAX_TICKS) return null;
  }
  ticks.sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  // A sample on the window's top is handed over by the sliver above it and, where a run starts
  // there, by the piece below; two samples at one depth do the same.
  return ticks.filter((t, i) => i === 0 || t[0] !== ticks[i - 1][0] || t[1] !== ticks[i - 1][1]);
}

/** A round step near `target` from the 1 / 2 / 5 series - `nice_step` in `composite.rs`. */
function niceStep(target: number): number {
  if (!(target > 0)) return 1;
  const base = Math.pow(10, Math.floor(Math.log10(target)));
  const f = target / base;
  return (f < 1.5 ? 1 : f < 3.5 ? 2 : f < 7.5 ? 5 : 10) * base;
}

/** The step between labelled marks: round, and wide enough that two labels are at least `gap`
 *  apart on a scale `length` long (both in pixels here, millimetres in print). */
export function depthScaleStep(span: number, length: number, gap: number): number {
  if (!(Number.isFinite(span) && span > 0 && length > 0)) return 1;
  return niceStep((span * gap) / length);
}

/** A mark's label: whole numbers for a step of one or more, as many decimals as the step needs
 *  below that, and zero is "0", never "-0". */
export function depthScaleLabel(value: number, step: number): string {
  const decimals = step >= 1 ? 0 : -Math.floor(Math.log10(step));
  return (Math.abs(value) < step * 1e-6 ? 0 : value).toFixed(decimals);
}

/** The depth unit a reference's stored values are in, or `null` when it is not a depth. A
 *  recorded depth unit wins; TVD and TVDSS with no recorded unit are in the project's own unit,
 *  which is how the survey writes them; `F` alone is a temperature, never feet. */
export function depthReferenceUnit(name: string, unit: string | undefined, stored: "M" | "FT"): "M" | "FT" | null {
  const u = (unit ?? "").trim().toUpperCase();
  if (["M", "METER", "METERS", "METRE", "METRES"].includes(u)) return "M";
  if (["FT", "FEET", "FOOT"].includes(u)) return "FT";
  return ["TVD", "TVDSS"].includes(name.trim().toUpperCase()) ? stored : null;
}

/** The factor that takes a reference's stored values to the depth unit on display. A reference
 *  that is not a depth (a two-way time) is shown as stored: it has no business being multiplied
 *  by a length factor. */
export function depthValueFactor(name: string, unit: string | undefined, stored: "M" | "FT", display: "M" | "FT"): number {
  const from = depthReferenceUnit(name, unit, stored);
  if (from === null || from === display) return 1;
  return from === "FT" ? M_PER_FT : 1 / M_PER_FT;
}
