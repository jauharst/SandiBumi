// Hatch tiles for shadings: the lithology patterns of a mineral column.
//
// One tile is stated ONCE, in screen pixels, and repeats in both directions. `segs` are strokes
// one pixel wide with round ends (x1, y1, x2, y2); `dots` are filled circles (x, y, radius). A
// stroke may run past the tile: the screen reads the neighbouring tiles and the print cuts each
// tile at its edge, so a stroke that meets a tile edge is stated on both sides of it.
//
// `src-tauri/src/layout.rs` holds the same table (`FILL_PATTERNS`) for the print, and the Rust
// test `the_screen_and_the_print_draw_the_same_hatch_tiles` reads THIS file and fails the build
// when the two differ. Keep one pattern on one line, with `w:` before the numbers.
import type { CurveStyle } from "./ipc";
import { CROSSOVER_FILL_OPACITY, EDGE_FILL_OPACITY, fillColourBy } from "./ui/plotCanvas";
import { STACK_OPACITY } from "./stackLayers";

export interface FillPattern {
  name: string;
  /** What the Layout properties dialog calls it. */
  label: string;
  w: number;
  h: number;
  segs: number[][];
  dots: number[][];
}

/** The hatch is drawn in one ink over the shading's own colour, on screen and in print. */
export const PATTERN_INK = "#000000";
export const PATTERN_INK_OPACITY = 0.6;
/** Stroke width of a hatch, in screen pixels. */
export const PATTERN_STROKE_PX = 1;

export const FILL_PATTERNS: FillPattern[] = [
  { name: "dots", label: "Dots (sand)", w: 8, h: 8, segs: [], dots: [[2, 2, 0.9], [6, 6, 0.9]] },
  { name: "dashes", label: "Dashes (shale)", w: 12, h: 8, segs: [[0.5, 2, 5.5, 2], [6.5, 6, 11.5, 6]], dots: [] },
  { name: "bricks", label: "Bricks (limestone)", w: 16, h: 10, segs: [[-1, 2.5, 17, 2.5], [-1, 7.5, 17, 7.5], [4, 2.5, 4, 7.5], [12, 7.5, 12, 11], [12, -1, 12, 2.5]], dots: [] },
  { name: "slant_bricks", label: "Slanted bricks (dolomite)", w: 16, h: 10, segs: [[-1, 2.5, 17, 2.5], [-1, 7.5, 17, 7.5], [5, 2.5, 3, 7.5], [13, 7.5, 11.6, 11], [12.4, -1, 11, 2.5]], dots: [] },
  { name: "diagonal", label: "Diagonal lines", w: 8, h: 8, segs: [[-1, 9, 9, -1], [-1, 1, 1, -1], [7, 9, 9, 7]], dots: [] },
  { name: "cross", label: "Crossed lines", w: 8, h: 8, segs: [[-1, 9, 9, -1], [-1, -1, 9, 9]], dots: [] },
  { name: "horizontal", label: "Horizontal lines", w: 8, h: 6, segs: [[-1, 3, 9, 3]], dots: [] },
  { name: "plus", label: "Plus signs (basement)", w: 12, h: 12, segs: [[1, 3, 5, 3], [3, 1, 3, 5], [7, 9, 11, 9], [9, 7, 9, 11]], dots: [] },
];

/** The most strokes and dots one tile may hold: the size of the arrays the shader reads. */
export const PATTERN_MAX_SEGS = 8;
export const PATTERN_MAX_DOTS = 4;

/** The hatch drawn over a curve's shading, when it has one. The ONE place that question is
 *  answered on the screen side (`CurveStyle::pattern` in `layout.rs` for the print). A shading
 *  in one colour takes a hatch: to a track edge, between two curves, and a stack layer. A
 *  shading coloured by a curve's value does not, and facies blocks and a flag do not. */
export function fillPattern(style: Pick<CurveStyle, "fill" | "fill_by" | "fill_pattern">): FillPattern | null {
  const fill = style.fill;
  if (fill !== "left" && fill !== "right" && fill !== "curve" && fill !== "stack") return null;
  if (fillColourBy(style) !== null) return null;
  const name = style.fill_pattern?.trim();
  return (name && FILL_PATTERNS.find((pattern) => pattern.name === name)) || null;
}

