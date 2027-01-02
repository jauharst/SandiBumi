import type { CurveStyle, Layout, Track, TrackCurveSeries } from "./ipc";
import {
  COLOUR_FILL_OPACITY, CROSSOVER_FILL_OPACITY, EDGE_FILL_OPACITY, classRuns, curveIsLog, faciesColor, fillColourBy, flagColor, isClassDisplay, lineDashPx, lineWidthFactor,
  paletteBin, paletteHex, valueFrac,
} from "./ui/plotCanvas";
import { appState } from "./state";
import { pxPerUnitAt1to1 } from "./units";
import { trackCurveKey } from "./trackCurveRequest";
import { STACK_OPACITY, makeSampler, sampleAtDepths, stackLayerBounds } from "./stackLayers";
import { PATTERN_INK, PATTERN_INK_OPACITY, PATTERN_MAX_DOTS, PATTERN_MAX_SEGS, fillBaseline, fillPattern, patternUniform, type FillPattern } from "./fillPatterns";

/** Where a value sits across a track, in NDC, or null when it has no position at all. The
 *  question is the print's (`composite.rs::value_frac`) and is asked through `valueFrac`, so the
 *  screen and the deliverable cannot disagree about it; a continuous reading then CLAMPS at the
 *  track edge - only its existence is in question. */
function ndcX(v: number, min: number, max: number, isLog: boolean, leftNdc: number, rightNdc: number): number | null {
  const f = valueFrac(v, min, max, isLog);
  if (f == null) return null;
  return leftNdc + Math.max(0, Math.min(1, f)) * (rightNdc - leftNdc);
}

/** The triangles of a shading coloured by a curve, grouped by colour step - two triangles per
 *  sample interval between the curve and its track edge, in the (NDC-x, raw-depth) space the
 *  line geometry uses. The interval's colour is the mean of the colouring curve's two ends, or
 *  its upper end alone on a stepped curve, read on the colouring curve's own min, max and axis;
 *  an interval where either curve is missing or has no place on its axis is left out. Pure, so
 *  the rule is tested without a GPU. `composite.rs::draw_colour_fill` is the same rule. */
export function colourFillTriangles(
  series: { depth: ArrayLike<number>; value: ArrayLike<number> },
  style: { min: number; max: number; fill?: string; draw_style?: string },
  by: { series: { depth: ArrayLike<number>; value: ArrayLike<number> }; min: number; max: number; log: boolean },
  scaleType: "linear" | "log",
  trackLeftNdc: number,
  trackRightNdc: number,
): Map<number, number[]> {
  const xAt = (v: number): number | null => ndcX(v, style.min, style.max, scaleType === "log", trackLeftNdc, trackRightNdc);
  // The scale's ends in single precision, as the print holds them: a value exactly on a colour
  // step's boundary must not fall one side on screen and the other on paper.
  const tAt = (v: number): number | null => {
    const f = valueFrac(v, Math.fround(by.min), Math.fround(by.max), by.log);
    return f == null ? null : Math.max(0, Math.min(1, f));
  };
  const colouring = sampleAtDepths(by.series, series.depth);
  const edge = style.fill === "left" ? trackLeftNdc : trackRightNdc;
  const step = style.draw_style === "step";
  const trisByBin = new Map<number, number[]>();
  const n = Math.min(series.depth.length, series.value.length);
  for (let i = 0; i < n - 1; i++) {
    const d0 = series.depth[i];
    const d1 = series.depth[i + 1];
    const x0 = xAt(series.value[i]);
    const t0 = tAt(colouring[i]);
    if (x0 == null || t0 == null) continue;
    let x1 = x0;
    let t = t0;
    if (!step) {
      const nx1 = xAt(series.value[i + 1]);
      const t1 = tAt(colouring[i + 1]);
      if (nx1 == null || t1 == null) continue;
      x1 = nx1;
      t = (t0 + t1) / 2;
    }
    const bin = paletteBin(t);
    let tris = trisByBin.get(bin);
    if (!tris) trisByBin.set(bin, (tris = []));
    tris.push(x0, d0, edge, d0, x1, d1, edge, d0, edge, d1, x1, d1);
  }
  return trisByBin;
}

const VERTEX_SHADER = /* wgsl */ `
struct Transform {
  topDepth: f32,
  pxPerUnit: f32,
  canvasHeightPx: f32,
  _pad: f32,
};
@group(0) @binding(0) var<uniform> transform: Transform;

@vertex
fn main(@location(0) position: vec2<f32>) -> @builtin(position) vec4<f32> {
  let pxY = (position.y - transform.topDepth) * transform.pxPerUnit;
  let ndcY = 1.0 - 2.0 * pxY / transform.canvasHeightPx;
  return vec4<f32>(position.x, ndcY, 0.0, 1.0);
}
`;

const FRAGMENT_SHADER = /* wgsl */ `
struct ColorUniform {
  color: vec4<f32>,
};
@group(0) @binding(1) var<uniform> colorU: ColorUniform;

@fragment
fn main() -> @location(0) vec4<f32> {
  return colorU.color;
}
`;

// A hatch over a shading. It is a SECOND draw of the shading's own triangles: the plain colour
// first, by the shader above, then this one, which paints the ink where a stroke or a dot of the
// tile lies and nothing elsewhere. So a shading with no hatch is drawn exactly as it always was.
//
// The tile repeats in screen pixels, and its rows are counted from depth zero, not from the top
// of the pane: the hatch then scrolls with the rock under it and does not swim over it. A point
// is tested against the tile it is in and the eight around it, because a stroke may run past
// its own tile. The canvas has one drawing pixel for each screen pixel (see `resize`), so the
// position the shader is given is already in the units the tile is stated in.
const PATTERN_FRAGMENT_SHADER = /* wgsl */ `
struct Transform {
  topDepth: f32,
  pxPerUnit: f32,
  canvasHeightPx: f32,
  _pad: f32,
};
@group(0) @binding(0) var<uniform> transform: Transform;

struct PatternUniform {
  ink: vec4<f32>,
  tile: vec4<f32>,
  counts: vec4<f32>,
  segs: array<vec4<f32>, ${PATTERN_MAX_SEGS}>,
  dots: array<vec4<f32>, ${PATTERN_MAX_DOTS}>,
};
@group(0) @binding(1) var<uniform> pat: PatternUniform;

fn strokeDistance(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
  let ab = b - a;
  let t = clamp(dot(p - a, ab) / max(dot(ab, ab), 0.000001), 0.0, 1.0);
  return length(p - a - ab * t);
}

@fragment
fn main(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
  let size = pat.tile.xy;
  let at = vec2<f32>(frag.x, frag.y + transform.topDepth * transform.pxPerUnit);
  let p = at - floor(at / size) * size;
  var d = 1000000.0;
  for (var oy = -1; oy <= 1; oy++) {
    for (var ox = -1; ox <= 1; ox++) {
      let q = p - vec2<f32>(f32(ox), f32(oy)) * size;
      for (var i = 0; i < i32(pat.counts.x); i++) {
        d = min(d, strokeDistance(q, pat.segs[i].xy, pat.segs[i].zw) - pat.tile.z);
      }
      for (var i = 0; i < i32(pat.counts.y); i++) {
        d = min(d, length(q - pat.dots[i].xy) - pat.dots[i].z);
      }
    }
  }
  // Half a pixel of soft edge, so a slanted stroke is not a staircase.
  let cover = clamp(0.5 - d, 0.0, 1.0);
  if (cover <= 0.0) {
    discard;
  }
  return vec4<f32>(pat.ink.rgb, pat.ink.a * cover);
}
`;

