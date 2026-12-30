/** Display arithmetic shared by the log view's stacked column and its crossover shading. Nothing
 *  here writes or re-frames a stored curve: a series is read in memory at another series' depths. */

interface DepthSeries {
  depth: ArrayLike<number>;
  value: ArrayLike<number>;
}

/** Opacity of a stack layer when its style names none: a volume column is read as solid colour,
 *  unlike an edge fill that has to let the grid show through. Same value in the print
 *  (`STACK_OPACITY` in `composite.rs`). */
export const STACK_OPACITY = 0.85;

/** Interpolates a series onto arbitrary depths. Two curves in one track need not share a
 *  sampling — a 0.1 m image-derived curve and a 0.5 m wireline curve routinely do not — so the
 *  reference is read at the styled curve's own depths. Returns NaN outside the reference's depth
 *  range or across a NaN gap, so shading stops where the reference genuinely stops rather than
 *  being extrapolated. The cursor walks forward and only restarts when the caller sweeps
 *  backwards, keeping a full pass linear. Mirrored by `composite.rs::interpolate_display_series`. */
export function makeSampler(series: DepthSeries): (depth: number) => number {
  const d = series.depth;
  const v = series.value;
  const n = Math.min(d.length, v.length);
  let i = 0;
  return (depth: number): number => {
    if (n < 2 || depth < d[0] || depth > d[n - 1]) return NaN;
    if (i > n - 2 || d[i] > depth) i = 0;
    while (i < n - 2 && d[i + 1] < depth) i++;
    const d0 = d[i];
    const d1 = d[i + 1];
    const v0 = v[i];
    const v1 = v[i + 1];
    if (Number.isNaN(v0) || Number.isNaN(v1)) return NaN;
    return d1 === d0 ? v0 : v0 + ((v1 - v0) * (depth - d0)) / (d1 - d0);
  };
}

/** A series read at another series' depths, for COLOURING a shading. Unlike `makeSampler`, a
 *  depth that is exactly one of the series' own samples gives that sample's value and nothing
 *  else: `makeSampler` answers such a depth from the pair of samples ABOVE it, so a sample just
 *  below a gap read as missing and the first interval after every gap went unshaded. Between two
 *  samples the value is the straight line, never across a missing one and never past either end.
 *  Rounded to single precision, as the stored samples are, so the print gets the same number.
 *  `composite.rs::sample_at_depths` is the same reader. */
export function sampleAtDepths(series: DepthSeries, depth: ArrayLike<number>): Float32Array {
  const d = series.depth;
  const v = series.value;
  const n = Math.min(d.length, v.length);
  const out = new Float32Array(depth.length).fill(NaN);
  let j = 0;
  for (let k = 0; k < depth.length; k++) {
    const at = depth[k];
    if (j > 0 && d[j - 1] > at) j = 0;
    while (j < n && d[j] < at) j++;
    if (j >= n) continue;
    if (d[j] === at) {
      out[k] = v[j];
      continue;
    }
    if (j === 0) continue;
    const v0 = v[j - 1];
    const v1 = v[j];
    if (Number.isNaN(v0) || Number.isNaN(v1)) continue;
    out[k] = v0 + ((v1 - v0) * (at - d[j - 1])) / (d[j] - d[j - 1]);
  }
  return out;
}

/** Where one layer of a stack sits (`fill: "stack"`): `lower` is the running total of the layers
 *  below it, `upper` is that plus the layer itself, both on the layer's OWN depths. A layer below
 *  that is missing at a depth adds nothing there, so the layers above carry on from the last
 *  total instead of the whole column vanishing in every zone whose model lacks one mineral. The
 *  layer's own missing sample stays missing: it draws nothing there. Mirrored by
 *  `composite.rs::stack_layer_bounds`; the two are pinned to the same numbers. */
export function stackLayerBounds(below: ReadonlyArray<DepthSeries>, series: DepthSeries): { lower: Float32Array; upper: Float32Array } {
  const n = Math.min(series.depth.length, series.value.length);
  const lower = new Float32Array(n);
  for (const layer of below) {
    const at = makeSampler(layer);
    for (let i = 0; i < n; i++) {
      const v = at(series.depth[i]);
      if (Number.isFinite(v)) lower[i] += v;
    }
  }
  const upper = new Float32Array(n);
  for (let i = 0; i < n; i++) upper[i] = Number.isFinite(series.value[i]) ? lower[i] + series.value[i] : NaN;
  return { lower, upper };
}