/** The fixed value a curve's shading is drawn against, when it has one: `fill_base`, and only on
 *  a shading between a curve and a reference (`fill: "curve"`). The ONE place that question is
 *  answered on the screen side (`CurveStyle::baseline` in `layout.rs` for the print). Where it
 *  answers, `fill_to` is not read: a shading has one reference. */
export function fillBaseline(style: Pick<CurveStyle, "fill" | "fill_base">): number | null {
  if (style.fill !== "curve") return null;
  return typeof style.fill_base === "number" && Number.isFinite(style.fill_base) ? style.fill_base : null;
}

/** What a track header shows for a hatched shading: the shading's colour, at the strength it is
 *  drawn, under its tile. null for a shading with no hatch, whose header is then what it always
 *  was - and for a shading between two curves whose reference is not in the track, because that
 *  one shades nothing. `trackCurves` are the names of the track's curves. The print's header asks
 *  the same question through `CurveStyle::pattern` (`composite.rs` `header_rows`). */
export function headerHatch(
  style: Pick<CurveStyle, "fill" | "fill_by" | "fill_pattern" | "fill_color" | "color" | "fill_opacity" | "fill_to" | "fill_base">,
  trackCurves: string[],
): { color: string; opacity: number; image: string } | null {
  const pattern = fillPattern(style);
  if (!pattern) return null;
  if (style.fill === "curve" && fillBaseline(style) === null) {
    const to = style.fill_to?.trim().toUpperCase();
    if (!to || !trackCurves.some((name) => name.trim().toUpperCase() === to)) return null;
  }
  const strength = style.fill === "stack" ? STACK_OPACITY : style.fill === "curve" ? CROSSOVER_FILL_OPACITY : EDGE_FILL_OPACITY;
  return {
    color: style.fill_color ?? style.color,
    opacity: Math.max(0, Math.min(1, style.fill_opacity ?? strength)),
    image: patternCssImage(pattern),
  };
}

/** A tile as the shader reads it: ink (4), tile width, height, half stroke and one spare (4),
 *  the number of strokes and dots (4), then the strokes and the dots, four numbers each. */
export function patternUniform(pattern: FillPattern, ink: [number, number, number, number]): Float32Array {
  const data = new Float32Array(12 + 4 * PATTERN_MAX_SEGS + 4 * PATTERN_MAX_DOTS);
  data.set(ink, 0);
  data.set([pattern.w, pattern.h, PATTERN_STROKE_PX / 2, 0], 4);
  data.set([Math.min(pattern.segs.length, PATTERN_MAX_SEGS), Math.min(pattern.dots.length, PATTERN_MAX_DOTS), 0, 0], 8);
  pattern.segs.slice(0, PATTERN_MAX_SEGS).forEach((seg, i) => data.set(seg, 12 + 4 * i));
  pattern.dots.slice(0, PATTERN_MAX_DOTS).forEach((dot, i) => data.set(dot, 12 + 4 * PATTERN_MAX_SEGS + 4 * i));
  return data;
}

/** A tile as a picture for a CSS background: the same strokes and dots, in the same ink. Used
 *  where the hatch is shown outside the log view (the choice in Layout properties). */
export function patternCssImage(pattern: FillPattern): string {
  const lines = pattern.segs
    .map(([x1, y1, x2, y2]) => `<line x1='${x1}' y1='${y1}' x2='${x2}' y2='${y2}' stroke='black' stroke-opacity='${PATTERN_INK_OPACITY}' stroke-width='${PATTERN_STROKE_PX}' stroke-linecap='round'/>`)
    .join("");
  const dots = pattern.dots.map(([x, y, r]) => `<circle cx='${x}' cy='${y}' r='${r}' fill='black' fill-opacity='${PATTERN_INK_OPACITY}'/>`).join("");
  const svg = `<svg xmlns='http://www.w3.org/2000/svg' width='${pattern.w}' height='${pattern.h}'>${lines}${dots}</svg>`;
  return `url("data:image/svg+xml,${encodeURIComponent(svg)}")`;
}