// A curve line that is thicker than the standard one, or dashed. A WebGPU line primitive is one
// pixel wide and has no dash, so such a line is drawn as a thin rectangle per segment, widened
// in SCREEN pixels by the vertex shader. Each vertex carries both ends of its segment, so the
// widening follows the pan and the zoom without the geometry ever being rebuilt - the same
// bargain the plain line makes by carrying its raw depth.
//
// The dash is cut by distance along the line. That distance is the horizontal run (in pixels)
// plus the depth run (in pixels): the horizontal part is carried per vertex as a running total
// and the depth part is the depth itself, so the two scale separately with the pane width and
// the depth zoom and the pattern stays continuous from one sample to the next.
const STYLED_VERTEX_SHADER = /* wgsl */ `
struct Transform {
  topDepth: f32,
  pxPerUnit: f32,
  canvasHeightPx: f32,
  canvasWidthPx: f32,
};
@group(0) @binding(0) var<uniform> transform: Transform;

struct Out {
  @builtin(position) position: vec4<f32>,
  @location(0) along: f32,
};

fn toPx(p: vec2<f32>) -> vec2<f32> {
  return vec2<f32>((p.x + 1.0) * 0.5 * transform.canvasWidthPx, (p.y - transform.topDepth) * transform.pxPerUnit);
}

@vertex
fn main(
  @location(0) p0: vec2<f32>,
  @location(1) p1: vec2<f32>,
  @location(2) corner: vec2<f32>,
  @location(3) run: f32,
) -> Out {
  let a = toPx(p0);
  let b = toPx(p1);
  var dir = b - a;
  let len = length(dir);
  if (len > 1e-6) { dir = dir / len; } else { dir = vec2<f32>(0.0, 1.0); }
  let normal = vec2<f32>(-dir.y, dir.x);
  // corner.x picks the end (0 or 1), corner.y is the signed half width. Each end is carried
  // half a width past the sample, so a blocky curve's corners close instead of notching.
  let here = mix(a, b, corner.x) + normal * corner.y + dir * (corner.x * 2.0 - 1.0) * abs(corner.y);
  var out: Out;
  out.position = vec4<f32>(
    here.x / transform.canvasWidthPx * 2.0 - 1.0,
    1.0 - 2.0 * here.y / transform.canvasHeightPx,
    0.0,
    1.0,
  );
  out.along = 0.5 * transform.canvasWidthPx * run + mix(p0.y, p1.y, corner.x) * transform.pxPerUnit;
  return out;
}
`;

const STYLED_FRAGMENT_SHADER = /* wgsl */ `
struct LineUniform {
  color: vec4<f32>,
  // x: drawn length, y: gap, both in pixels. Zero for a solid line.
  dash: vec4<f32>,
};
@group(0) @binding(1) var<uniform> lineU: LineUniform;

@fragment
fn main(@location(0) along: f32) -> @location(0) vec4<f32> {
  let period = lineU.dash.x + lineU.dash.y;
  if (period > 0.0 && (along - floor(along / period) * period) > lineU.dash.x) {
    discard;
  }
  return lineU.color;
}
`;

/** Floats per vertex of a styled line: both segment ends, the corner, the running total. */
const STYLED_STRIDE = 7;
/** The six corners of one segment's rectangle, as [which end, which side]. */
const STYLED_QUAD: [number, number][] = [[0, -1], [0, 1], [1, 1], [0, -1], [1, 1], [1, -1]];

/** Expands a line-list (x0, depth0, x1, depth1 per segment) into the styled line's rectangles.
 *  `halfWidthPx` is half the line's thickness in CSS pixels. Exported for the test. */
export function styledLineVertices(segments: ArrayLike<number>, halfWidthPx: number): Float32Array {
  const count = Math.floor(segments.length / 4);
  const out = new Float32Array(count * 6 * STYLED_STRIDE);
  let run = 0;
  let o = 0;
  for (let s = 0; s < count; s++) {
    const x0 = segments[s * 4];
    const d0 = segments[s * 4 + 1];
    const x1 = segments[s * 4 + 2];
    const d1 = segments[s * 4 + 3];
    const run0 = run;
    run += Math.abs(x1 - x0);
    for (const [end, side] of STYLED_QUAD) {
      out[o++] = x0;
      out[o++] = d0;
      out[o++] = x1;
      out[o++] = d1;
      out[o++] = end;
      out[o++] = side * halfWidthPx;
      out[o++] = end ? run : run0;
    }
  }
  return out;
}

interface ViewState {
  topDepth: number;
  pxPerUnit: number;
}

interface CurveGeometry {
  curveName: string;
  vertexBuffer: GPUBuffer;
  vertexCount: number;
  hidden: boolean;
  // Each curve owns its own color buffer + bind group (written once at load time) rather
  // than sharing one mutated per draw: queue.writeBuffer isn't synchronized with the
  // encoder, so reusing a single buffer across draws in a loop makes every draw see only
  // the last-written color once the GPU actually executes them.
  bindGroup: GPUBindGroup;
  /** The line is thicker than standard or dashed: `vertexBuffer` holds rectangles for the
   *  styled pipeline instead of a line-list. */
  styled?: boolean;
  /** Optional shading between the curve and a track edge (triangle-list, alpha-blended). */
  fillVertexBuffer?: GPUBuffer;
  fillVertexCount?: number;
  fillBindGroup?: GPUBindGroup;
  /** The hatch drawn over the shading, when the curve asks for one: the same triangles drawn a
   *  second time with the pattern pipeline. */
  patternBindGroup?: GPUBindGroup;
}

interface ReadoutSample {
  curveName: string;
  value: number;
}

// CSS px per STORED depth unit at a true 1:1 print scale — 96 CSS px/in ÷ 0.0254 m/in for
// metres, exactly 96 × 12 for feet. A named "1:N" scale is therefore pxPerUnit1to1() / N.
//
// This used to be a metres-only constant, which meant every named scale on a foot-indexed
// well was mislabelled by 3.28× (engineering review F2e). It reads the PROJECT unit, never
// the display unit: "1:200" claims 200 units of rock per unit of paper, so it depends on
// how long a stored unit physically is, not on which unit the reader prefers.
function pxPerUnit1to1(): number {
  return pxPerUnitAt1to1(appState.projectDepthUnit.get());
}
// Open at a 1:2000 overview (≈212 m of section in a 400 px pane) — a real, honest ratio.
// The old 96/100 = 0.96 was labelled "1:100" but was actually ~1:3937, and the dropdown's
// true 1:100 then clamped to 20 (see MAX_PX_PER_UNIT), so 1:20/1:50/1:100 all looked identical.
const defaultPxPerUnit = (): number => pxPerUnit1to1() / 2000;
// Zoom bounds, shared by setScale/zoomAt so every path clamps identically. Max = a true 1:10
// (finer than any preset); min ≈ 1:189000 (frames a whole deep well when zoomed fully out).
const MIN_PX_PER_UNIT = 0.02;
const maxPxPerUnit = (): number => pxPerUnit1to1() / 10;

/**
 * Multi-track hardware-accelerated log viewer. Given a Layout (tracks + per-curve
 * scale/color), per-track pixel weights, and the decimated curve series for a well, lays
 * every curve's line-list geometry out once (CPU side) with the RAW depth value baked into
 * each vertex — the vertex shader converts depth -> pixel -> NDC dynamically from a
 * depth/scale uniform, so panning and zooming never require rebuilding geometry.
 */
export class LogCanvasRenderer {
  private canvas: HTMLCanvasElement;
  private device!: GPUDevice;
  private context!: GPUCanvasContext;
  private pipeline!: GPURenderPipeline;
  private fillPipeline!: GPURenderPipeline;
  private styledPipeline!: GPURenderPipeline;
  private patternPipeline!: GPURenderPipeline;
  private uniformBuffer!: GPUBuffer;
  private bindGroupLayout!: GPUBindGroupLayout;
  private patternBindGroupLayout!: GPUBindGroupLayout;

