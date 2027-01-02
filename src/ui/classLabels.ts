/**
 * The names of a class curve's numbers.
 *
 * A class curve stores a number per depth: a facies, a flag, a formation. For most of them the
 * number is all there is. For a curve written by Formation Code the project holds a name for
 * each number, and a block track, a cursor readout or a coloured crossplot that shows only "9"
 * leaves the reader to look the formation up. These are the few pure pieces every such display
 * shares, so the three cannot word it differently.
 */
import type { ClassLabels } from "../ipc";

/** One row of a key: a class that is present, and its name. */
export interface ClassKeyRow {
  code: number;
  label: string;
}

/** The key of one class curve in one well: the classes it holds there, named. */
export interface ClassKey {
  rows: ClassKeyRow[];
  /** The names may not fit: the order was rebuilt after this well's curve was written. */
  stale: boolean;
}

/** The distinct classes a curve holds, ascending. A missing sample is not a class. */
export function classesPresent(values: ArrayLike<number>): number[] {
  const seen = new Set<number>();
  for (let i = 0; i < values.length; i++) {
    const v = values[i];
    if (Number.isFinite(v)) seen.add(Math.round(v));
  }
  return [...seen].sort((a, b) => a - b);
}

/**
 * The key of a curve: every class PRESENT in `values` that has a name. Classes the well does not
 * hold are left out (a key of twenty-two formations over a well that has six is not a key), and
 * so is a class with no name, which the blocks still draw. Null when the curve has no names.
 */
export function classKey(values: ArrayLike<number>, labels: ClassLabels | null): ClassKey | null {
  if (!labels || labels.labels.length === 0) return null;
  const rows = classesPresent(values)
    .filter((code) => code >= 0 && code < labels.labels.length)
    .map((code) => ({ code, label: labels.labels[code] }));
  return rows.length ? { rows, stale: labels.stale } : null;
}

/** A class as text: its number, and its name where it has one ("1 · LESTARI"). */
export function classText(value: number, names: readonly string[] | null | undefined): string | null {
  if (!names || !Number.isFinite(value)) return null;
  const code = Math.round(value);
  if (Math.abs(value - code) > 1e-6 || code < 0 || code >= names.length) return null;
  return `${code} · ${names[code]}`;
}