  private curves: CurveGeometry[] = [];
  private depthMin = 0;
  private depthMax = 1;
  private seriesByName = new Map<string, TrackCurveSeries>();
  /** Horizontal extents (0–1 canvas fractions) per track, for cursor hit-testing. */
  private trackRanges: { title: string; leftFrac: number; rightFrac: number }[] = [];

  private view: ViewState = { topDepth: 0, pxPerUnit: defaultPxPerUnit() };
  private dirty = true;
  private running = false;
  /** Cached clear color read from --bg-panel. getComputedStyle forces a style recalc, and a
   *  drag-pan marks every frame dirty, so we read it once and only re-read on a theme change
   *  (repaint() clears this). The color only changes when the theme does. */
  private cachedBgColor: string | null = null;
  /** Teardown for listeners attached to `window` (they outlive the removed canvas) and
   *  any pending timers, run in dispose() so a closed log view leaks nothing. */
  private cleanups: Array<() => void> = [];

  public onViewSettled: (() => void) | null = null;

  /** Fires after every rendered frame (pan/zoom included) so overlays drawn on a
   *  separate 2D canvas — core points, annotations — stay glued to the view. */
  public onFrameRendered: (() => void) | null = null;
  /** `trackTitle` is the track under the cursor's X (null when off every track). */
  public onCursorMove: ((depth: number | null, samples: ReadoutSample[], trackTitle: string | null) => void) | null = null;

  constructor(canvas: HTMLCanvasElement) {
    this.canvas = canvas;
  }

  async init(): Promise<void> {
    if (!navigator.gpu) {
      throw new Error("WebGPU is not supported in this environment");
    }
    const adapter = await navigator.gpu.requestAdapter();
    if (!adapter) {
      throw new Error("Failed to acquire a WebGPU adapter");
    }
    this.device = await adapter.requestDevice();

    const context = this.canvas.getContext("webgpu");
    if (!context) {
      throw new Error("Failed to acquire a WebGPU canvas context");
    }
    this.context = context;

    const format = navigator.gpu.getPreferredCanvasFormat();
    this.context.configure({ device: this.device, format, alphaMode: "opaque" });

    this.uniformBuffer = this.device.createBuffer({
      size: 16,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });

    const vertexModule = this.device.createShaderModule({ code: VERTEX_SHADER });
    const fragmentModule = this.device.createShaderModule({ code: FRAGMENT_SHADER });

    this.bindGroupLayout = this.device.createBindGroupLayout({
      entries: [
        { binding: 0, visibility: GPUShaderStage.VERTEX, buffer: { type: "uniform" } },
        { binding: 1, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "uniform" } },
      ],
    });

    const pipelineLayout = this.device.createPipelineLayout({ bindGroupLayouts: [this.bindGroupLayout] });
    const vertexState: GPUVertexState = {
      module: vertexModule,
      entryPoint: "main",
      buffers: [{ arrayStride: 2 * 4, attributes: [{ shaderLocation: 0, offset: 0, format: "float32x2" }] }],
    };

    this.pipeline = this.device.createRenderPipeline({
      layout: pipelineLayout,
      vertex: vertexState,
      fragment: { module: fragmentModule, entryPoint: "main", targets: [{ format }] },
      primitive: { topology: "line-list" },
    });

    // Curve-fill shading: same shaders, triangle topology, straight alpha blending.
    this.fillPipeline = this.device.createRenderPipeline({
      layout: pipelineLayout,
      vertex: vertexState,
      fragment: {
        module: fragmentModule,
        entryPoint: "main",
        targets: [
          {
            format,
            blend: {
              color: { srcFactor: "src-alpha", dstFactor: "one-minus-src-alpha", operation: "add" },
              alpha: { srcFactor: "one", dstFactor: "one-minus-src-alpha", operation: "add" },
            },
          },
        ],
      },
      primitive: { topology: "triangle-list" },
    });

    // A hatch over a shading: the fill's triangles and vertex shader, its own fragment shader.
    // The view (pan and zoom) is read by the fragment shader too, so the layout differs.
    this.patternBindGroupLayout = this.device.createBindGroupLayout({
      entries: [
        { binding: 0, visibility: GPUShaderStage.VERTEX | GPUShaderStage.FRAGMENT, buffer: { type: "uniform" } },
        { binding: 1, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "uniform" } },
      ],
    });
    this.patternPipeline = this.device.createRenderPipeline({
      layout: this.device.createPipelineLayout({ bindGroupLayouts: [this.patternBindGroupLayout] }),
      vertex: vertexState,
      fragment: {
        module: this.device.createShaderModule({ code: PATTERN_FRAGMENT_SHADER }),
        entryPoint: "main",
        targets: [
          {
            format,
            blend: {
              color: { srcFactor: "src-alpha", dstFactor: "one-minus-src-alpha", operation: "add" },
              alpha: { srcFactor: "one", dstFactor: "one-minus-src-alpha", operation: "add" },
            },
          },
        ],
      },
      primitive: { topology: "triangle-list" },
    });

    // Thick or dashed curve lines: rectangles widened in the vertex shader.
    this.styledPipeline = this.device.createRenderPipeline({
      layout: pipelineLayout,
      vertex: {
        module: this.device.createShaderModule({ code: STYLED_VERTEX_SHADER }),
        entryPoint: "main",
        buffers: [
          {
            arrayStride: STYLED_STRIDE * 4,
            attributes: [
              { shaderLocation: 0, offset: 0, format: "float32x2" },
              { shaderLocation: 1, offset: 8, format: "float32x2" },
              { shaderLocation: 2, offset: 16, format: "float32x2" },
              { shaderLocation: 3, offset: 24, format: "float32" },
            ],
          },
        ],
      },
      fragment: {
        module: this.device.createShaderModule({ code: STYLED_FRAGMENT_SHADER }),
        entryPoint: "main",
        targets: [{ format }],
      },
      primitive: { topology: "triangle-list" },
    });

    this.attachPanHandlers();
    this.attachCursorHandler();
    this.startLoop();
  }

  /** Lays out every track's curves using `trackWeights` (keyed by track title) for column
   *  proportions, and centers the view on the data if this is the first load. */
  loadLayout(
    layout: Layout,
    series: TrackCurveSeries[],
    trackWeights: Map<string, number>,
    preserveDepthRange = false,
  ): void {
    this.seriesByName = new Map(series.map((s) => [s.curve_name, s]));

    if (!preserveDepthRange) {
      let depthMin = Infinity;
      let depthMax = -Infinity;
      for (const s of series) {
        for (const d of s.depth) {
          if (d < depthMin) depthMin = d;
          if (d > depthMax) depthMax = d;
        }
      }
      const isFirstLoad = this.curves.length === 0 && this.depthMin === 0 && this.depthMax === 1;
      if (!Number.isFinite(depthMin) || !Number.isFinite(depthMax) || depthMin === depthMax) {
        depthMin = 0;
        depthMax = 1;
      }
      this.depthMin = depthMin;
      this.depthMax = depthMax;
      if (isFirstLoad) {
        this.view.topDepth = depthMin;
      }
    }

    const previousHidden = new Map(this.curves.map((c) => [c.curveName, c.hidden]));
    for (const c of this.curves) {
      c.vertexBuffer.destroy();
      c.fillVertexBuffer?.destroy();
    }
    this.curves = [];

    const totalWeight = layout.tracks.reduce((sum, t) => sum + (trackWeights.get(t.title) ?? 150), 0) || 1;
    let cumulativeWeight = 0;
    this.trackRanges = [];

    for (const track of layout.tracks) {
      const weight = trackWeights.get(track.title) ?? 150;
      const trackLeftFrac = cumulativeWeight / totalWeight;
      cumulativeWeight += weight;
      const trackRightFrac = cumulativeWeight / totalWeight;
      this.trackRanges.push({ title: track.title, leftFrac: trackLeftFrac, rightFrac: trackRightFrac });
      // Well-diagram, point-data, array-log, image and depth-scale tracks keep their column (so the
      // overlay can draw into it) but contribute no curve geometry — all five live entirely
      // on the 2D overlay canvas.
      const kind = track.kind ?? "curves";
      if (kind === "well_diagram" || kind === "point_data" || kind === "array_log" || kind === "image" || kind === "depth") continue;
      const trackLeftNdc = -1 + 2 * trackLeftFrac;
      const trackRightNdc = -1 + 2 * trackRightFrac;

      const stack = track.curves.filter((c) => c.fill === "stack");
      // A curve is placed on its own axis when it names one, otherwise on the track's.
      const axisOf = (c: CurveStyle): "linear" | "log" => (curveIsLog(track.scale_type, c.scale) ? "log" : "linear");
      for (const curveStyle of track.curves) {
        const seriesKey = trackCurveKey(curveStyle);
        const s = this.seriesByName.get(seriesKey);
        if (!s) continue;
        if (isClassDisplay(curveStyle.fill)) {
          // Facies blocks take the palette colour of each class; a flag takes one colour where
          // it is not zero. Both cut their intervals with the same run rule.
          const colourOf =
            curveStyle.fill === "flag" ? (cls: number) => flagColor(curveStyle, cls) : (cls: number) => faciesColor(cls);
          for (const geometry of this.buildBlockGeometries(s, curveStyle, colourOf, trackLeftNdc, trackRightNdc, seriesKey)) {
            geometry.hidden = previousHidden.get(geometry.curveName) ?? false;
            this.curves.push(geometry);
          }
          continue;
        }
        // A stack layer is drawn at the running total of the layers before it plus itself, on
        // the FIRST layer's scale, and shaded back to the total below - the crossover shading
        // with one colour, so the print (`composite.rs::draw_stack_layer`) and the screen build
        // it from the same two pieces. The series the readout reads is untouched.
        const layerIndex = stack.indexOf(curveStyle);
        if (layerIndex >= 0) {
          const below = stack
            .slice(0, layerIndex)
            .map((c) => this.seriesByName.get(trackCurveKey(c)))
            .filter((b): b is TrackCurveSeries => !!b);
          const { lower, upper } = stackLayerBounds(below, s);
          const scale = { min: stack[0].min, max: stack[0].max };
          const layerStyle: CurveStyle = {
            ...curveStyle,
            ...scale,
            fill: "none",
            fill_color2: undefined,
            fill_opacity: curveStyle.fill_opacity ?? STACK_OPACITY,
          };
          const total: TrackCurveSeries = { curve_name: s.curve_name, depth: s.depth, value: upper };
          const base: TrackCurveSeries = { curve_name: s.curve_name, depth: s.depth, value: lower };
          // The whole stack is one quantity: every layer goes on the FIRST layer's axis too.
          const stackAxis = axisOf(stack[0]);
          const shading = this.buildCrossoverGeometries(
            total, layerStyle, { series: base, ...scale, log: stackAxis === "log" }, stackAxis,
            trackLeftNdc, trackRightNdc, seriesKey, fillPattern(curveStyle),
          );
          const line = this.buildCurveGeometry(total, layerStyle, stackAxis, trackLeftNdc, trackRightNdc, seriesKey);
          for (const g of line ? [...shading, line] : shading) {
            g.hidden = previousHidden.get(g.curveName) ?? false;
            this.curves.push(g);
          }
          continue;
        }
        // A shading coloured by a curve's value is its own set of geometries (one per colour),
        // so the line is built without a shading of its own. A colouring curve that is not in
        // this track colours nothing; it is never drawn in one plain colour instead.
        const colourBy = fillColourBy(curveStyle);
        if (colourBy) {
          const by = this.resolveSibling(track, curveStyle, colourBy, true);
          if (by) {
            for (const g of this.buildColourFillGeometries(s, curveStyle, by, axisOf(curveStyle), trackLeftNdc, trackRightNdc, seriesKey)) {
              g.hidden = previousHidden.get(g.curveName) ?? false;
              this.curves.push(g);
            }
          }
        }
        const geometry = this.buildCurveGeometry(
          s,
          colourBy ? { ...curveStyle, fill: "none" } : curveStyle,
          axisOf(curveStyle),
          trackLeftNdc,
          trackRightNdc,
          seriesKey,
        );
        if (geometry) {
          geometry.hidden = previousHidden.get(geometry.curveName) ?? false;
          this.curves.push(geometry);
        }
        // Crossover shading is its own geometry pair (one colour each side), because the
        // fill pipeline binds a single colour uniform per draw. They carry this curve's
        // name, so hiding the curve hides its shading with it.
        if (curveStyle.fill === "curve") {
          const reference = this.resolveCrossover(track, curveStyle, s);
          if (reference) {
            for (const g of this.buildCrossoverGeometries(
              s, curveStyle, reference, axisOf(curveStyle), trackLeftNdc, trackRightNdc, seriesKey,
            )) {
              g.hidden = previousHidden.get(g.curveName) ?? false;
              this.curves.push(g);
            }
          }
        }
      }
    }

    this.dirty = true;
  }

  /** Toggles a curve's visibility without rebuilding any geometry. */
  setCurveHidden(curveName: string, hidden: boolean): void {
    for (const c of this.curves) {
      if (c.curveName === curveName) c.hidden = hidden;
    }
    this.dirty = true;
  }

  private buildCurveGeometry(
    series: TrackCurveSeries,
    style: {
      curve_name: string;
      color: string;
      min: number;
      max: number;
      draw_style?: "line" | "step";
      // "blocks" never reaches here — loadLayout routes it to buildBlockGeometries.
      // "curve" draws its line here and its shading in buildCrossoverGeometries. "stack"
      // arrives as "none": loadLayout hands this the running total and shades it itself.
      fill?: "none" | "left" | "right" | "curve" | "blocks" | "stack" | "flag";
      fill_color?: string;
      fill_opacity?: number;
      line_width?: number;
      line_dash?: "dash" | "dot";
    },
    scaleType: "linear" | "log",
    trackLeftNdc: number,
    trackRightNdc: number,
    seriesKey: string,
  ): CurveGeometry | null {
    const n = Math.min(series.depth.length, series.value.length);
    const positions: number[] = [];

    // Shared with the print (`composite.rs::value_frac`) so the screen and the deliverable
    // cannot disagree about where a value sits, or whether it HAS a place at all. `null` is a
    // real answer: a non-positive sample on a log axis has no position, and the substitution
    // this used to make (`Math.max(v, 1e-6)`) drew a permeability of zero as a continuous dip
    // to the track edge - a measurement that was never made - while the print showed a gap.
    const valueToNdcX = (v: number): number | null =>
      ndcX(v, style.min, style.max, scaleType === "log", trackLeftNdc, trackRightNdc);

    // "step": the sample's value holds all the way down to the next sample before it jumps,
    // so each interval draws two segments (a vertical hold, then a horizontal jump) instead
    // of one diagonal. Same corner the composite exporter builds.
    const step = style.draw_style === "step";
    for (let i = 0; i < n - 1; i++) {
      const v0 = series.value[i];
      const v1 = series.value[i + 1];
      // A step curve HOLDS v0 down to the next sample's depth even when that next sample is
      // missing - which is the stated contract and what the print does. Skipping the whole
      // interval made the last sample before every gap draw as a zero-length tick: a blocked
      // VSH ended one sample short of every washout, and a zone-constant curve lost the bottom
      // of its interval. The gap then starts where the missing sample actually is.
      if (Number.isNaN(v0)) continue;
      if (Number.isNaN(v1) && !step) continue;
      // Y is the RAW depth value — the vertex shader converts it to a pixel/NDC position
      // dynamically from the current pan/zoom uniform, so this buffer never needs rebuilding
      // just because the user panned or changed the vertical scale.
      const x0 = valueToNdcX(v0);
      if (x0 == null) continue;
      const x1 = Number.isNaN(v1) ? null : valueToNdcX(v1);
      const d0 = series.depth[i];
      const d1 = series.depth[i + 1];
      if (step) {
        positions.push(x0, d0, x0, d1);
        // The jump to the next sample only exists if there IS a next sample.
        if (x1 != null) positions.push(x0, d1, x1, d1);
      } else if (x1 != null) {
        positions.push(x0, d0, x1, d1);
      }
    }

    if (positions.length === 0) return null;

    // The standard solid line stays the one-pixel line-list it has always been. Only a line
    // that asks for a thickness or a dash becomes rectangles for the styled pipeline.
    const widthPx = lineWidthFactor(style.line_width);
    const dash = lineDashPx(style.line_dash, style.line_width);
    const styled = widthPx !== 1 || dash !== null;
    const data = styled ? styledLineVertices(positions, widthPx / 2) : new Float32Array(positions);
    const vertexBuffer = this.device.createBuffer({
      size: data.byteLength,
      usage: GPUBufferUsage.VERTEX | GPUBufferUsage.COPY_DST,
    });
    this.device.queue.writeBuffer(vertexBuffer, 0, data);

    // A styled line's uniform carries its dash after the colour.
    const colorData = styled
      ? new Float32Array([...hexToRgba(style.color), dash?.[0] ?? 0, dash?.[1] ?? 0, 0, 0])
      : new Float32Array(hexToRgba(style.color));
    const colorBuffer = this.device.createBuffer({
      size: colorData.byteLength,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });
    this.device.queue.writeBuffer(colorBuffer, 0, colorData);

    const bindGroup = this.device.createBindGroup({
      layout: this.bindGroupLayout,
      entries: [
        { binding: 0, resource: { buffer: this.uniformBuffer } },
        { binding: 1, resource: { buffer: colorBuffer } },
      ],
    });

    const geometry: CurveGeometry = {
      curveName: seriesKey,
      vertexBuffer,
      vertexCount: styled ? data.length / STYLED_STRIDE : data.length / 2,
      hidden: false,
      bindGroup,
      styled,
    };

    // Shading between the curve and a track edge: two triangles per sample segment,
    // in the same (NDC-x, raw-depth-y) space the line geometry uses.
    if (style.fill === "left" || style.fill === "right") {
      const edgeNdc = style.fill === "left" ? trackLeftNdc : trackRightNdc;
      const fillPositions: number[] = [];
      for (let i = 0; i < n - 1; i++) {
        const v0 = series.value[i];
        const v1 = series.value[i + 1];
        // Mirrors the line loop exactly: the shading may not cover an interval the line does
        // not draw, or a value with no position on the axis. A sample the axis cannot place
        // used to be substituted and then SHADED, which is the same false statement twice.
        if (Number.isNaN(v0)) continue;
        if (Number.isNaN(v1) && !step) continue;
        const x0 = valueToNdcX(v0);
        if (x0 == null) continue;
        // A stepped curve's shading is a rectangle per interval, not a wedge — the held
        // value bounds it on both sides.
        const x1 = step ? x0 : valueToNdcX(v1);
        if (x1 == null) continue;
        const d0 = series.depth[i];
        const d1 = series.depth[i + 1];
        fillPositions.push(x0, d0, edgeNdc, d0, x1, d1, edgeNdc, d0, edgeNdc, d1, x1, d1);
      }
      if (fillPositions.length > 0) {
        const fillData = new Float32Array(fillPositions);
        const fillVertexBuffer = this.device.createBuffer({
          size: fillData.byteLength,
          usage: GPUBufferUsage.VERTEX | GPUBufferUsage.COPY_DST,
        });
        this.device.queue.writeBuffer(fillVertexBuffer, 0, fillData);

        const rgba = hexToRgba(style.fill_color ?? style.color);
        rgba[3] = Math.max(0, Math.min(1, style.fill_opacity ?? EDGE_FILL_OPACITY));
        const fillColorBuffer = this.device.createBuffer({
          size: 16,
          usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
        });
        this.device.queue.writeBuffer(fillColorBuffer, 0, new Float32Array(rgba));

        geometry.fillVertexBuffer = fillVertexBuffer;
        geometry.fillVertexCount = fillData.length / 2;
        geometry.fillBindGroup = this.device.createBindGroup({
          layout: this.bindGroupLayout,
          entries: [
            { binding: 0, resource: { buffer: this.uniformBuffer } },
            { binding: 1, resource: { buffer: fillColorBuffer } },
          ],
        });
        geometry.patternBindGroup = this.patternBindGroupFor(fillPattern(style));
      }
    }

    return geometry;
  }

  /** Discrete class curve (fill: "blocks", e.g. FACIES): contiguous same-class runs become
   *  full-track-width rectangles, one geometry per class so each draw keeps the single-color
   *  uniform contract. Colors come from the shared facies palette, matching the crossplot's
   *  categorical coloring. NaN runs stay empty (background shows through). */
  private buildBlockGeometries(
    series: TrackCurveSeries,
    style: { curve_name: string; fill_opacity?: number },
    colourOf: (cls: number) => string | null,
    trackLeftNdc: number,
    trackRightNdc: number,
    seriesKey: string,
  ): CurveGeometry[] {
    const n = Math.min(series.depth.length, series.value.length);
    if (n === 0) return [];

    const trisByClass = new Map<number, number[]>();
    const pushRun = (cls: number, top: number, bottom: number): void => {
      let tris = trisByClass.get(cls);
      if (!tris) trisByClass.set(cls, (tris = []));
      tris.push(
        trackLeftNdc, top, trackRightNdc, top, trackLeftNdc, bottom,
        trackRightNdc, top, trackRightNdc, bottom, trackLeftNdc, bottom,
      );
    };

    for (const run of classRuns(series.depth, series.value)) {
      pushRun(run.cls, run.top, run.bottom);
    }

    const alpha = Math.max(0, Math.min(1, style.fill_opacity ?? 0.85));
    const out: CurveGeometry[] = [];
    for (const [cls, tris] of trisByClass) {
      // A class with no colour is one this display does not paint - a flag that is off.
      const colour = colourOf(cls);
      if (colour == null) continue;
      const fillData = new Float32Array(tris);
      const fillVertexBuffer = this.device.createBuffer({
        size: fillData.byteLength,
        usage: GPUBufferUsage.VERTEX | GPUBufferUsage.COPY_DST,
      });
      this.device.queue.writeBuffer(fillVertexBuffer, 0, fillData);

      const rgba = hexToRgba(colour);
      rgba[3] = alpha;
      const colorBuffer = this.device.createBuffer({
        size: 16,
        usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
      });
      this.device.queue.writeBuffer(colorBuffer, 0, new Float32Array(rgba));

      const bindGroup = this.device.createBindGroup({
        layout: this.bindGroupLayout,
        entries: [
          { binding: 0, resource: { buffer: this.uniformBuffer } },
          { binding: 1, resource: { buffer: colorBuffer } },
        ],
      });

      out.push({
        curveName: seriesKey,
        // No line geometry for block curves — the line pass draws 0 vertices.
        vertexBuffer: this.device.createBuffer({ size: 8, usage: GPUBufferUsage.VERTEX }),
        vertexCount: 0,
        hidden: false,
        bindGroup,
        fillVertexBuffer,
        fillVertexCount: fillData.length / 2,
        fillBindGroup: bindGroup,
      });
    }
    return out;
  }

  /** Finds the reference curve for `fill: "curve"` shading. The reference must be another
   *  curve in the SAME track, because its own min/max is what positions it — that
   *  compatible scaling is the entire meaning of a neutron-density crossover. */
  private resolveCrossover(
    track: Track,
    style: CurveStyle,
    own: TrackCurveSeries,
  ): { series: TrackCurveSeries; min: number; max: number; log: boolean } | null {
    // A shading to a FIXED VALUE is the same shading, against a reference that holds that value
    // at every depth of this curve and sits on this curve's own min, max and axis
    // (`composite.rs` builds the same reference for the print).
    const base = fillBaseline(style);
    if (base !== null) {
      return {
        series: { curve_name: style.curve_name, depth: own.depth, value: new Float32Array(own.depth.length).fill(base) },
        min: style.min,
        max: style.max,
        log: curveIsLog(track.scale_type, style.scale),
      };
    }
    return this.resolveSibling(track, style, style.fill_to);
  }

  /** A curve of the SAME track by name, with its own min, max and axis - what a crossover is
   *  shaded against and what a colour-by shading reads its colour from. A curve's own name finds
   *  itself. A name that is not in the track resolves to nothing. */
  private resolveSibling(
    track: Track,
    style: CurveStyle,
    name: string | undefined,
    ownNameIsSelf = false,
  ): { series: TrackCurveSeries; min: number; max: number; log: boolean } | null {
    const to = name?.trim().toUpperCase();
    if (!to) return null;
    const matches = track.curves.filter((c) => c.curve_name.trim().toUpperCase() === to);
    // A curve coloured by its own name is coloured by ITSELF: with the same curve twice in a
    // track (a second copy on a backup scale) the first of that name is another scale.
    const self = ownNameIsSelf && style.curve_name.trim().toUpperCase() === to ? style : undefined;
    const refStyle =
      self ??
      matches.find((candidate) => (candidate.set_name?.trim() || null) === (style.set_name?.trim() || null)) ??
      matches[0];
    if (!refStyle) return null;
    const series = this.seriesByName.get(trackCurveKey(refStyle));
    if (!series) return null;
    return { series, min: refStyle.min, max: refStyle.max, log: curveIsLog(track.scale_type, refStyle.scale) };
  }

  /** A shading to a track edge whose colour follows a curve's value (`fillColourBy`): one
   *  fill-only geometry per colour step, because the fill pipeline binds one colour per draw -
   *  the split `buildBlockGeometries` uses. Each sample interval takes the colour the ramp gives
   *  the colouring curve there: the mean of its two ends, or the upper end alone on a stepped
   *  curve, read on the colouring curve's OWN min, max and axis. Where the colouring curve is
   *  missing or has no place on its axis the interval is not shaded. Same rule, same 32 colours
   *  as the print (`composite.rs::draw_colour_fill`). */
  private buildColourFillGeometries(
    series: TrackCurveSeries,
    style: CurveStyle,
    by: { series: TrackCurveSeries; min: number; max: number; log: boolean },
    scaleType: "linear" | "log",
    trackLeftNdc: number,
    trackRightNdc: number,
    seriesKey: string,
  ): CurveGeometry[] {
    const trisByBin = colourFillTriangles(series, style, by, scaleType, trackLeftNdc, trackRightNdc);

    const alpha = Math.max(0, Math.min(1, style.fill_opacity ?? COLOUR_FILL_OPACITY));
    const out: CurveGeometry[] = [];
    for (const [bin, tris] of trisByBin) {
      const fillData = new Float32Array(tris);
      const fillVertexBuffer = this.device.createBuffer({ size: fillData.byteLength, usage: GPUBufferUsage.VERTEX | GPUBufferUsage.COPY_DST });
      this.device.queue.writeBuffer(fillVertexBuffer, 0, fillData);
      const rgba = hexToRgba(paletteHex(style.fill_palette, bin));
      rgba[3] = alpha;
      const colorBuffer = this.device.createBuffer({ size: 16, usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST });
      this.device.queue.writeBuffer(colorBuffer, 0, new Float32Array(rgba));
      const bindGroup = this.device.createBindGroup({
        layout: this.bindGroupLayout,
        entries: [
          { binding: 0, resource: { buffer: this.uniformBuffer } },
          { binding: 1, resource: { buffer: colorBuffer } },
        ],
      });
      out.push({
        curveName: seriesKey,
        // No line geometry here - the curve's own geometry draws the line.
        vertexBuffer: this.device.createBuffer({ size: 8, usage: GPUBufferUsage.VERTEX }),
        vertexCount: 0,
        hidden: false,
        bindGroup,
        fillVertexBuffer,
        fillVertexCount: fillData.length / 2,
        fillBindGroup: bindGroup,
      });
    }
    return out;
  }

  /** Crossover shading (fill: "curve"): the area between this curve and a reference curve,
   *  coloured by which side this curve is on. Two fill-only geometries — one per side —
   *  because the fill pipeline binds a single colour uniform per draw, the same split
   *  buildBlockGeometries uses. Where the pair crosses inside a sample interval the quad is
   *  split at the crossing so the colours meet exactly on the crossover. A NaN on either
   *  curve leaves that interval unshaded; separation is never inferred across a gap. */
  private buildCrossoverGeometries(
    series: TrackCurveSeries,
    style: CurveStyle,
    reference: { series: TrackCurveSeries; min: number; max: number; log: boolean },
    scaleType: "linear" | "log",
    trackLeftNdc: number,
    trackRightNdc: number,
    seriesKey: string,
    /** The hatch over the shading. A stack layer hands its own in, because the style it is
     *  built with no longer says it is a stack layer. */
    pattern: FillPattern | null = fillPattern(style),
  ): CurveGeometry[] {
    // Shared with the print (`composite.rs::draw_crossover`, through `value_frac`), like the
    // curve line above: a non-positive value or scale end on a log axis has NO position, so the
    // interval is left unshaded rather than shaded against a floor the data never had.
    // Each curve of the pair is placed on its OWN min, max and axis, as its own line is drawn.
    const toNdc = (v: number, min: number, max: number, log = scaleType === "log"): number | null =>
      ndcX(v, min, max, log, trackLeftNdc, trackRightNdc);

    const sampleRef = makeSampler(reference.series);
    const step = style.draw_style === "step";
    const leftTris: number[] = [];
    const rightTris: number[] = [];
    const quad = (
      bucket: number[],
      xa0: number, xb0: number, d0: number,
      xa1: number, xb1: number, d1: number,
    ): void => {
      bucket.push(xa0, d0, xb0, d0, xb1, d1, xa0, d0, xb1, d1, xa1, d1);
    };

    const n = Math.min(series.depth.length, series.value.length);
    for (let i = 0; i < n - 1; i++) {
      const d0 = series.depth[i];
      const d1 = series.depth[i + 1];
      // A NaN on either curve, or a value with no position, leaves the interval unshaded - a
      // crossover is never inferred across a gap.
      const a0 = toNdc(series.value[i], style.min, style.max);
      const b0 = toNdc(sampleRef(d0), reference.min, reference.max, reference.log);
      if (a0 == null || b0 == null) continue;
      let a1 = a0;
      let b1 = b0;
      if (!step) {
        // A stepped curve holds its value across the interval, so both edges stay vertical
        // and the pair can never cross inside one interval.
        const na1 = toNdc(series.value[i + 1], style.min, style.max);
        const nb1 = toNdc(sampleRef(d1), reference.min, reference.max, reference.log);
        if (na1 == null || nb1 == null) continue;
        a1 = na1;
        b1 = nb1;
      }
      const s0 = a0 - b0;
      const s1 = a1 - b1;
      if (s0 < 0 !== s1 < 0 && s0 !== s1) {
        const t = s0 / (s0 - s1);
        const dm = d0 + (d1 - d0) * t;
        const xm = a0 + (a1 - a0) * t;
        (s0 < 0 ? leftTris : rightTris).push(a0, d0, b0, d0, xm, dm);
        (s1 < 0 ? leftTris : rightTris).push(xm, dm, b1, d1, a1, d1);
      } else {
        quad(s0 < 0 ? leftTris : rightTris, a0, b0, d0, a1, b1, d1);
      }
    }

    const alpha = Math.max(0, Math.min(1, style.fill_opacity ?? CROSSOVER_FILL_OPACITY));
    const leftColor = style.fill_color ?? style.color;
    const out: CurveGeometry[] = [];
    for (const [tris, hex] of [
      [leftTris, leftColor],
      [rightTris, style.fill_color2 ?? leftColor],
    ] as [number[], string][]) {
      if (tris.length === 0) continue;
      const fillData = new Float32Array(tris);
      const fillVertexBuffer = this.device.createBuffer({
        size: fillData.byteLength,
        usage: GPUBufferUsage.VERTEX | GPUBufferUsage.COPY_DST,
      });
      this.device.queue.writeBuffer(fillVertexBuffer, 0, fillData);

      const rgba = hexToRgba(hex);
      rgba[3] = alpha;
      const colorBuffer = this.device.createBuffer({
        size: 16,
        usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
      });
      this.device.queue.writeBuffer(colorBuffer, 0, new Float32Array(rgba));

      const bindGroup = this.device.createBindGroup({
        layout: this.bindGroupLayout,
        entries: [
          { binding: 0, resource: { buffer: this.uniformBuffer } },
          { binding: 1, resource: { buffer: colorBuffer } },
        ],
      });

      out.push({
        curveName: seriesKey,
        // Shading only — the curve's own line geometry is built separately.
        vertexBuffer: this.device.createBuffer({ size: 8, usage: GPUBufferUsage.VERTEX }),
        vertexCount: 0,
        hidden: false,
        bindGroup,
        fillVertexBuffer,
        fillVertexCount: fillData.length / 2,
        fillBindGroup: bindGroup,
        patternBindGroup: this.patternBindGroupFor(pattern),
      });
    }
    return out;
  }

  /** What the pattern pipeline needs to draw one hatch: the view and the tile. Nothing when
   *  the shading has no hatch. */
  private patternBindGroupFor(pattern: FillPattern | null): GPUBindGroup | undefined {
    if (!pattern) return undefined;
    const ink = hexToRgba(PATTERN_INK);
    ink[3] = PATTERN_INK_OPACITY;
    const data = patternUniform(pattern, ink as [number, number, number, number]);
    const buffer = this.device.createBuffer({ size: data.byteLength, usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST });
    this.device.queue.writeBuffer(buffer, 0, data);
    return this.device.createBindGroup({
      layout: this.patternBindGroupLayout,
      entries: [
        { binding: 0, resource: { buffer: this.uniformBuffer } },
        { binding: 1, resource: { buffer } },
      ],
    });
  }

  /** Sets the vertical scale directly (px per depth unit). Prefer setScaleRatio for "1:N". */
  setScale(pxPerUnit: number): void {
    this.view.pxPerUnit = Math.min(maxPxPerUnit(), Math.max(MIN_PX_PER_UNIT, pxPerUnit));
    this.dirty = true;
    this.onViewSettled?.();
  }

  /** Sets a true print-style vertical scale of 1:ratio (e.g. 200 → 1:200). */
  setScaleRatio(ratio: number): void {
    if (ratio > 0 && Number.isFinite(ratio)) this.setScale(pxPerUnit1to1() / ratio);
  }

  /** The current true vertical scale as the N in "1:N" (derived from the live pxPerUnit),
   *  so the UI can show the real scale after a zoom instead of a stale preset. */
  getScaleRatio(): number {
    return pxPerUnit1to1() / this.view.pxPerUnit;
  }

  /** Multiplies the current scale by `factor`, re-centering on the currently visible midpoint. */
  stepZoom(factor: number): void {
    this.zoomAt(this.canvas.clientHeight / 2 || 0.5, factor);
  }

  /** Zooms by `factor` while keeping the depth under `pixelY` (canvas-Y) fixed — the
   *  natural "zoom toward the cursor" gesture used by Ctrl+scroll. */
  zoomAt(pixelY: number, factor: number): void {
    const anchorDepth = this.view.topDepth + pixelY / this.view.pxPerUnit;
    this.view.pxPerUnit = Math.min(maxPxPerUnit(), Math.max(MIN_PX_PER_UNIT, this.view.pxPerUnit * factor));
    this.view.topDepth = anchorDepth - pixelY / this.view.pxPerUnit;
    this.dirty = true;
    this.onViewSettled?.();
  }

  resetView(): void {
    this.view.topDepth = this.depthMin;
    this.view.pxPerUnit = defaultPxPerUnit();
    this.dirty = true;
    this.onViewSettled?.();
  }

  /** Pans (keeping the current scale) so `depth` sits near the top of the viewport —
   *  used when a formation top is selected in the Wells & Tops pane. */
  scrollToDepth(depth: number): void {
    const height = this.canvas.clientHeight || 1;
    this.view.topDepth = depth - 0.08 * (height / this.view.pxPerUnit);
    this.dirty = true;
    this.onViewSettled?.();
  }

  getScale(): number {
    return this.view.pxPerUnit;
  }

  /** Full data depth range (not the currently visible viewport), for the report header. */
  getDataDepthRange(): [number, number] {
    return [this.depthMin, this.depthMax];
  }

  private attachPanHandlers(): void {
    let dragging = false;
    let lastY = 0;
    let settleHandle: number | undefined;

    const scheduleSettled = () => {
      if (settleHandle !== undefined) window.clearTimeout(settleHandle);
      settleHandle = window.setTimeout(() => this.onViewSettled?.(), 150);
    };

    // Both drag and scroll only pan depth — zoom is a deliberate action via the vertical
    // scale selector / zoom buttons, matching how real log-plot software separates the two.
    this.canvas.addEventListener("pointerdown", (e) => {
      dragging = true;
      lastY = e.clientY;
    });
    // A drag must keep panning when the pointer leaves the canvas, so these live on
    // `window` — which means they survive the canvas being removed on panel close. Keep
    // named references and remove them in dispose(), or every closed log view leaks one
    // pointerup + one pointermove that keep firing (and pin this renderer) for the app's life.
    const onWindowPointerUp = () => {
      dragging = false;
    };
    const onWindowPointerMove = (e: PointerEvent) => {
      if (!dragging) return;
      const dy = e.clientY - lastY;
      lastY = e.clientY;
      this.view.topDepth -= dy / this.view.pxPerUnit;
      this.dirty = true;
      scheduleSettled();
    };
    window.addEventListener("pointerup", onWindowPointerUp);
    window.addEventListener("pointermove", onWindowPointerMove);
    this.cleanups.push(() => {
      window.removeEventListener("pointerup", onWindowPointerUp);
      window.removeEventListener("pointermove", onWindowPointerMove);
      if (settleHandle !== undefined) window.clearTimeout(settleHandle);
    });
    this.canvas.addEventListener(
      "wheel",
      (e) => {
        e.preventDefault();
        if (e.ctrlKey) {
          // Ctrl+scroll = zoom the depth scale toward the cursor (up = zoom in).
          const rect = this.canvas.getBoundingClientRect();
          this.zoomAt(e.clientY - rect.top, e.deltaY < 0 ? 1.15 : 1 / 1.15);
        } else {
          // Plain scroll pans depth.
          this.view.topDepth += e.deltaY / this.view.pxPerUnit;
          this.dirty = true;
          scheduleSettled();
        }
      },
      { passive: false },
    );
  }

  /** Converts a pixel-Y offset within the canvas to a depth. */
  private pixelYToDepth(pixelY: number): number {
    return this.view.topDepth + pixelY / this.view.pxPerUnit;
  }

  /** Returns the [top, bottom] depth currently visible in the canvas, for the depth axis. */
  getVisibleDepthRange(): [number, number] {
    const height = this.canvas.clientHeight || 1;
    return [this.pixelYToDepth(0), this.pixelYToDepth(height)];
  }

  /** Horizontal extent of every track as canvas-width fractions, for overlay drawing. */
  getTrackRanges(): { title: string; leftFrac: number; rightFrac: number }[] {
    return this.trackRanges.map((t) => ({ ...t }));
  }

  /** The track whose horizontal extent contains the given canvas-X fraction. */
  private trackAtFrac(xFrac: number): string | null {
    for (const t of this.trackRanges) {
      if (xFrac >= t.leftFrac && xFrac < t.rightFrac) return t.title;
    }
    return null;
  }

  private attachCursorHandler(): void {
    this.canvas.addEventListener("pointermove", (e) => {
      const rect = this.canvas.getBoundingClientRect();
      const pixelY = e.clientY - rect.top;
      const depth = this.pixelYToDepth(pixelY);
      const xFrac = rect.width > 0 ? (e.clientX - rect.left) / rect.width : -1;
      const trackTitle = this.trackAtFrac(xFrac);

      if (depth < this.depthMin || depth > this.depthMax) {
        this.onCursorMove?.(null, [], trackTitle);
        return;
      }

      const samples: ReadoutSample[] = [];
      for (const [name, series] of this.seriesByName) {
        samples.push({ curveName: name, value: nearestValue(series, depth) });
      }
      this.onCursorMove?.(depth, samples, trackTitle);
    });
    this.canvas.addEventListener("pointerleave", () => this.onCursorMove?.(null, [], null));
  }

  /** Requests a redraw on the next frame with the data already loaded — used when only
   *  presentation changed (e.g. theme colors, read from CSS vars at render time). */
  repaint(): void {
    this.cachedBgColor = null; // theme may have changed — re-read --bg-panel next frame
    this.dirty = true;
  }

  private startLoop(): void {
    if (this.running) return;
    this.running = true;
    const frame = () => {
      if (!this.running) return;
      if (this.dirty) {
        this.render();
        this.dirty = false;
        this.onFrameRendered?.();
      }
      requestAnimationFrame(frame);
    };
    requestAnimationFrame(frame);
  }

  stop(): void {
    this.running = false;
  }

  /** Syncs the drawing-buffer size to the element's CSS size after a dock-panel resize.
   *  WebGPU's swapchain picks up the new canvas size on the next getCurrentTexture(). */
  resize(): void {
    const w = this.canvas.clientWidth;
    const h = this.canvas.clientHeight;
    if (w > 0 && h > 0 && (this.canvas.width !== w || this.canvas.height !== h)) {
      this.canvas.width = w;
      this.canvas.height = h;
    }
    this.dirty = true;
  }

  /** Stops the loop and releases GPU resources (called when a dock panel closes). */
  dispose(): void {
    this.stop();
    for (const c of this.cleanups) c();
    this.cleanups = [];
    for (const c of this.curves) {
      c.vertexBuffer.destroy();
      c.fillVertexBuffer?.destroy();
    }
    this.curves = [];
    this.device?.destroy();
  }

  private render(): void {
    const heightPx = this.canvas.clientHeight || 1;
    // The fourth value is the pane width, read only by the styled-line shader.
    const uniformData = new Float32Array([this.view.topDepth, this.view.pxPerUnit, heightPx, this.canvas.clientWidth || 1]);
    this.device.queue.writeBuffer(this.uniformBuffer, 0, uniformData);

    const encoder = this.device.createCommandEncoder();
    if (this.cachedBgColor === null) {
      // Detached canvases (inactive dockview tab) report empty computed styles — fall back
      // to the root element so the clear color tracks the active theme, not the light default.
      this.cachedBgColor =
        getComputedStyle(this.canvas).getPropertyValue("--bg-panel").trim() ||
        getComputedStyle(document.documentElement).getPropertyValue("--bg-panel").trim() ||
        "#fbf7ee";
    }
    const clear = hexToRgba(this.cachedBgColor);
    const pass = encoder.beginRenderPass({
      colorAttachments: [
        {
          view: this.context.getCurrentTexture().createView(),
          clearValue: { r: clear[0], g: clear[1], b: clear[2], a: 1 },
          loadOp: "clear",
          storeOp: "store",
        },
      ],
    });
    // Fills first, so curve lines draw on top of the shading.
    pass.setPipeline(this.fillPipeline);
    for (const curve of this.curves) {
      if (curve.hidden || !curve.fillVertexBuffer || !curve.fillBindGroup) continue;
      pass.setBindGroup(0, curve.fillBindGroup);
      pass.setVertexBuffer(0, curve.fillVertexBuffer);
      pass.draw(curve.fillVertexCount!);
    }
    // Then the hatches, over the shadings and under every line.
    pass.setPipeline(this.patternPipeline);
    for (const curve of this.curves) {
      if (curve.hidden || !curve.fillVertexBuffer || !curve.patternBindGroup) continue;
      pass.setBindGroup(0, curve.patternBindGroup);
      pass.setVertexBuffer(0, curve.fillVertexBuffer);
      pass.draw(curve.fillVertexCount!);
    }

    for (const styled of [false, true]) {
      pass.setPipeline(styled ? this.styledPipeline : this.pipeline);
      for (const curve of this.curves) {
        if (curve.hidden || !!curve.styled !== styled) continue;
        pass.setBindGroup(0, curve.bindGroup);
        pass.setVertexBuffer(0, curve.vertexBuffer);
        pass.draw(curve.vertexCount);
      }
    }

    pass.end();
    this.device.queue.submit([encoder.finish()]);
  }
}

function nearestValue(series: TrackCurveSeries, depth: number): number {
  const depths = series.depth;
  const n = depths.length;
  if (n === 0) return NaN;
  // depths are sorted ascending (LAS index) — binary-search the insertion point instead of
  // the old O(n) per-pointermove scan, then pick the closer of the two neighbours. Ties go to
  // the earlier index, matching the old strict `dist < closestDist`, so the value is identical.
  let lo = 0;
  let hi = n - 1;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (depths[mid] < depth) lo = mid + 1;
    else hi = mid;
  }
  if (lo > 0 && Math.abs(depths[lo - 1] - depth) <= Math.abs(depths[lo] - depth)) {
    return series.value[lo - 1];
  }
  return series.value[lo];
}

function hexToRgba(hex: string): [number, number, number, number] {
  const clean = hex.trim().replace("#", "");
  if (clean.length < 6) return [0.05, 0.05, 0.07, 1];
  const r = parseInt(clean.substring(0, 2), 16) / 255;
  const g = parseInt(clean.substring(2, 4), 16) / 255;
  const b = parseInt(clean.substring(4, 6), 16) / 255;
  return [r, g, b, 1];
}
