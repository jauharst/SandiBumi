import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { after, before, test } from "node:test";
import { createServer } from "vite";

let server;
let originalDocument;
let originalWindow;

class FakeClassList {
  constructor(owner) {
    this.owner = owner;
  }

  add(...names) {
    const classes = new Set(this.owner.className.split(/\s+/).filter(Boolean));
    for (const name of names) classes.add(name);
    this.owner.className = [...classes].join(" ");
  }

  contains(name) {
    return this.owner.className.split(/\s+/).filter(Boolean).includes(name);
  }
}

class FakeElement {
  constructor(tagName) {
    this.tagName = String(tagName).toUpperCase();
    this.children = [];
    this.className = "";
    this.classList = new FakeClassList(this);
    this.style = {};
    this.dataset = {};
    this.attributes = new Map();
    this.title = "";
    this.hidden = false;
    this.disabled = false;
    this.listeners = new Map();
    this._textContent = "";
    this._innerHTML = "";
  }

  set textContent(value) {
    this._textContent = value == null ? "" : String(value);
    this._innerHTML = "";
    this.children = [];
  }

  get textContent() {
    if (this._textContent) return this._textContent;
    return this.children.map((child) => child.textContent ?? "").join("");
  }

  set innerHTML(value) {
    this._innerHTML = value == null ? "" : String(value);
    this._textContent = "";
    this.children = [];
  }

  get innerHTML() {
    return this._innerHTML;
  }

  appendChild(child) {
    this.children.push(child);
    return child;
  }

  append(...children) {
    for (const child of children) this.appendChild(child);
  }

  // Only the attribute form `[name]`, which is all the code under test asks for: every element
  // below this one that carries the attribute.
  querySelectorAll(selector) {
    const name = /^\[([^\]=]+)\]$/.exec(selector)?.[1];
    if (!name) throw new Error(`the fake element cannot answer ${selector}`);
    const found = [];
    const walk = (el) => {
      for (const child of el.children ?? []) {
        if (child.attributes?.has(name)) found.push(child);
        walk(child);
      }
    };
    walk(this);
    return found;
  }

  setAttribute(name, value) {
    this.attributes.set(name, String(value));
  }

  getAttribute(name) {
    return this.attributes.get(name) ?? null;
  }

  addEventListener(name, listener) {
    const listeners = this.listeners.get(name) ?? new Set();
    listeners.add(listener);
    this.listeners.set(name, listeners);
  }

  removeEventListener(name, listener) {
    this.listeners.get(name)?.delete(listener);
  }

  dispatchEvent(event) {
    for (const listener of this.listeners.get(event.type) ?? []) listener(event);
    return true;
  }

  click() {
    this.dispatchEvent({ type: "click" });
  }

  getContext(kind) {
    if (this.tagName !== "CANVAS" || kind !== "2d") return null;
    return {
      font: "10px sans-serif",
      textAlign: "start",
      textBaseline: "alphabetic",
      measureText(text) {
        // T37/T38 discriminator metric: deliberately wider than the old
        // 0.6-em character-count estimate, so a self-certified crop proof
        // cannot pass without consuming real TextMetrics-style bounds.
        const width = String(text).length * 9;
        const left = this.textAlign === "center" ? width / 2 : this.textAlign === "right" || this.textAlign === "end" ? width : 0;
        return {
          width,
          actualBoundingBoxLeft: left,
          actualBoundingBoxRight: width - left,
          actualBoundingBoxAscent: 8,
          actualBoundingBoxDescent: 2,
        };
      },
    };
  }
}

before(async () => {
  originalDocument = globalThis.document;
  originalWindow = globalThis.window;
  globalThis.document = { createElement: (tagName) => new FakeElement(tagName) };
  const windowListeners = new Map();
  globalThis.window = {
    setTimeout: () => 1,
    clearTimeout: () => {},
    addEventListener(name, listener) {
      const listeners = windowListeners.get(name) ?? new Set();
      listeners.add(listener);
      windowListeners.set(name, listeners);
    },
    removeEventListener(name, listener) {
      windowListeners.get(name)?.delete(listener);
    },
    dispatchEvent(event) {
      for (const listener of windowListeners.get(event.type) ?? []) listener(event);
      return true;
    },
  };
  server = await createServer({
    server: { middlewareMode: true },
    appType: "custom",
    logLevel: "silent",
  });
});

after(async () => {
  await server?.close();
  globalThis.document = originalDocument;
  globalThis.window = originalWindow;
});

async function load(path) {
  return server.ssrLoadModule(path);
}

test("a_user_axis_range_wins_and_without_it_the_header_range_wins_in_the_rendered_label_and_export_while_validity_never_becomes_display", async () => {
  // CORRECTNESS — SB-PLT-002 / SB-PLT-T01/T02. The precedence and provenance tiers
  // come from docs/PRD_v2/23_plotting-interactivity.md §4.1 and §6, citing the
  // plotting dossier §§2.2 and 5.3. These four unequal ranges are discriminator
  // fixtures only; they are not petrophysical limits or product defaults.
  const {
    axisRangeExportRecord,
    formatAxisRangeLabel,
    resolveAxisRange,
  } = await load("/src/ui/axisRange.ts");
  const candidates = {
    user: { min: 10, max: 20 },
    headerDisplay: { min: 1, max: 2 },
    auditedFamilyDisplay: { min: 3, max: 4 },
    finiteData: { min: 5, max: 6 },
    validity: { min: 100, max: 200 },
  };

  const user = resolveAxisRange(candidates);
  assert.deepEqual(user, { min: 10, max: 20, tier: "user" });
  assert.equal(formatAxisRangeLabel("X", user), "X range: user · 10 → 20");
  assert.deepEqual(axisRangeExportRecord("x", user), {
    axis: "x",
    min: 10,
    max: 20,
    tier: "user",
  });

  const header = resolveAxisRange({ ...candidates, user: null });
  assert.deepEqual(header, { min: 1, max: 2, tier: "header_display" });
  assert.equal(formatAxisRangeLabel("X", header), "X range: header display · 1 → 2");
  assert.deepEqual(axisRangeExportRecord("x", header), {
    axis: "x",
    min: 1,
    max: 2,
    tier: "header_display",
  });

  assert.equal(
    resolveAxisRange({
      user: null,
      headerDisplay: null,
      auditedFamilyDisplay: null,
      finiteData: null,
      validity: { min: 100, max: 200 },
    }),
    null,
    "a scientific validity range is never promoted to a display range",
  );

  // The functional resolver alone would let a lazy implementation pass while every live
  // quantitative surface kept its private defaults. Pin the five governed adapters as the
  // other side of the contract: each resolves through the shared chain, renders its winning
  // tier, and sends the same range record to export.
  for (const panel of [
    "crossplotPanel.ts",
    "histogramPanel.ts",
    "pickettPanel.ts",
    "correlationPanel.ts",
    "vegaPanel.ts",
  ]) {
    const source = await readFile(new URL(`../src/ui/${panel}`, import.meta.url), "utf8");
    assert.match(source, /resolveBoundAxisRange/, `${panel} must use the governed precedence chain`);
    assert.match(source, /formatAxisRangeSummary/, `${panel} must show the winning range tier`);
    assert.match(source, /axisRanges: state\.axis_ranges/, `${panel} must export the rendered range custody`);
  }
});

test("display_clipping_counts_hidden_points_without_changing_analysis_while_explicit_validity_changes_and_discloses_n_statistics_and_fit_inputs_on_every_pilot_plot", async () => {
  // CORRECTNESS — SB-PLT-004. docs/PRD_v2/23_plotting-interactivity.md
  // §§2.2 and 4.1 require display clipping to leave the analysis population alone,
  // while explicit validity exclusion changes and reports n, statistics and fits.
  // The unequal 0..4, 1..3 and 2..4 bounds are discriminator fixtures only; they
  // are not petrophysical limits or product defaults.
  const { applyPlotRangePolicy, formatPlotRangePolicySummary } = await load("/src/ui/plotRangePolicy.ts");
  const { basicStats } = await load("/src/ui/plotCanvas.ts");
  const x = Float32Array.of(0, 1, 2, 3, 4);
  const y = Float32Array.of(10, 11, 12, 13, 14);

  const clipped = applyPlotRangePolicy([
    { values: x, display: { min: 1, max: 3 }, validity: { min: 2, max: 4 } },
    { values: y, display: null, validity: null },
  ], false);
  assert.deepEqual(clipped.indices, [0, 1, 2, 3, 4]);
  assert.equal(clipped.analysisCount, 5);
  assert.equal(clipped.displayHidden, 2);
  assert.equal(clipped.validityExcluded, 0);
  assert.equal(basicStats(Float32Array.from(clipped.indices.map((index) => x[index]))).mean, 2);
  assert.equal(
    formatPlotRangePolicySummary(clipped, { statistics: true, fitInputs: clipped.analysisCount }),
    "n=5 · non-finite excluded=0 · log-domain excluded=0 · display hidden=2 · validity excluded=0 · statistics n=5 · fit inputs=5",
  );

  const filtered = applyPlotRangePolicy([
    { values: x, display: { min: 0, max: 4 }, validity: { min: 2, max: 4 } },
    { values: y, display: null, validity: null },
  ], true);
  assert.deepEqual(filtered.indices, [2, 3, 4]);
  assert.equal(filtered.analysisCount, 3);
  assert.equal(filtered.displayHidden, 0);
  assert.equal(filtered.validityExcluded, 2);
  assert.equal(basicStats(Float32Array.from(filtered.indices.map((index) => x[index]))).mean, 3);
  assert.equal(
    formatPlotRangePolicySummary(filtered, { statistics: true, fitInputs: filtered.analysisCount }),
    "n=3 · non-finite excluded=0 · log-domain excluded=0 · display hidden=0 · validity excluded=2 · statistics n=3 · fit inputs=3",
  );

  // Exercise each panel's real population adapter from both sides. A dead import or an
  // unused shared helper cannot satisfy this inventory.
  const { screenCrossplotPopulation } = await load("/src/ui/crossplotPanel.ts");
  const { DEFAULT_HISTOGRAM_OPTIONS, screenHistogramPopulation } = await load("/src/ui/histogramPanel.ts");
  const { screenPickettPopulation } = await load("/src/ui/pickettPanel.ts");
  const { DEFAULT_CORRELATION_OPTIONS, screenCorrelationPopulation } = await load("/src/ui/correlationPanel.ts");
  const { screenVegaPopulation } = await load("/src/ui/vegaPanel.ts");
  assert.equal(typeof screenCrossplotPopulation, "function", "Crossplot must expose its live population adapter");

  const makePanelReports = (validity) => [
    ["Crossplot", screenCrossplotPopulation(
      x, y, validity, { min: 2, max: 4 }, null, { min: validity ? 0 : 1, max: validity ? 4 : 3 }, null,
    )],
    ["Histogram", screenHistogramPopulation(
      x,
      { ...DEFAULT_HISTOGRAM_OPTIONS, validityFilter: validity, validMin: 2, validMax: 4 },
      { min: validity ? 0 : 1, max: validity ? 4 : 3 },
    )],
    ["Pickett", screenPickettPopulation(
      Float32Array.of(1, 2, 3, 4, 5),
      y,
      { validityFilter: validity, rtValidMin: 3, rtValidMax: 5 },
      { min: validity ? 1 : 2, max: validity ? 5 : 4 },
      null,
    )],
    ["Correlation", screenCorrelationPopulation(
      x,
      { ...DEFAULT_CORRELATION_OPTIONS, validityFilter: validity, validMin: 2, validMax: 4 },
      { min: validity ? 0 : 1, max: validity ? 4 : 3 },
    )],
    ["Vega", screenVegaPopulation(
      Array.from(x, (value, index) => ({ depth: index, x: value, y: y[index] })),
      "scatter",
      { apply: validity, x: { min: 2, max: 4 }, y: null },
      { min: validity ? 0 : 1, max: validity ? 4 : 3 },
      null,
    )],
  ];
  for (const [panel, report] of makePanelReports(false)) {
    assert.equal(report.analysisCount, 5, `${panel}: display clipping must preserve n`);
    assert.equal(report.displayHidden, 2, `${panel}: display clipping must count hidden samples`);
    assert.equal(report.validityExcluded, 0, `${panel}: disabled validity must exclude nothing`);
  }
  for (const [panel, report] of makePanelReports(true)) {
    assert.equal(report.analysisCount, 3, `${panel}: explicit validity must change n`);
    assert.equal(report.displayHidden, 0, `${panel}: full display must hide nothing`);
    assert.equal(report.validityExcluded, 2, `${panel}: explicit validity must count exclusions`);
  }

  // Build-time adapter registry only: correctness comes from the executed reports above.
  // This inventory ensures a live pilot panel cannot quietly drop the shared disclosure path.
  for (const [panel, adapter] of [
    ["crossplotPanel.ts", "screenCrossplotPopulation"],
    ["histogramPanel.ts", "screenHistogramPopulation"],
    ["pickettPanel.ts", "screenPickettPopulation"],
    ["correlationPanel.ts", "screenCorrelationPopulation"],
    ["vegaPanel.ts", "screenVegaPopulation"],
  ]) {
    const source = await readFile(new URL(`../src/ui/${panel}`, import.meta.url), "utf8");
    assert.match(source, new RegExp(`${adapter}\\(`), `${panel} must call its executed policy adapter`);
    assert.match(source, /formatPlotRangePolicySummary\(/, `${panel} must disclose the shared policy summary`);
  }
});

test("non_finite_log_xy_z_and_waveform_values_follow_one_non_mutating_reported_channel_policy", async () => {
  // CORRECTNESS — SB-PLT-013. docs/PRD_v2/23_plotting-interactivity.md §4.3
  // cites dossier §§2.7 and 5.3: non-finite values are excluded; non-positive values
  // are excluded on log channels; X/Y overflow is clipped and counted; Z overflow is
  // clamped, edge-marked and counted; array-waveform overflow is clamped and counted;
  // source samples never change. The 0..10 range is arithmetic test input, not a
  // petrophysical limit or product default.
  const { applyPlotChannelPolicy } = await load("/src/ui/plotTypes.ts");
  const { applyPlotRangePolicy } = await load("/src/ui/plotRangePolicy.ts");
  const { buildPickettColourPolicy } = await load("/src/ui/pickettPanel.ts");
  const { applyVegaColourPolicy } = await load("/src/ui/vegaPanel.ts");
  const { applyArrayWaveformPolicy } = await load("/src/ui/logViewPanel.ts");
  const source = Float32Array.of(-1, 5, 20, Number.NaN);
  const sourceBits = Array.from(source, (value) => new Uint32Array(new Float32Array([value]).buffer)[0]);
  const display = { min: 0, max: 10 };

  const xy = applyPlotChannelPolicy(source, "cartesian", display, true);
  assert.equal(xy.nonFiniteExcluded, 1);
  assert.equal(xy.logDomainExcluded, 1);
  assert.equal(xy.displayClipped, 1);
  assert.equal(xy.clamped, 0);
  assert.equal(xy.values[2], 20, "Cartesian clipping must not rewrite the source value");

  const aligned = applyPlotRangePolicy([
    { values: source, display, validity: null, log: true },
  ], false);
  assert.deepEqual(aligned.indices, [1, 2]);
  assert.equal(aligned.nonFiniteExcluded, 1);
  assert.equal(aligned.logDomainExcluded, 1);
  assert.equal(aligned.displayHidden, 1);

  const colour = applyPlotChannelPolicy(source, "colour", display, false);
  assert.equal(colour.nonFiniteExcluded, 1);
  assert.equal(colour.logDomainExcluded, 0);
  assert.equal(colour.displayClipped, 0);
  assert.equal(colour.clamped, 2);
  assert.deepEqual(colour.edgeMarks, ["low", "none", "high", "none"]);
  assert.deepEqual(Array.from(colour.values.slice(0, 3)), [0, 5, 10]);

  const pickett = buildPickettColourPolicy(source, display, false, "viridis");
  assert.equal(pickett.excluded, 1);
  assert.equal(pickett.clamped, 2);
  assert.deepEqual(pickett.edgeMarks, ["low", "none", "high", "none"]);
  assert.equal(pickett.colors[3], "rgba(0,0,0,0)");
  const pickettLog = buildPickettColourPolicy(source, { min: 1, max: 10 }, true, "viridis");
  assert.equal(pickettLog.nonFiniteExcluded, 1);
  assert.equal(pickettLog.logDomainExcluded, 1);
  assert.equal(pickettLog.clamped, 1);
  assert.deepEqual(pickettLog.edgeMarks, ["none", "none", "high", "none"]);

  const vega = applyVegaColourPolicy(
    Array.from(source, (z, depth) => ({ x: depth + 1, y: depth + 2, z, depth })),
    display,
  );
  assert.equal(vega.excluded, 1);
  assert.equal(vega.clamped, 2);
  assert.deepEqual(vega.rows.map((row) => row.zDisplay), [0, 5, 10, undefined]);
  assert.deepEqual(vega.rows.map((row) => row.zEdge), ["low", "none", "high", "none"]);

  const waveform = applyArrayWaveformPolicy(source, display, false);
  assert.equal(waveform.nonFiniteExcluded, 1);
  assert.equal(waveform.clamped, 2);
  assert.deepEqual(Array.from(waveform.values.slice(0, 3)), [0, 5, 10]);
  const waveformLog = applyArrayWaveformPolicy(source, { min: 1, max: 10 }, true);
  assert.equal(waveformLog.nonFiniteExcluded, 1);
  assert.equal(waveformLog.logDomainExcluded, 1);
  assert.equal(waveformLog.clamped, 1);
  assert.deepEqual(waveformLog.edgeMarks, ["none", "none", "high", "none"]);
  assert.deepEqual(
    Array.from(source, (value) => new Uint32Array(new Float32Array([value]).buffer)[0]),
    sourceBits,
    "no display policy may mutate the source curve",
  );

  // The pure arithmetic alone would let dead helpers pass. Pin both sides of the live inventory:
  // every ordinary population adapter delegates to the same channel policy; every Z consumer
  // uses the colour policy and edge marks; the screen and composite waveform paths use the same
  // clamp/count policy and disclose it.
  const sources = Object.fromEntries(await Promise.all([
    "plotRangePolicy.ts",
    "crossplotPanel.ts",
    "pickettPanel.ts",
    "vegaPanel.ts",
    "logViewPanel.ts",
  ].map(async (file) => [file, await readFile(new URL(`../src/ui/${file}`, import.meta.url), "utf8")])));
  assert.match(sources["plotRangePolicy.ts"], /applyPlotChannelPolicy\(/);
  assert.match(sources["crossplotPanel.ts"], /applyPlotChannelPolicy\([\s\S]*?"colour"/);
  assert.match(sources["crossplotPanel.ts"], /drawDiamonds\(/);
  assert.match(sources["pickettPanel.ts"], /buildPickettColourPolicy\(/);
  assert.match(sources["pickettPanel.ts"], /drawDiamonds\(/);
  assert.match(sources["vegaPanel.ts"], /applyVegaColourPolicy\(/);
  assert.match(sources["vegaPanel.ts"], /zDisplay/);
  assert.match(sources["vegaPanel.ts"], /zEdge/);
  assert.match(sources["logViewPanel.ts"], /applyArrayWaveformPolicy\(/);
  assert.match(sources["logViewPanel.ts"], /waveform clamped=/);
  const composite = await readFile(new URL("../src-tauri/src/composite.rs", import.meta.url), "utf8");
  assert.match(composite, /apply_plot_channel_policy\(/);
  assert.match(composite, /waveform clamped=/);
});

test("context_plot_decimation_uses_one_shared_index_retains_both_endpoints_and_exports_counts_algorithm_stride_and_forced_endpoint_without_calling_the_view_complete", async () => {
  // CORRECTNESS — SB-PLT-015 / SB-PLT-T21/T22. docs/PRD_v2/23_plotting-interactivity.md
  // §§4.3 and 6 cite dossier §§2.9, 4.2 and 5.3–5.5: eligible indices 0..10 at
  // stride 4 must yield 0,4,8,10 with the final endpoint forced, and depth/X/Y/Z
  // must use that same source index. These sequences are independent arithmetic
  // fixtures, not petrophysical values or product defaults.
  const { decimateSharedChannels } = await load("/src/ui/plotTypes.ts");
  const { contextReductionExport, describeContextOutcome } = await load("/src/ui/plotCommon.ts");
  const sourceIndices = Array.from({ length: 11 }, (_value, index) => index);
  const depth = Float32Array.from(sourceIndices);
  const x = Float32Array.from(sourceIndices, (index) => 100 + index);
  const y = Float32Array.from(sourceIndices, (index) => 200 + index);
  const z = Float32Array.from(sourceIndices, (index) => 300 + index);
  const reduced = decimateSharedChannels([depth, x, y, z], sourceIndices, 4);

  assert.deepEqual(reduced.manifest.sourceIndices, [0, 4, 8, 10]);
  assert.equal(reduced.manifest.originalCount, 11);
  assert.equal(reduced.manifest.displayedCount, 4);
  assert.equal(reduced.manifest.algorithm, "stride_from_first_with_forced_final_endpoint");
  assert.equal(reduced.manifest.stride, 4);
  assert.equal(reduced.manifest.endpointsForced, true);
  assert.deepEqual(reduced.channels.map((channel) => Array.from(channel)), [
    [0, 4, 8, 10],
    [100, 104, 108, 110],
    [200, 204, 208, 210],
    [300, 304, 308, 310],
  ]);
  for (let mark = 0; mark < reduced.manifest.displayedCount; mark++) {
    const index = reduced.manifest.sourceIndices[mark];
    assert.equal(reduced.channels[0][mark], depth[index]);
    assert.equal(reduced.channels[1][mark], x[index]);
    assert.equal(reduced.channels[2][mark], y[index]);
    assert.equal(reduced.channels[3][mark], z[index]);
  }

  const outcome = {
    layers: [{
      wellId: "represented-well",
      name: "represented well",
      color: "#000000",
      depth: reduced.channels[0],
      series: new Map([
        ["X", reduced.channels[1]],
        ["Y", reduced.channels[2]],
        ["Z", reduced.channels[3]],
      ]),
      reduction: reduced.manifest,
      depthStep: {
        coarsestStep: 1,
        decimationFactors: [1, 1, 1],
        mode: "unchanged",
        intervalClosure: "[lo,hi)",
      },
    }],
    shown: 4,
    decimated: true,
    skipped: 0,
    absent: [],
    refusal: null,
  };
  const disclosure = describeContextOutcome(outcome);
  assert.match(disclosure, /reduced 11→4; stride 4; final endpoint forced in 1 well/u);
  assert.doesNotMatch(disclosure, /complete/iu);

  const exported = contextReductionExport("crossplot", outcome, 1);
  assert.ok(exported);
  assert.deepEqual(exported.items[0], {
    subject_kind: "points",
    subject_id: "represented-well",
    original_count: 11,
    displayed_count: 4,
    algorithm: "stride_from_first_with_forced_final_endpoint",
    stride: 4,
    endpoints_forced: true,
  });
  const serialized = JSON.stringify(exported);
  assert.match(serialized, /"stride":4/u);
  assert.match(serialized, /"endpoints_forced":true/u);

  // The pure helper would let a dead implementation pass. Pin one live panel plus the
  // whitelisted export route, then inventory the other two shared context consumers.
  const sources = Object.fromEntries(await Promise.all([
    "crossplotPanel.ts",
    "histogramPanel.ts",
    "pickettPanel.ts",
  ].map(async (file) => [file, await readFile(new URL(`../src/ui/${file}`, import.meta.url), "utf8")])));
  // AUDIT-2026-08-20 finding 57: the manifest is BUILT in one place (the shared context
  // reload) and EXPOSED by each panel, so all three export the same record by construction.
  const sharedReload = await readFile(new URL("../src/ui/plotCommon.ts", import.meta.url), "utf8");
  assert.match(sharedReload, /contextReductionExport\(/u);
  for (const source of Object.values(sources)) {
    assert.match(source, /createContextReload</u);
    assert.match(source, /\(\) => ctxReductionManifest/u);
  }
  const exportSource = await readFile(new URL("../src/ui/plotExport.ts", import.meta.url), "utf8");
  assert.match(exportSource, /savePlotReductionManifest\(dest, JSON\.stringify\(manifest\)\)/u);
});

test("every_registered_plot_record_limit_reports_original_and_displayed_counts_or_refuses_instead_of_returning_a_prefix", async () => {
  // CORRECTNESS — SB-PLT-031 / SB-PLT-T40. docs/PRD_v2/23_plotting-interactivity.md
  // §4.6 requires every load/point/well/facet/legend/visual record limit to report before/after
  // counts and export its manifest, or refuse a hard maximum. §5 cites the current 60,000-point
  // budget and 8-load concurrency. Other maxima are retained as-built inputs from 3a4723b6; this
  // test proves behavior immediately below/above the configured value without claiming that the
  // retained number is an independently validated product default.
  const {
    PLOT_RECORD_LIMITS,
    applyPlotRecordLimit,
    plotRecordLimit,
    reducePlotLabel,
  } = await load("/src/ui/plotLimits.ts");
  const { contextReductionExport } = await load("/src/ui/plotCommon.ts");

  assert.deepEqual(PLOT_RECORD_LIMITS.map((limit) => limit.id), [
    "context_fetch_concurrency",
    "context_point_budget",
    "well_scope_name_preview_rows",
    "context_well_legend_rows",
    "context_well_name_characters",
    "fit_scatter_legend_rows",
    "vega_categorical_groups",
  ]);
  assert.deepEqual(
    [...new Set(PLOT_RECORD_LIMITS.map((limit) => limit.subject_kind))].sort(),
    ["facets", "legend", "load", "points", "visual", "wells"],
  );
  assert.equal(plotRecordLimit("context_point_budget").maximum, 60_000);
  assert.equal(plotRecordLimit("context_fetch_concurrency").maximum, 8);

  const legendLimit = plotRecordLimit("context_well_legend_rows");
  const exactLegend = applyPlotRecordLimit(
    "context_well_legend_rows",
    Array.from({ length: legendLimit.maximum }, (_value, index) => index),
    "well_legend",
  );
  assert.equal(exactLegend.item, null, "an exact-boundary legend is not falsely reported as reduced");
  assert.equal(exactLegend.refusal, null);
  assert.equal(exactLegend.displayed.length, legendLimit.maximum);
  const reducedLegend = applyPlotRecordLimit(
    "context_well_legend_rows",
    Array.from({ length: legendLimit.maximum + 2 }, (_value, index) => index),
    "well_legend",
  );
  assert.equal(reducedLegend.displayed.length, legendLimit.maximum);
  assert.deepEqual(reducedLegend.item, {
    subject_kind: "legend",
    subject_id: "well_legend",
    original_count: legendLimit.maximum + 2,
    displayed_count: legendLimit.maximum,
    algorithm: "first_context_well_rows_with_reported_remainder",
    stride: null,
    endpoints_forced: null,
  });
  assert.equal(reducedLegend.refusal, null);

  const labelLimit = plotRecordLimit("context_well_name_characters");
  const exactLabel = "x".repeat(labelLimit.maximum);
  assert.deepEqual(reducePlotLabel("context_well_name_characters", exactLabel, "well-a"), {
    displayed: exactLabel,
    item: null,
  });
  const longLabel = "x".repeat(labelLimit.maximum + 3);
  const reducedLabel = reducePlotLabel("context_well_name_characters", longLabel, "well-a");
  assert.equal(Array.from(reducedLabel.displayed).length, labelLimit.maximum);
  assert.ok(reducedLabel.displayed.endsWith("…"));
  assert.deepEqual(reducedLabel.item, {
    subject_kind: "visual",
    subject_id: "context_well_name:well-a",
    original_count: labelLimit.maximum + 3,
    displayed_count: labelLimit.maximum,
    algorithm: "leading_characters_with_ellipsis_and_reported_remainder",
    stride: null,
    endpoints_forced: null,
  });

  const hardMaximum = plotRecordLimit("vega_categorical_groups");
  const refused = applyPlotRecordLimit(
    "vega_categorical_groups",
    Array.from({ length: hardMaximum.maximum + 1 }, (_value, index) => index),
    "categorical_groups",
  );
  assert.deepEqual(refused.displayed, [], "a hard maximum never returns a plausible prefix");
  assert.equal(refused.item.original_count, hardMaximum.maximum + 1);
  assert.equal(refused.item.displayed_count, 0);
  assert.match(refused.refusal, new RegExp(`exceeds hard maximum ${hardMaximum.maximum}`));
  const accepted = applyPlotRecordLimit(
    "vega_categorical_groups",
    Array.from({ length: hardMaximum.maximum }, (_value, index) => index),
    "categorical_groups",
  );
  assert.equal(accepted.refusal, null);
  assert.equal(accepted.item, null);
  assert.equal(accepted.displayed.length, hardMaximum.maximum);

  const pointLimit = plotRecordLimit("context_point_budget");
  const previewLimit = plotRecordLimit("well_scope_name_preview_rows");
  const layers = Array.from(
    { length: legendLimit.maximum + 1 },
    (_value, index) => ({
      wellId: `well-${index}`,
      name: index === 0 ? longLabel : `well-${index}`,
      color: "#000000",
      depth: Float32Array.from([0]),
      series: new Map(),
      reduction: {
        originalCount: index === 0 ? pointLimit.maximum + 1 : 1,
        displayedCount: index === 0 ? pointLimit.maximum : 1,
        algorithm: "stride_from_first_with_forced_final_endpoint",
        stride: index === 0 ? 2 : 1,
        endpointsForced: index === 0,
        sourceIndices: [0],
      },
      depthStep: { coarsestStep: 1, decimationFactors: [1], mode: "unchanged", intervalClosure: "[lo,hi)" },
    }),
  );
  const manifest = contextReductionExport(
    "crossplot",
    { layers, shown: pointLimit.maximum + legendLimit.maximum, decimated: true, skipped: 0, absent: [], depthReframeHandoffs: [], refusal: null },
    previewLimit.maximum + 1,
    { wellId: "active-well", name: longLabel },
  );
  assert.ok(manifest);
  assert.deepEqual(
    [...new Set(manifest.items.map((item) => item.subject_kind))].sort(),
    ["legend", "points", "visual", "wells"],
  );
  assert.ok(manifest.items.every((item) => item.original_count >= item.displayed_count));
  assert.ok(manifest.items.some((item) => item.subject_id === "context_well_name:well-0"));
  assert.ok(manifest.items.some((item) => item.subject_id === "context_well_name:active-well"));

  const consumers = Object.fromEntries(await Promise.all([
    "plotCommon.ts",
    "wellScope.ts",
    "fitScatter.ts",
    "vegaPanel.ts",
    "crossplotPanel.ts",
    "histogramPanel.ts",
    "pickettPanel.ts",
  ].map(async (file) => [file, await readFile(new URL(`../src/ui/${file}`, import.meta.url), "utf8")])));
  for (const limit of PLOT_RECORD_LIMITS) {
    for (const file of limit.consumers) {
      assert.match(consumers[file], new RegExp(`\\"${limit.id}\\"`), `${file} must resolve ${limit.id} through the registry`);
    }
  }
  for (const [file, source] of Object.entries(consumers)) {
    assert.doesNotMatch(source, /\.slice\(0,/u, `${file} may not hide a prefix outside the plot-limit registry`);
  }
  assert.doesNotMatch(consumers["crossplotPanel.ts"], /MAX_CONTEXT_POINTS/u);
  assert.doesNotMatch(consumers["histogramPanel.ts"], /MAX_CONTEXT_POINTS/u);
  assert.doesNotMatch(consumers["pickettPanel.ts"], /MAX_CONTEXT_POINTS/u);
  assert.doesNotMatch(consumers["vegaPanel.ts"], /MAX_GROUPS/u);
  assert.match(consumers["vegaPanel.ts"], /\(\) => reductionManifest/u);
  const exportSource = await readFile(new URL("../src/ui/plotExport.ts", import.meta.url), "utf8");
  assert.match(exportSource, /savePlotReductionManifest\(dest, JSON\.stringify\(manifest\)\)/u);
});

test("one_context_legend_rule_serves_the_three_quantitative_plots_and_none_of_them_keeps_a_copy", async () => {
  // AUDIT-2026-08-20 finding 85. `plotLimits.ts` names crossplot, histogram and Pickett as this
  // budget's consumers, and each carried its own copy of the limit call, the per-row label
  // reduction and the "N of M wells" disclosure. Three copies is three answers to "how many wells
  // does a legend show" - and the disclosure is the half that must not vary, because a legend that
  // silently stops at ten reads as all of them.
  const { contextLegend } = await load("/src/ui/plotCommon.ts");
  const { plotRecordLimit } = await load("/src/ui/plotLimits.ts");
  const rowLimit = plotRecordLimit("context_well_legend_rows").maximum;
  const nameLimit = plotRecordLimit("context_well_name_characters").maximum;

  const layers = Array.from({ length: rowLimit + 4 }, (_, index) => ({
    color: `#0000${(index % 10).toString().repeat(2)}`,
    name: `SANDI-CONTEXT-WELL-NUMBER-${index}`,
  }));
  const cut = contextLegend("SANDI-ACTIVE-WELL-WITH-A-LONG-NAME", layers);
  assert.equal(cut.rows.length, rowLimit, "the legend lists no more wells than the budget allows");
  assert.equal(
    cut.remainder,
    `context legend: ${rowLimit} of ${layers.length} wells`,
    "and a legend that stopped short says so - silence would read as all of them",
  );
  for (const row of [...cut.rows, { name: cut.activeName }]) {
    assert.ok(
      Array.from(row.name).length <= nameLimit,
      `every label stays inside the character budget: ${row.name}`,
    );
  }

  // The other side: under the budget nothing is cut and nothing is claimed about a remainder.
  const whole = contextLegend("SANDI-1", layers.slice(0, 3));
  assert.equal(whole.rows.length, 3);
  assert.equal(whole.activeName, "SANDI-1", "a short name is not truncated");
  assert.equal(whole.remainder, null, "a legend showing every well makes no remainder claim");

  // And no panel keeps a fourth copy of the rule.
  for (const file of ["crossplotPanel.ts", "histogramPanel.ts", "pickettPanel.ts"]) {
    const source = await readFile(new URL(`../src/ui/${file}`, import.meta.url), "utf8");
    assert.doesNotMatch(
      source,
      /applyPlotRecordLimit/u,
      `${file} draws the legend contextLegend built, it does not resolve the budget again`,
    );
  }
});

test("equal_and_exact_multiple_regular_depth_grids_proceed_with_reported_factors_while_non_integer_or_irregular_grids_refuse_with_an_explicit_reframe_action_and_intervals_stay_half_open", async () => {
  // CORRECTNESS — SB-PLT-016 / SB-PLT-T23–T26. docs/PRD_v2/23_plotting-interactivity.md
  // §§4.3, 6 and 7.3 R-8 cite the plotting dossier §§2.12, 5.1 and 5.3: equal steps keep factor 1,
  // 0.5 and 1.0 decimate to the coarsest grid with factor 2, 0.5 and 0.8 refuse,
  // and [100,101) retains 100 and 100.5 but excludes 101. docs/record_data_tools.md
  // makes Reframe the only user-owned operation allowed to create a new depth frame.
  const { halfOpenDepthIndices, reconcileDepthChannels } = await load("/src/ui/plotTypes.ts");

  const equal = reconcileDepthChannels([
    { depth: Float32Array.from([0, 0.5, 1]), values: Float32Array.from([10, 11, 12]) },
    { depth: Float32Array.from([0, 0.5, 1]), values: Float32Array.from([20, 21, 22]) },
  ]);
  assert.deepEqual(Array.from(equal.depth), [0, 0.5, 1]);
  assert.deepEqual(equal.channels.map((channel) => Array.from(channel)), [
    [10, 11, 12],
    [20, 21, 22],
  ]);
  assert.deepEqual(equal.decimationFactors, [1, 1]);
  assert.equal(equal.mode, "unchanged");

  const exactMultiple = reconcileDepthChannels([
    {
      depth: Float32Array.from([0, 0.5, 1, 1.5, 2]),
      values: Float32Array.from([10, 11, 12, 13, 14]),
    },
    { depth: Float32Array.from([0, 1, 2]), values: Float32Array.from([20, 21, 22]) },
  ]);
  assert.deepEqual(Array.from(exactMultiple.depth), [0, 1, 2]);
  assert.deepEqual(exactMultiple.channels.map((channel) => Array.from(channel)), [
    [10, 12, 14],
    [20, 21, 22],
  ]);
  assert.deepEqual(exactMultiple.decimationFactors, [2, 1]);
  assert.equal(exactMultiple.mode, "decimated_to_coarsest");

  let irregularError;
  try {
    reconcileDepthChannels([
      { depth: Float32Array.from([0, 0.5, 1.25]), values: Float32Array.from([10, 11, 12]) },
      { depth: Float32Array.from([0, 0.5, 1.25]), values: Float32Array.from([20, 21, 22]) },
    ]);
  } catch (error) {
    irregularError = error;
  }
  assert.ok(irregularError, "an identical but irregular grid must not bypass regularity validation");
  assert.equal(irregularError.name, "DepthGridReconciliationError");
  assert.equal(irregularError.route, "reframe");
  assert.equal(irregularError.actionLabel, "Open Reframe");
  assert.equal(irregularError.automaticResampling, false);

  let nonIntegerError;
  try {
    reconcileDepthChannels([
      { depth: Float32Array.from([0, 0.5, 1]), values: Float32Array.from([10, 11, 12]) },
      { depth: Float32Array.from([0, 0.8, 1.6]), values: Float32Array.from([20, 21, 22]) },
    ]);
  } catch (error) {
    nonIntegerError = error;
  }
  assert.ok(nonIntegerError, "non-integer step ratios must refuse instead of being aligned or resampled");
  assert.equal(nonIntegerError.name, "DepthGridReconciliationError");
  assert.equal(nonIntegerError.route, "reframe");
  assert.equal(nonIntegerError.actionLabel, "Open Reframe");
  assert.equal(nonIntegerError.automaticResampling, false);

  assert.deepEqual(
    halfOpenDepthIndices(Float32Array.from([100, 100.5, 101]), 100, 101),
    [0, 1],
  );

  const plotCommon = await load("/src/ui/plotCommon.ts");
  const handoff = plotCommon.depthReframeHandoff?.(
    nonIntegerError,
    ["active-well"],
    ["NPHI", "RHOB"],
  );
  assert.deepEqual(handoff, {
    event: "sandibumi:open-reframe",
    actionLabel: "Open Reframe",
    reason: nonIntegerError.message,
    wellIds: ["active-well"],
    curves: ["NPHI", "RHOB"],
    automaticResampling: false,
  });
  assert.equal(
    plotCommon.depthReframeHandoff?.(new Error("ordinary fetch failure"), ["active-well"], ["NPHI"]),
    null,
    "an unrelated error must not masquerade as a depth-grid handoff",
  );

  const statuses = [];
  const control = plotCommon.buildDepthReframeHandoff?.((text) => statuses.push(text));
  assert.ok(control, "the plot route must expose a real Reframe handoff control");
  assert.equal(control.el.style.display, "none");
  control.show(handoff);
  assert.equal(control.el.style.display, "");
  assert.match(control.el.textContent, /Plot refused: .* No data were resampled\./u);
  const button = control.el.children.at(-1);
  assert.equal(button.textContent, "Open Reframe");

  let opened = 0;
  const unregister = plotCommon.registerDepthReframeRoute?.(() => {
    opened += 1;
  });
  assert.equal(typeof unregister, "function");
  button.click();
  assert.equal(opened, 1, "the refusal action must open the explicit Reframe workflow once");
  assert.match(statuses.at(-1), /no plot data were resampled/iu);
  control.clear();
  assert.equal(control.el.style.display, "none");
  unregister();
  button.click();
  assert.equal(opened, 1, "the registered route must be removable without leaving a hidden listener");

  // The helpers above are necessary but a disconnected refusal/action would still pass. Inventory
  // every pilot consumer and the one shell route; no plotting consumer may invoke Reframe itself.
  const sources = Object.fromEntries(await Promise.all([
    "crossplotPanel.ts",
    "histogramPanel.ts",
    "pickettPanel.ts",
    "plotCommon.ts",
  ].map(async (file) => [file, await readFile(new URL(`../src/ui/${file}`, import.meta.url), "utf8")])));
  assert.match(
    sources["plotCommon.ts"],
    /spec\.handoff\.show\(/u,
    "the shared context reload must disclose the handoff it was handed",
  );
  for (const panel of ["crossplotPanel.ts", "histogramPanel.ts", "pickettPanel.ts"]) {
    assert.match(sources[panel], /buildDepthReframeHandoff\(/u, `${panel} must render the refusal action`);
    // Histogram's only handoff is the context one, which it now hands to the shared reload;
    // the other two also show an ACTIVE-well handoff of their own. Either way the control a
    // panel builds must reach something that shows it.
    assert.match(
      sources[panel],
      /\.show\(|handoff: contextDepthHandoff/u,
      `${panel} must disclose the typed handoff, itself or through the shared context reload`,
    );
    assert.doesNotMatch(
      sources[panel],
      /runReframe|run_reframe/u,
      `${panel} must not resample merely because it encountered an incompatible plot grid`,
    );
  }
  assert.match(
    sources["plotCommon.ts"],
    /depthReframeByIndex\[i\] = depthReframeHandoff\(error, \[ids\[i\]\], curves\)/u,
    "the shared multi-well loader must retain an actionable handoff for the affected well",
  );
  const ribbonSource = await readFile(new URL("../src/ui/ribbon.ts", import.meta.url), "utf8");
  assert.match(
    ribbonSource,
    /registerDepthReframeRoute\(\(\) => workspace\.openReframe\(\)\)/u,
    "the shell must open the existing explicit Reframe workflow when the user chooses the action",
  );
});

test("a_module_named_porosity_still_carries_its_core_plugs_while_an_unrelated_curve_carries_none", async () => {
  // The core-overlay lookup froze as an exact-mnemonic map while modules kept naming
  // their outputs (PHIE_DEN, PHIT_DEN, PERM_RT), so the classic por-perm calibration
  // plot silently lost its plugs on any porosity the density module wrote. Family
  // fallback pinned from both sides: module names resolve, the exact NPHI special case
  // survives, and a curve outside the calibrated families still resolves to nothing.
  const { coreOverlayItem } = await load("/src/ui/plotCommon.ts");
  assert.equal(coreOverlayItem("PHIE_DEN"), "CPOR");
  assert.equal(coreOverlayItem("PHIT_DEN"), "CPOR");
  assert.equal(coreOverlayItem("PERM_RT"), "CPERM");
  assert.equal(coreOverlayItem("NPHI"), "CPOR");
  assert.equal(coreOverlayItem("SWE_RTC"), "CSW");
  assert.equal(coreOverlayItem("GR"), "");
  assert.equal(coreOverlayItem("PERMIT"), "", "a prefix must bind the family boundary, not any spelling that merely starts with it");
});

test("a_true_metric_grid_stored_as_f32_plots_while_a_genuine_step_change_still_refuses", async () => {
  // CORRECTNESS — SB-PLT-016 quantization companion. No metric step (0.1524 m, 0.1 m) is a
  // dyadic rational, and above 1024 m the f32 ulp is 2^-13 ~ 1.22e-4, so a REGULAR metric
  // grid stored as f32 alternates between two adjacent representable differences on
  // essentially every real well (SANDI-01: 0.15234375 and 0.15246582). Bit-exact step
  // comparison therefore refused every crossplot on real metric data — a refusal the PRD
  // never asked for. Both sides pinned: quantization noise proceeds, and a genuine step
  // change (the original 0.5-then-0.75 fixture, restated here at real depth magnitude, a
  // whole sample interval and five orders above the ulp guard) still refuses.
  const { reconcileDepthChannels } = await load("/src/ui/plotTypes.ts");

  const metric = Float32Array.from({ length: 40 }, (_, i) => 1500 + i * 0.1524);
  const stepA = metric[1] - metric[0];
  const stepB = metric[2] - metric[1];
  assert.notEqual(stepA, stepB, "the fixture must carry the real f32 wobble or it pins nothing");
  const sameWell = reconcileDepthChannels([
    { depth: metric, values: Float32Array.from(metric, (_, i) => i) },
    { depth: metric, values: Float32Array.from(metric, (_, i) => i * 2) },
  ]);
  assert.equal(sameWell.mode, "unchanged");
  assert.deepEqual(sameWell.decimationFactors, [1, 1]);
  assert.equal(sameWell.depth.length, 40);

  const coarse = Float32Array.from({ length: 20 }, (_, i) => 1500 + i * 0.3048);
  const mixed = reconcileDepthChannels([
    { depth: metric, values: Float32Array.from(metric, (_, i) => i) },
    { depth: coarse, values: Float32Array.from(coarse, (_, i) => i) },
  ]);
  assert.deepEqual(mixed.decimationFactors, [2, 1], "an exact 2x metric pair must snap to factor 2 despite f32 step noise");
  assert.equal(mixed.mode, "decimated_to_coarsest");

  const stepChange = Float32Array.from({ length: 20 }, (_, i) => 1500 + (i < 10 ? i * 0.1524 : 10 * 0.1524 + (i - 10) * 0.2286));
  assert.throws(
    () => reconcileDepthChannels([
      { depth: stepChange, values: Float32Array.from(stepChange, (_, i) => i) },
      { depth: stepChange, values: Float32Array.from(stepChange, (_, i) => i) },
    ]),
    (error) => error.name === "DepthGridReconciliationError",
    "a genuine mid-well step change must still refuse to Reframe",
  );
});

test("every_shipped_unit_limit_row_is_source_owned_and_dimensionally_screened_while_the_documented_6_56x_pair_and_unknown_units_stay_disabled_with_reasons", async () => {
  // CORRECTNESS — SB-PLT-005 / SB-PLT-T05. docs/PRD_v2/23_plotting-interactivity.md
  // §§2.2, 4.1, 6 and 7.1 O-2 cite dossier §3.3a: 1 international foot is 0.3048 m,
  // the accepted screen is 15%, RHOB 1.95..2.95 g/cc ↔ 1950..2950 kg/m3 is exact,
  // DTC 240..40 us/ft ↔ 780..120 us/m is deliberately rounded but inside that screen,
  // and attenuation 0..100 dB/ft ↔ 0..50 dB/m is 6.56× divergent. These are cited
  // incumbent display rows under audit, not physical-family bounds or new defaults.
  const {
    UNIT_LIMIT_ROWS,
    auditUnitLimitRow,
    auditedFamilyDisplayDecision,
    axisRangeExportRecord,
    formatAxisRangeLabel,
    resolveBoundAxisRange,
  } = await load("/src/ui/axisRange.ts");

  assert.deepEqual(
    UNIT_LIMIT_ROWS.map((row) => row.id),
    [
      "GR:gAPI",
      "RHOB:g/cc",
      "RHOB:kg/m3",
      "NPHI:v/v",
      "PEF:b/e",
      "PHIE:v/v",
      "SW:v/v",
      "DT:us/ft",
      "DT:us/m",
      "ACOUSTIC_ATTENUATION_RATE:dB/m",
    ],
    "the activation gate must enumerate the complete screened seed set plus the cited refusal",
  );
  for (const row of UNIT_LIMIT_ROWS) {
    assert.ok(row.source.length > 0, `${row.id} must carry its numeric source`);
    const audit = auditUnitLimitRow(row);
    if (row.familyDefault) {
      assert.equal(audit.enabled, true, `${row.id} must pass before the family-default tier can use it`);
    }
  }

  const density = auditedFamilyDisplayDecision({ mnemonic: "RHOB", display_unit: "kg/m3" });
  assert.equal(density.enabled, true);
  assert.deepEqual(density.range, { min: 1950, max: 2950 });
  assert.match(density.reason, /exact registered conversion/u);

  const slowness = auditedFamilyDisplayDecision({ mnemonic: "DTC", display_unit: "us/m" });
  assert.equal(slowness.enabled, true);
  assert.deepEqual(slowness.range, { min: 780, max: 120 });
  assert.match(slowness.reason, /within the cited 15% screen/u);

  const attenuationRow = UNIT_LIMIT_ROWS.find((row) => row.id === "ACOUSTIC_ATTENUATION_RATE:dB/m");
  const attenuation = auditUnitLimitRow(attenuationRow);
  assert.equal(attenuation.enabled, false);
  assert.equal(Math.round(attenuation.divergenceFactor * 100) / 100, 6.56);
  assert.match(attenuation.reason, /disabled.*exceeds the cited 15% screen/u);

  const unknown = auditedFamilyDisplayDecision({ mnemonic: "RHOB", display_unit: "lb/ft3" });
  assert.equal(unknown.enabled, false);
  assert.equal(unknown.range, null);
  assert.match(unknown.reason, /disabled.*no audited unit-limit row/u);

  const fallback = resolveBoundAxisRange({
    binding: { resolved: [{ mnemonic: "RHOB", display_unit: "lb/ft3" }] },
    user: null,
    finiteData: { min: 2.1, max: 2.8 },
    validity: null,
  });
  assert.equal(fallback.tier, "finite_data");
  assert.equal(fallback.familyLimitAudit.enabled, false);
  assert.match(formatAxisRangeLabel("X", fallback), /family limit disabled/u);
  assert.deepEqual(axisRangeExportRecord("x", fallback).familyLimitAudit, fallback.familyLimitAudit);

  for (const panel of [
    "crossplotPanel.ts",
    "histogramPanel.ts",
    "pickettPanel.ts",
    "correlationPanel.ts",
    "vegaPanel.ts",
  ]) {
    const source = await readFile(new URL(`../src/ui/${panel}`, import.meta.url), "utf8");
    assert.match(source, /resolveBoundAxisRange/, `${panel} must execute the audited activation gate`);
    assert.match(source, /formatAxisRangeSummary/, `${panel} must disclose a disabled row's reason`);
    assert.match(source, /axisRanges: state\.axis_ranges/, `${panel} must export the audit custody`);
  }
});

test("every_pilot_histogram_uses_half_open_bins_with_a_closed_final_endpoint_counts_non_finite_samples_separately_and_displays_the_sum_of_bin_counts", async () => {
  // CORRECTNESS - SB-PLT-006 / SB-PLT-T06/T07. docs/PRD_v2/23_plotting-interactivity.md
  // sections 4.2, 5 and 6 cite the plotting dossier sections 2.4, 2.7 and 5.1-5.3:
  // [0,1,2,3] over [0,3] in three bins is [1,1,2], while [0,NaN,+Inf,1]
  // over [0,1] has displayed total 2 and non-finite-excluded count 2. The chapter's
  // sourced product bounds are exactly default=50, minimum=1 and maximum=200 bins.
  const {
    HISTOGRAM_BINS_DEFAULT,
    HISTOGRAM_BINS_MAX,
    HISTOGRAM_BINS_MIN,
    canonicalHistogram,
    normalizeHistogramBinCount,
  } = await load("/src/distribution.ts");
  const { computeHistogram } = await load("/src/ui/histogramPanel.ts");
  const { computeMarginalHistogram } = await load("/src/ui/crossplotPanel.ts");
  const { buildVegaHistogramData } = await load("/src/ui/vegaPanel.ts");

  assert.equal(HISTOGRAM_BINS_DEFAULT, 50);
  assert.equal(HISTOGRAM_BINS_MIN, 1);
  assert.equal(HISTOGRAM_BINS_MAX, 200);
  assert.equal(normalizeHistogramBinCount(0), 1);
  assert.equal(normalizeHistogramBinCount(201), 200);
  assert.equal(normalizeHistogramBinCount(Number.NaN), 50);

  const endpoints = [0, 1, 2, 3];
  const missing = [0, Number.NaN, Number.POSITIVE_INFINITY, 1];
  const adapters = [
    ["canonical", (values, min, max) => canonicalHistogram(values, min, max, 3)],
    ["Histogram", (values, min, max) => computeHistogram(values, min, max, 3)],
    ["Crossplot marginals", (values, min, max) => computeMarginalHistogram(values, min, max, 3, false)],
    ["Vega", (values, min, max) => buildVegaHistogramData(values, min, max, 3)],
  ];
  for (const [surface, run] of adapters) {
    const endpointResult = run(endpoints, 0, 3);
    assert.deepEqual(endpointResult.counts, [1, 1, 2], `${surface}: the final upper endpoint belongs to the final bin`);
    assert.deepEqual(endpointResult.edges, [0, 1, 2, 3], `${surface}: the three equal bins retain their exact edges`);
    assert.equal(endpointResult.displayedTotal, 4, `${surface}: displayed total is the sum of counts`);
    assert.equal(endpointResult.counts.reduce((sum, count) => sum + count, 0), endpointResult.displayedTotal);
    assert.equal(endpointResult.nonFiniteExcluded, 0);

    const missingResult = run(missing, 0, 1);
    assert.equal(missingResult.displayedTotal, 2, `${surface}: only finite in-range samples are displayed`);
    assert.equal(missingResult.counts.reduce((sum, count) => sum + count, 0), 2);
    assert.equal(missingResult.nonFiniteExcluded, 2, `${surface}: NaN and infinity are counted separately`);
  }

  const vega = buildVegaHistogramData(endpoints, 0, 3, 3);
  assert.deepEqual(
    vega.rows,
    [
      { binStart: 0, binEnd: 1, count: 1 },
      { binStart: 1, binEnd: 2, count: 1 },
      { binStart: 2, binEnd: 3, count: 2 },
    ],
    "Vega receives the already-governed bins instead of choosing a private bin transform",
  );

  // Executed adapters above prove arithmetic. This second side inventories the live draw/export
  // routes so a dead shared helper cannot pass while a panel keeps private binning.
  const histogramSource = await readFile(new URL("../src/ui/histogramPanel.ts", import.meta.url), "utf8");
  const crossplotSource = await readFile(new URL("../src/ui/crossplotPanel.ts", import.meta.url), "utf8");
  const vegaSource = await readFile(new URL("../src/ui/vegaPanel.ts", import.meta.url), "utf8");
  const logViewSource = await readFile(new URL("../src/ui/logViewPanel.ts", import.meta.url), "utf8");
  assert.match(histogramSource, /canonicalHistogram\(/, "the primary draw and its static vector redraw share the contract");
  assert.match(histogramSource, /displayed n=\$\{displayedTotal\} of analysis n=/, "the primary axis discloses the bar population");
  assert.match(crossplotSource, /computeMarginalHistogram\(/, "crossplot marginals execute the tested adapter");
  assert.match(crossplotSource, /marginal displayed n X=/, "crossplot discloses both marginal bar populations");
  assert.match(crossplotSource, /drawStatic[\s\S]*drawCrossplot\(/, "crossplot vector export reruns the same marginal draw");
  assert.match(vegaSource, /buildVegaHistogramData\(/, "the live Vega grammar executes the tested pre-bin adapter");
  assert.match(vegaSource, /displayed total=\$\{histogram\.displayedTotal\}/, "Vega discloses the pre-binned bar population");
  assert.doesNotMatch(vegaSource, /field:\s*"x",\s*bin:\s*true/, "Vega may not select a private implicit bin contract");
  assert.match(vegaSource, /current\.view\.toSVG\(\)/, "Vega SVG export uses the rendered governed view");
  assert.match(logViewSource, /canonicalHistogram\(/, "log-view point and array histogram glyphs use the same contract");
});

test("track curve keys distinguish equal mnemonics from different imported sets", async () => {
  const { availableTrackSets, hasTrackCurve, trackCurveKey } = await load("/src/trackCurveRequest.ts");
  assert.equal(trackCurveKey({ curve_name: "gr" }), "GR");
  assert.notEqual(
    trackCurveKey({ curve_name: "GR", set_name: "WIRE" }),
    trackCurveKey({ curve_name: "GR", set_name: "WIRE_1" }),
  );
  assert.equal(
    trackCurveKey({ curve_name: " gr ", set_name: " WIRE_1 " }),
    trackCurveKey({ curve_name: "GR", set_name: "WIRE_1" }),
  );
  const inventory = [
    { curve_name: "GR", set_name: "WIRE" },
    { curve_name: "GR", set_name: "WIRE_1" },
    { curve_name: "PEF", set_name: "WIRE_1" },
  ];
  assert.deepEqual(
    availableTrackSets(inventory, "gr"),
    ["WIRE", "WIRE_1"],
    "a mnemonic only offers sets that actually contain it",
  );
  assert.deepEqual(
    availableTrackSets(inventory, "GR", "LEGACY_SET"),
    ["LEGACY_SET", "WIRE", "WIRE_1"],
    "an existing cross-well layout keeps its saved set until the user changes the mnemonic",
  );
  assert.equal(hasTrackCurve(inventory, { curve_name: "PEF", set_name: "WIRE_1" }), true);
  assert.equal(hasTrackCurve(inventory, { curve_name: "PEF", set_name: "WIRE" }), false);
});

test("every_plot_statistic_records_its_population_interval_selection_finite_pairs_exclusions_percentile_interpolation_and_standard_deviation_choice", async () => {
  // CORRECTNESS — SB-PLT-009 / SB-PLT-T12/T13. docs/PRD_v2/23_plotting-interactivity.md
  // §4.2 requires each record to disclose population, interval, selection, finite-pair count,
  // exclusion counts, percentile interpolation and sample/population standard-deviation choice.
  // T12 independently supplies count=3, mean=2, P50=2 and two non-finite exclusions for
  // [1,2,3,NaN,+Inf]. T13 and the cited §5.2 box parameters supply P5/P25/P50/P75/P95 over 0..100.
  const { applyPlotRangePolicy } = await load("/src/ui/plotRangePolicy.ts");
  const {
    buildPlotStatisticsRecord,
    formatPlotStatisticsRecord,
    plotStatisticsInterval,
  } = await load("/src/ui/plotCanvas.ts");
  const {
    DEFAULT_HISTOGRAM_OPTIONS,
    buildHistogramStatisticsRecord,
  } = await load("/src/ui/histogramPanel.ts");
  const {
    DEFAULT_CROSSPLOT_OPTIONS,
    buildCrossplotStatisticsRecords,
  } = await load("/src/ui/crossplotPanel.ts");
  const {
    buildVegaBoxStatistics,
    buildVegaStatisticsRecords,
  } = await load("/src/ui/vegaPanel.ts");
  const { buildPickettStatisticsRecords } = await load("/src/ui/pickettPanel.ts");
  const {
    DEFAULT_CORRELATION_OPTIONS,
    buildCorrelationStatisticsRecord,
  } = await load("/src/ui/correlationPanel.ts");

  const input = Float32Array.of(1, 2, 3, Number.NaN, Number.POSITIVE_INFINITY);
  const policy = applyPlotRangePolicy([{ values: input, display: null, validity: null }], false);
  const eligible = Float32Array.from(policy.indices.map((index) => input[index]));
  const context = {
    binding_channel: "x",
    channel: "value",
    population: "active_well",
    well_ids: ["scope-a"],
    interval: { low: 100, high: 101, closure: "[lo,hi)" },
    selection: { kind: "all_eligible", selection_id: null, label: "all eligible", applied: false },
    policy,
    selection_excluded: 0,
    unpaired_or_unclassified_excluded: 0,
  };
  const sample = buildPlotStatisticsRecord(eligible, { ...context, standard_deviation: "sample_n_minus_one" });
  assert.equal(sample.values.count, 3);
  assert.equal(sample.values.mean, 2);
  assert.equal(sample.values.p50, 2);
  assert.equal(sample.values.std, 1, "sample standard deviation divides by n-1");
  assert.equal(sample.population, "active_well");
  assert.equal(sample.channel, "value");
  assert.equal(sample.binding_channel, "x");
  assert.deepEqual(sample.well_ids, ["scope-a"]);
  assert.deepEqual(sample.interval, { low: 100, high: 101, closure: "[lo,hi)" });
  assert.deepEqual(sample.selection, { kind: "all_eligible", selection_id: null, label: "all eligible", applied: false });
  assert.equal(sample.finite_pair_count, 3);
  assert.deepEqual(sample.exclusions, {
    input_count: 5,
    non_finite: 2,
    log_domain: 0,
    validity: 0,
    selection: 0,
    unpaired_or_unclassified: 0,
    display_hidden: 0,
  });
  assert.equal(sample.percentile_interpolation, "linear_index_n_minus_one");
  assert.equal(sample.standard_deviation, "sample_n_minus_one");
  assert.match(formatPlotStatisticsRecord(sample), /active well.*interval=\[100,101\).*selection=all eligible.*finite pairs=3.*non-finite=2.*percentile=linear index \(n-1\).*std=sample \(n-1\)/u);

  const population = buildPlotStatisticsRecord(eligible, {
    ...context,
    population: "pooled",
    well_ids: ["scope-a", "scope-b"],
    selection: { kind: "named", selection_id: "sel-1", label: "selected samples", applied: true },
    standard_deviation: "population_n",
  });
  assert.equal(population.values.std, Math.sqrt(2 / 3), "population standard deviation divides by n");
  assert.equal(population.population, "pooled");
  assert.equal(population.selection.selection_id, "sel-1");
  assert.equal(population.standard_deviation, "population_n");
  assert.deepEqual(
    plotStatisticsInterval(100, null),
    { low: 100, high: null, closure: "[lo,+inf)" },
    "a last-top-to-TD population must not be mislabeled as all depth",
  );
  assert.deepEqual(
    plotStatisticsInterval(null, 101),
    { low: null, high: 101, closure: "(-inf,hi)" },
    "an upper-bounded population must retain its only finite limit",
  );

  const liveRecords = [
    ["Histogram", [buildHistogramStatisticsRecord(
      input, DEFAULT_HISTOGRAM_OPTIONS, "VALUE", "scope-a", 100, 101,
    )]],
    ["Crossplot", buildCrossplotStatisticsRecords(
      input,
      input,
      DEFAULT_CROSSPLOT_OPTIONS,
      "X",
      "Y",
      "scope-a",
      100,
      101,
      null,
      null,
    )],
    ["Vega", buildVegaStatisticsRecords(
      Array.from(input, (x, index) => ({ x, depth: index })),
      "histogram",
      { apply: false, x: null, y: null },
      "scope-a",
      100,
      101,
      "VALUE",
      "",
      null,
      null,
    )],
    ["Pickett", buildPickettStatisticsRecords(
      input,
      input,
      undefined,
      "RT",
      "PHIE",
      "scope-a",
      100,
      101,
      null,
      null,
    )],
    ["Correlation", [buildCorrelationStatisticsRecord(
      input,
      Float32Array.of(10, 11, 12, 13, 14),
      DEFAULT_CORRELATION_OPTIONS,
      ["scope-a", "scope-b"],
      null,
      null,
    )]],
  ];
  for (const [surface, records] of liveRecords) {
    assert.ok(records.length > 0 && records.every(Boolean), `${surface}: the live adapter returns its governed record`);
    for (const record of records) {
      assert.equal(record.finite_pair_count, 3, `${surface}: finite-pair count is T12`);
      assert.equal(record.exclusions.non_finite, 2, `${surface}: non-finite exclusions are T12`);
      assert.equal(record.values.mean, 2, `${surface}: mean is T12`);
      assert.equal(record.values.p50, 2, `${surface}: P50 is T12`);
      assert.equal(record.standard_deviation, "sample_n_minus_one", `${surface}: estimator choice is explicit`);
      if (surface === "Correlation") {
        assert.equal(record.population, "pooled", "Correlation discloses its real pooled-well population");
        assert.deepEqual(record.well_ids, ["scope-a", "scope-b"]);
      }
    }
  }
  const clippedHistogram = buildHistogramStatisticsRecord(
    Float32Array.of(1, 2, 3),
    DEFAULT_HISTOGRAM_OPTIONS,
    "VALUE",
    "scope-a",
    100,
    101,
    "all eligible",
    { min: 2, max: 3 },
  );
  assert.equal(clippedHistogram.finite_pair_count, 3, "Histogram display clipping cannot change statistics n");
  assert.equal(clippedHistogram.exclusions.display_hidden, 1, "Histogram records the finite value hidden by its display range");

  const ordered = Array.from({ length: 101 }, (_, value) => value);
  const box = buildVegaBoxStatistics(ordered);
  assert.deepEqual(
    { lo: box.lo, q1: box.q1, med: box.med, q3: box.q3, hi: box.hi, n: box.n },
    { lo: 5, q1: 25, med: 50, q3: 75, hi: 95, n: 101 },
    "the Vega box uses the same governed P5/P25/P50/P75/P95 contract as Histogram",
  );

  const groupedRows = [
    ...ordered.map((x, depth) => ({ x, depth, group: "1" })),
    { x: Number.NaN, depth: 101, group: "1" },
    { x: 200, depth: 102, group: "2" },
    { x: 300, depth: 103, group: "2" },
    { x: 400, depth: 104 },
  ];
  const raincloudRecords = buildVegaStatisticsRecords(
    groupedRows,
    "raincloud",
    { apply: false, x: null, y: null },
    "scope-a",
    100,
    101,
    "VALUE",
    "",
    { min: 25, max: 250 },
    null,
  );
  assert.equal(raincloudRecords.length, 2, "each displayed raincloud group owns one statistics record");
  assert.deepEqual(
    raincloudRecords.map((record) => ({
      label: record.selection.label,
      applied: record.selection.applied,
      n: record.finite_pair_count,
      nonFinite: record.exclusions.non_finite,
      selection: record.exclusions.selection,
      unclassified: record.exclusions.unpaired_or_unclassified,
      hidden: record.exclusions.display_hidden,
      p50: record.values.p50,
    })),
    [
      { label: "group 1; all eligible", applied: true, n: 101, nonFinite: 1, selection: 2, unclassified: 1, hidden: 25, p50: 50 },
      { label: "group 2; all eligible", applied: true, n: 2, nonFinite: 1, selection: 101, unclassified: 1, hidden: 1, p50: 250 },
    ],
    "group-specific statistics cannot be replaced by one plausible whole-population summary",
  );

  // Arithmetic above is necessary but insufficient: inventory every live plotting consumer and
  // the common screen/export record so a dead helper or value-only chip cannot satisfy the test.
  for (const panel of ["histogramPanel.ts", "crossplotPanel.ts", "pickettPanel.ts", "correlationPanel.ts", "vegaPanel.ts"]) {
    const source = await readFile(new URL(`../src/ui/${panel}`, import.meta.url), "utf8");
    assert.match(source, /buildPlotStatisticsRecord\(/, `${panel} must build the governed record`);
    assert.match(source, /formatPlotStatisticsRecord\(/, `${panel} must disclose the record on screen`);
    assert.match(source, /statisticsRecords:/, `${panel} must carry the record into plot export`);
  }
  const crossplotSource = await readFile(new URL("../src/ui/crossplotPanel.ts", import.meta.url), "utf8");
  assert.match(
    crossplotSource,
    /if \(!plot\) \{[\s\S]*?return;\s*\}\s*refreshStatisticsRecords\(\);/u,
    "the successful live crossplot draw must refresh the records, not only its no-data refusal",
  );
  const ipcSource = await readFile(new URL("../src/ipc.ts", import.meta.url), "utf8");
  const rustSource = await readFile(new URL("../src-tauri/src/plotting.rs", import.meta.url), "utf8");
  assert.match(ipcSource, /statisticsRecords\?: PlotStatisticsRecord\[\]/, "the export scope carries typed statistics records");
  assert.match(rustSource, /statistics_records: Vec<PlotStatisticsRecord>/, "Rust validates and serializes the same records");
});

test("characterizes_regression_as_coefficients_without_a_versioned_scientific_record", async () => {
  // CHARACTERIZATION — SB-PLT-010 / SB-PLT-T14 cites the arithmetic fixture
  // y=2+3x for x=1..5. The four-key result is the current PARTIAL payload, not proof
  // of the required model/version/space/exclusion/interval/well/revision record.
  const { fitRegression } = await load("/src/ui/crossplotPanel.ts");
  const fit = fitRegression([1, 2, 3, 4, 5], [5, 8, 11, 14, 17], "linear", "yx");

  assert.ok(fit);
  assert.equal(fit.a, 2);
  assert.equal(fit.b, 3);
  assert.equal(fit.r2, 1);
  assert.equal(fit.n, 5);
  assert.deepEqual(Object.keys(fit).sort(), ["a", "b", "n", "r2"]);
});

test("characterizes_linked_brushing_as_one_ephemeral_scope_with_exact_depth_membership", async () => {
  // CHARACTERIZATION — SB-PLT-018 / SB-PLT-T29 requires two named persistent selections.
  // The replacement and two-field shape below deliberately describe today's single
  // in-memory BrushSelection; they are not presented as the specified coexistence contract.
  const { appState, clearBrush, setBrushedDepths } = await load("/src/state.ts");
  clearBrush();

  setBrushedDepths("scope-a", new Set([100, 100.5]));
  assert.deepEqual([...appState.brushedDepths.get().depths], [100, 100.5]);
  setBrushedDepths("scope-b", new Set([200]));

  const current = appState.brushedDepths.get();
  assert.equal(current.wellId, "scope-b");
  assert.deepEqual([...current.depths], [200], "the second selection replaces the first");
  assert.deepEqual(Object.keys(current).sort(), ["depths", "wellId"]);
  clearBrush();
  assert.equal(appState.brushedDepths.get(), null);
});

test("an_unknown_future_template_field_survives_crossplot_option_normalization", async () => {
  // CORRECTNESS — SB-PLT-025 / SB-PLT-T36 specifies that an unknown future field is
  // preserved or migration refuses; this fixture pins the shipped preservation route.
  const { normalizeCrossplotOptions } = await load("/src/ui/crossplotPanel.ts");
  const future = { schema: 7, semanticBinding: "future-axis-contract" };
  const normalized = normalizeCrossplotOptions({ future_template_field: future });

  assert.deepEqual(normalized.future_template_field, future);
});

test("a_long_axis_label_and_outside_legend_stay_uncropped_vectors_while_the_same_print_is_labelled_raster_and_keeps_its_provenance_footer", async () => {
  // CORRECTNESS — SB-PLT-026 / SB-PLT-T37/T38. The chapter requires the same
  // scientific draw at paper scale, uncropped vector labels/legend, and an explicitly
  // labelled raster print retaining its provenance footer. The deliberately small
  // source canvas and out-of-frame text pin automatic bound expansion from both sides;
  // the strings and coordinates are discriminator fixtures, not scientific values.
  const { imageExportMenuEntries, paperProvenanceFooter, rasterPrintRecord } = await load("/src/ui/plotExport.ts");
  const { validatePaperExportRecord } = await load("/src/ui/paperExport.ts");
  const { renderPlotToPaperSvg } = await load("/src/ui/svgExport.ts");
  const { renderPlotToPaperPdf } = await load("/src/ui/pdfExport.ts");
  const scope = {
    wellIds: ["scope-a"],
    curves: ["bulk-density"],
    plotBindings: [{ intent: { channel: "x", semantic_request: "bulk density", required: true }, resolved: [] }],
    axisRanges: [{ axis: "x", min: 1, max: 2, tier: "user" }],
    statisticsRecords: [{ exclusions: { input_count: 11, non_finite: 2, log_domain: 0, validity: 1, selection: 0, unpaired_or_unclassified: 0, display_hidden: 0 } }],
  };
  const axis = "A deliberately long quantitative axis label";
  const legend = "Outside legend";
  const annotation = "Excluded: 3";
  const draws = [];
  const measuredLegendWidths = [];
  const draw = (canvas) => {
    draws.push([canvas.width, canvas.height]);
    const ctx = canvas.__recordingCtx2d;
    ctx.font = "10px sans-serif";
    measuredLegendWidths.push(ctx.measureText(legend).width);
    ctx.textAlign = "right";
    ctx.fillText(axis, -4, canvas.height / 2);
    ctx.textAlign = "left";
    ctx.fillText(legend, canvas.width + 8, 20);
    ctx.fillText(annotation, 20, canvas.height - 8);
    return { theme: { bg: "#ffffff" } };
  };

  const svg = renderPlotToPaperSvg(100, 80, draw, scope);
  const pdf = renderPlotToPaperPdf(100, 80, draw, scope);
  assert.ok(svg);
  assert.ok(pdf);
  for (const text of [axis, legend, annotation, paperProvenanceFooter(scope)]) {
    assert.match(svg, new RegExp(text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")), `${text} remains SVG vector text`);
    assert.match(pdf.content, new RegExp(text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")), `${text} remains PDF vector text`);
  }
  assert.match(svg, /<metadata id="sandibumi-paper-export-v1">/);
  assert.equal(pdf.paperRecord.crop_proof, "all_recorded_bounds_inside_page");
  assert.ok(
    pdf.paperRecord.content_bounds.min_x <= -4 - axis.length * 9,
    "the page uses the rendered label's measured left bound rather than a character-count estimate",
  );
  assert.ok(
    pdf.paperRecord.content_bounds.max_x >= 108 + legend.length * 9,
    "the page uses the rendered legend's measured right bound rather than a character-count estimate",
  );
  assert.ok(pdf.paperRecord.page_bounds.min_x <= pdf.paperRecord.content_bounds.min_x);
  assert.ok(pdf.paperRecord.page_bounds.max_x >= pdf.paperRecord.content_bounds.max_x);
  assert.ok(pdf.paperRecord.page_bounds.min_y <= pdf.paperRecord.content_bounds.min_y);
  assert.ok(pdf.paperRecord.page_bounds.max_y >= pdf.paperRecord.content_bounds.max_y);
  assert.deepEqual(
    measuredLegendWidths,
    [legend.length * 9, legend.length * 9, legend.length * 9],
    "SVG measurement, PDF preflight, and PDF draw consume the same rendered text width",
  );
  assert.ok(draws.length >= 3, "SVG and PDF each rerun the supplied scientific draw; PDF also preflights bounds");
  const sourceCroppingLie = structuredClone(pdf.paperRecord);
  sourceCroppingLie.content_bounds.max_x = 99;
  assert.throws(
    () => validatePaperExportRecord(sourceCroppingLie),
    /source canvas is cropped/,
    "a page cannot prove no crop by declaring content smaller than its source canvas",
  );

  const entries = imageExportMenuEntries(
    () => null,
    "plot",
    () => {},
    () => "<svg/>",
    () => ({ width: 1, height: 1, commands: [] }),
    undefined,
    () => ({ wellIds: [], curves: [] }),
  );
  const labels = entries.map((entry) => entry.label);

  assert.ok(labels.includes("Export SVG (vector)…"));
  assert.ok(labels.includes("Export PDF (vector)…"));
  assert.ok(labels.includes("Print raster…"));
  const raster = rasterPrintRecord(100, 80, scope);
  assert.equal(raster.medium, "print-raster");
  assert.equal(raster.unit, "px", "raster backing-store pixels are never mislabelled as physical points");
  assert.equal(raster.provenance_footer, paperProvenanceFooter(scope));
  assert.equal(raster.crop_proof, "raster_pixels_preserved_before_browser_print_layout");
});

test("characterizes_crossplot_static_draw_and_z_colours_as_separately_invalidated_subsets", async () => {
  // CHARACTERIZATION — SB-PLT-028 cites the current crossplot source. These memo and
  // draw boundaries are the shipped PARTIAL subset; the test does not claim that every
  // range, quantile, transform, invariant overlay and transient layer is separated.
  const { buildCrossplotContent } = await load("/src/ui/crossplotPanel.ts");
  const source = Function.prototype.toString.call(buildCrossplotContent);

  assert.match(source, /colorMemo/);
  assert.match(source, /dataGen/);
  assert.match(source, /drawStatic/);
  assert.ok(source.indexOf("drawStatic") < source.lastIndexOf("redraw"));
  assert.match(source, /plot\s*=\s*drawStatic\(canvas,\s*hoverIdx\)/);
});

test("every_async_plot_build_and_refetch_is_registered_and_reverse_order_or_data_revision_completion_never_replaces_the_active_panel", async () => {
  // CORRECTNESS — SB-PLT-029 / SB-PLT-T28/T33. The expected inventory comes from the
  // five plot surfaces in docs/PRD_v2/23_plotting-interactivity.md §3.1 plus T27's
  // viewport refetch; the newest-generation-only result and stale disposal come from §6.
  const {
    PLOT_ASYNC_LOAD_REGISTRY,
    beginPlotAsyncGeneration,
    commitPlotAsyncGeneration,
  } = await load("/src/ui/plotAsync.ts");
  const expectedInventory = [
    ["workspace-plot-build", "src/ui/workspace.ts"],
    ["histogram-data-refetch", "src/ui/histogramPanel.ts"],
    ["histogram-context-refetch", "src/ui/histogramPanel.ts"],
    ["crossplot-data-refetch", "src/ui/crossplotPanel.ts"],
    ["crossplot-core-refetch", "src/ui/crossplotPanel.ts"],
    ["crossplot-context-refetch", "src/ui/crossplotPanel.ts"],
    ["pickett-data-refetch", "src/ui/pickettPanel.ts"],
    ["pickett-context-refetch", "src/ui/pickettPanel.ts"],
    ["correlation-data-refetch", "src/ui/correlationPanel.ts"],
    ["correlation-well-refetch", "src/ui/correlationPanel.ts"],
    ["vega-data-refetch", "src/ui/vegaPanel.ts"],
    ["vega-selector-refetch", "src/ui/vegaPanel.ts"],
    ["vega-editor-load", "src/ui/vegaPanel.ts"],
    ["vega-resize", "src/ui/vegaPanel.ts"],
    ["logview-viewport-refetch", "src/ui/viewportRefetch.ts"],
  ];
  assert.deepEqual(
    PLOT_ASYNC_LOAD_REGISTRY.map(({ id, owner }) => [id, owner]),
    expectedInventory,
  );
  // AUDIT-2026-08-20 finding 57: an owner may create the token itself, or hand its registered
  // id to shared machinery that creates it. The three context refetches do the latter, through
  // plotCommon's createContextReload, so this follows the delegation rather than forbidding it.
  // What it still refuses is a registered id nobody ever makes a token from.
  const sharedContextReload = await readFile(new URL("../src/ui/plotCommon.ts", import.meta.url), "utf8");
  assert.match(
    sharedContextReload,
    /beginPlotAsyncGeneration\(spec\.operation,/u,
    "the shared context reload must create the token from the id it was handed",
  );
  for (const [id, owner] of expectedInventory) {
    const source = await readFile(new URL(`../${owner}`, import.meta.url), "utf8");
    const creates = new RegExp(`beginPlotAsyncGeneration\\(\\s*[\"']${id}[\"']`).test(source);
    const delegates = new RegExp(`operation: [\"']${id}[\"']`).test(source);
    assert.ok(
      creates || delegates,
      `${id} must create its registered token in ${owner}, or hand that id to the shared reload that does`,
    );
  }
  const workspaceSource = await readFile(new URL("../src/ui/workspace.ts", import.meta.url), "utf8");
  const workspaceCommit = workspaceSource.indexOf("commitPlotAsyncGeneration(token");
  const workspaceAppend = workspaceSource.indexOf("host.appendChild(content.el)", workspaceCommit);
  assert.ok(workspaceCommit >= 0 && workspaceAppend > workspaceCommit, "the workspace checks and disposes before panel replacement");

  const correlationSource = await readFile(new URL("../src/ui/correlationPanel.ts", import.meta.url), "utf8");
  assert.match(correlationSource, /async function reload\(\): Promise<boolean>/);
  assert.match(correlationSource, /\.then\(\(applied\) => \{\s*if \(!applied\) return;\s*draw\(\)/);

  const vegaSource = await readFile(new URL("../src/ui/vegaPanel.ts", import.meta.url), "utf8");
  const detachedHost = vegaSource.indexOf('const stagingHost = document.createElement("div")');
  const detachedEmbed = vegaSource.indexOf("vegaEmbed(stagingHost", detachedHost);
  const vegaGuard = vegaSource.indexOf("isPlotAsyncGenerationCurrent(token", detachedEmbed);
  const activeVegaCommit = vegaSource.indexOf("chartHost.replaceChildren", vegaGuard);
  assert.ok(detachedHost >= 0 && detachedEmbed > detachedHost, "Vega embeds only into a detached host while pending");
  assert.ok(vegaGuard > detachedEmbed && activeVegaCommit > vegaGuard, "Vega checks freshness before touching the live host");
  assert.doesNotMatch(vegaSource, /vegaEmbed\(chartHost/);

  const deferred = () => {
    let resolve;
    const promise = new Promise((done) => { resolve = done; });
    return { promise, resolve };
  };
  let generation = 0;
  let activePanel = "initial";
  const disposed = [];
  const oldLoad = deferred();
  const newestLoad = deferred();
  const oldToken = beginPlotAsyncGeneration("workspace-plot-build", ++generation);
  const oldSettlement = oldLoad.promise.then((content) =>
    commitPlotAsyncGeneration(oldToken, generation, false, content, {
      apply: (value) => { activePanel = value.id; },
      disposeStale: (value) => disposed.push(value.id),
    }));
  const newestToken = beginPlotAsyncGeneration("workspace-plot-build", ++generation);
  const newestSettlement = newestLoad.promise.then((content) =>
    commitPlotAsyncGeneration(newestToken, generation, false, content, {
      apply: (value) => { activePanel = value.id; },
      disposeStale: (value) => disposed.push(value.id),
    }));

  newestLoad.resolve({ id: "newest" });
  assert.equal(await newestSettlement, "applied");
  oldLoad.resolve({ id: "old" });
  assert.equal(await oldSettlement, "stale");
  assert.equal(activePanel, "newest", "reverse-order T28 keeps the newest panel");
  assert.deepEqual(disposed, ["old"], "the superseded build is disposed before any active mutation");

  const priorRevision = deferred();
  const revisionToken = beginPlotAsyncGeneration("histogram-data-refetch", ++generation);
  const priorSettlement = priorRevision.promise.then((content) =>
    commitPlotAsyncGeneration(revisionToken, generation, false, content, {
      apply: (value) => { activePanel = value.id; },
      disposeStale: (value) => disposed.push(value.id),
    }));
  beginPlotAsyncGeneration("histogram-data-refetch", ++generation); // the new data revision
  priorRevision.resolve({ id: "prior-revision" });
  assert.equal(await priorSettlement, "stale");
  assert.equal(activePanel, "newest", "T33's stale data revision never replaces current content");
  assert.deepEqual(disposed, ["old", "prior-revision"]);
});

test("one_shared_context_reload_serves_all_three_overlays_reports_under_each_panels_own_name_and_goes_silent_once_superseded", async () => {
  // AUDIT-2026-08-20 finding 57. The multi-well context reload existed three times over -
  // histogram, Pickett and crossplot - about sixty near-verbatim lines each. Four concerns had
  // been added to all three copies rather than to one, the staleness token among them. A missed
  // staleness check does not throw: it paints the overlay of a well the user has already moved
  // off, under the current well's name, and nothing downstream can tell.
  const { createContextReload } = await load("/src/ui/plotCommon.ts");
  const spec = (label) => {
    const status = [];
    const applied = [];
    const reload = createContextReload({
      kind: label.toLowerCase(),
      label,
      operation: `${label.toLowerCase()}-context-refetch`,
      well: { well_id: "W-ACTIVE", well_name: "SANDI-1" },
      scope: { backend: () => ({ kind: "all" }), namesFor: (ids) => ids },
      zoneSel: { select: { value: "*" }, current: () => ({ zoneName: "" }) },
      handoff: { show() {}, clear() {} },
      curves: () => ["GR"],
      project: (layer) => layer,
      hadLayers: () => false,
      apply: (next) => applied.push(next),
      setPendingManifest: () => {},
      setStatus: (text) => status.push(text),
      updateScopeUi: () => {},
      redraw: () => {},
    });
    return { reload, status, applied };
  };

  // A - the scope cannot resolve here (no Tauri bridge under vite), which is the refusal path
  // every panel shares. Each must say WHICH plot refused, or a docked workspace reports a
  // failure with no way to tell which of three panels produced it.
  for (const label of ["Histogram", "Pickett", "Crossplot"]) {
    const panel = spec(label);
    await panel.reload.reload();
    assert.equal(panel.status.length, 1, `${label} must report its refusal exactly once`);
    assert.ok(
      panel.status[0].startsWith(`${label} scope refused: `),
      `the refusal must name the panel that refused, got: ${panel.status[0]}`,
    );
    assert.deepEqual(panel.applied, [], "a refused scope must not replace the overlay");
  }

  // B - and the same refusal is SILENT once superseded. Without this the panel the user just
  // navigated away from writes its stale message over the live one.
  const superseded = spec("Histogram");
  const inFlight = superseded.reload.reload();
  superseded.reload.cancel();
  await inFlight;
  assert.deepEqual(
    superseded.status,
    [],
    "a superseded reload must not report anything - it no longer owns the status line",
  );

  // C - and structurally, so the three copies cannot grow back. The plumbing lives in exactly
  // one module; a panel names the loader and none of the primitives it wraps.
  const shared = [
    "fetchContextLayers",
    "describeContextOutcome",
    "mergeDepthReframeHandoffs",
    "contextReductionExport",
    "contextZoneWindow",
  ];
  for (const file of [
    "src/ui/histogramPanel.ts",
    "src/ui/pickettPanel.ts",
    "src/ui/crossplotPanel.ts",
  ]) {
    const text = await readFile(file, "utf8");
    assert.ok(
      text.includes("createContextReload"),
      `${file} must load its context wells through the shared reload`,
    );
    assert.deepEqual(
      shared.filter((name) => text.includes(name)),
      [],
      `${file} must not hand-roll the context reload again`,
    );
  }
});

test("a_superseded_async_plot_build_is_disposed_before_it_can_replace_the_active_panel", async () => {
  // CORRECTNESS — supporting workspace seam for SB-PLT-029 / T28-T33. The whole
  // inventory and executed reverse-order race live in the adjacent requirement test.
  const source = await readFile(new URL("../src/ui/workspace.ts", import.meta.url), "utf8");
  const tokenStart = source.indexOf('beginPlotAsyncGeneration("workspace-plot-build"');
  const generationCommit = source.indexOf("commitPlotAsyncGeneration(token", tokenStart);
  const staleDispose = source.indexOf("disposeStale:", generationCommit);
  const activeAppend = source.indexOf("host.appendChild(content.el)", staleDispose);

  assert.ok(tokenStart >= 0, "the actual workspace build creates its registered generation token");
  assert.ok(generationCommit > tokenStart, "resolved content crosses the shared currentness boundary");
  assert.ok(staleDispose > generationCommit, "stale content is disposed inside that boundary");
  assert.ok(activeAppend > staleDispose, "active-panel mutation remains after stale disposal");
});

test("a_viewport_crossing_its_loaded_high_bound_issues_one_generation_tagged_half_open_refetch_and_only_the_newest_reverse_order_response_renders", async () => {
  // CORRECTNESS — SB-PLT-017 / SB-PLT-T27/T28. The half-open interval, one tagged
  // refetch on a crossed bound, and newest-generation-only render are specified by
  // docs/PRD_v2/23_plotting-interactivity.md §4.3 and §6, citing dossier §§2.8/5.4.
  const { ViewportRefetchCoordinator } = await load("/src/ui/viewportRefetch.ts");
  const coordinator = new ViewportRefetchCoordinator();
  const pending = [];
  const requests = [];
  const rendered = [];
  const pendingNotices = [];
  const failures = [];
  const deferredLoad = (request) => {
    requests.push(request);
    return new Promise((resolve, reject) => pending.push({ resolve, reject }));
  };
  const apply = (value) => rendered.push(value);
  const reportPending = (message) => pendingNotices.push(message);
  const reportFailure = (message) => failures.push(message);

  coordinator.seedLoaded({ sourceKey: "well-a|GR", low: 100, high: 101, targetPixelHeight: 100 });
  const contained = await coordinator.refetch(
    { sourceKey: "well-a|GR", low: 100.1, high: 100.9, targetPixelHeight: 80 },
    deferredLoad,
    apply,
    reportPending,
    reportFailure,
  );
  assert.equal(contained, "loaded", "an equally dense interval already inside the loaded range does not refetch");
  assert.equal(requests.length, 0);

  const first = coordinator.refetch(
    { sourceKey: "well-a|GR", low: 100.5, high: 101.5, targetPixelHeight: 100 },
    deferredLoad,
    apply,
    reportPending,
    reportFailure,
  );
  const duplicate = await coordinator.refetch(
    { sourceKey: "well-a|GR", low: 100.5, high: 101.5, targetPixelHeight: 100 },
    deferredLoad,
    apply,
    reportPending,
    reportFailure,
  );
  assert.equal(duplicate, "pending", "the same crossed-bound request is issued once");
  assert.equal(requests.length, 1);
  assert.equal(pendingNotices.length, 1, "the one in-flight request has one visible provisional-data notice");
  assert.match(pendingNotices[0], /\[100\.5, 101\.5\).*existing samples remain visible/i);
  assert.deepEqual(requests[0], {
    sourceKey: "well-a|GR",
    low: 100.5,
    high: 101.5,
    targetPixelHeight: 100,
    operation: "logview-viewport-refetch",
    generation: 1,
  });

  const second = coordinator.refetch(
    { sourceKey: "well-a|GR", low: 101, high: 102, targetPixelHeight: 100 },
    deferredLoad,
    apply,
    reportPending,
    reportFailure,
  );
  assert.equal(requests[1].generation, 2, "each distinct async request carries a newer generation");
  pending[1].resolve("newest");
  assert.equal(await second, "applied");
  pending[0].resolve("stale");
  assert.equal(await first, "stale");
  assert.deepEqual(rendered, ["newest"], "reverse-order completion cannot repaint with stale samples");

  const failed = coordinator.refetch(
    { sourceKey: "well-a|GR", low: 101.5, high: 102.5, targetPixelHeight: 100 },
    deferredLoad,
    apply,
    reportPending,
    reportFailure,
  );
  pending[2].reject(new Error("offline"));
  assert.equal(await failed, "failed");
  assert.match(failures[0], /101\.5.*102\.5.*existing samples remain/i);

  // The executed coordinator proves the race and interval rules. This second side inventories
  // the live panel route so a dead helper cannot pass while the viewer still stretches old data.
  const panelSource = await readFile(new URL("../src/ui/logViewPanel.ts", import.meta.url), "utf8");
  assert.match(panelSource, /viewportRefetch\.refetch\(/);
  assert.match(panelSource, /getTrackData\([\s\S]*tagged\.low,[\s\S]*tagged\.high/);
  assert.match(panelSource, /this\.message\(pending\)/, "the old trace is labelled while detail is in flight");
  assert.match(panelSource, /this\.message\(failure\)/, "the coordinator's failure is visible in the panel");
});

test("a_pan_inside_the_loaded_margin_issues_no_reload_and_a_reload_that_only_tops_up_the_margin_is_not_labelled", async () => {
  // Jauhar, 2026-12-23: every pan uncovered blank track and flashed a sentence across the curves,
  // because the view held samples for exactly what was on screen. It now holds a viewport of
  // margin each side. Pinned from both sides: a short pan must NOT reload, a pan that uses up the
  // margin MUST, and only a screen that is itself uncovered is provisional.
  const { ViewportRefetchCoordinator, widenViewport } = await load("/src/ui/viewportRefetch.ts");
  const at = (low) => ({ sourceKey: "well-a|GR", low, high: low + 10, targetPixelHeight: 100 });
  const wide = widenViewport(at(100), 1);
  assert.deepEqual(wide, { sourceKey: "well-a|GR", low: 90, high: 120, targetPixelHeight: 300 });
  assert.equal((wide.high - wide.low) / wide.targetPixelHeight, 10 / 100, "the margin is loaded at the screen's own samples per pixel");

  const coordinator = new ViewportRefetchCoordinator();
  assert.equal(coordinator.covers(at(100)), false, "nothing is covered before anything is loaded");
  coordinator.seedLoaded(wide);
  const guard = (low) => coordinator.covers(widenViewport(at(low), 0.5));
  assert.equal(guard(104), true, "a pan of less than half a viewport stays inside the margin: no reload");
  assert.equal(guard(96), true, "and the same upward");
  assert.equal(guard(106), false, "a pan that leaves under half a viewport of margin reloads");
  assert.equal(coordinator.covers(at(106)), true, "while the screen itself is still fully covered, so nothing is labelled");
  assert.equal(coordinator.covers(at(111)), false, "a jump past the margin leaves the screen provisional");
  assert.equal(
    coordinator.covers({ ...at(102), high: 107 }),
    false,
    "zooming in asks for finer samples than were loaded, which is provisional too",
  );

  // A notice prints depths a person can read.
  const notices = [];
  void coordinator.refetch(
    { sourceKey: "well-a|GR", low: 1690.4999999999998, high: 3523.833333333333, targetPixelHeight: 100 },
    () => new Promise(() => {}),
    () => {},
    (message) => notices.push(message),
    () => {},
  );
  assert.match(notices[0], /\[1690\.5, 3523\.83\)/);

  // The live panel takes this route, and stays silent when only the margin is being topped up.
  const panelSource = await readFile(new URL("../src/ui/logViewPanel.ts", import.meta.url), "utf8");
  assert.match(panelSource, /covers\(widenViewport\(visible, VIEWPORT_LOAD_MARGIN \/ 2\)\)\) return;/);
  assert.match(panelSource, /refetch\(\s*widenViewport\(visible, VIEWPORT_LOAD_MARGIN\),/);
  assert.match(panelSource, /if \(!screenIsProvisional\) return;/);
});

test("every_plot_uses_one_change_only_invalidation_contract_and_a_theme_change_redraws_each_once_without_replacing_data_or_viewport_while_dispose_cancels_all_work", async () => {
  // CORRECTNESS — SB-PLT-019 / SB-PLT-T32. docs/PRD_v2/23_plotting-interactivity.md
  // §4.4 and §6 require the shared theme/data-revision/interval/selection/size contract,
  // one theme redraw with data and viewport retained, and complete subscription/work cleanup.
  // The counts below are event arithmetic, not scientific values or product defaults.
  const {
    PLOT_INVALIDATION_KINDS,
    subscribePlotInvalidationContract,
  } = await load("/src/ui/plotInvalidation.ts");

  const currentSource = (initial) => {
    let value = initial;
    const listeners = new Set();
    return {
      subscribe(listener) {
        listeners.add(listener);
        listener(value);
        return () => listeners.delete(listener);
      },
      set(next) {
        value = next;
        for (const listener of listeners) listener(next);
      },
      listenerCount: () => listeners.size,
    };
  };
  const sources = {
    theme: currentSource(0),
    dataRevision: currentSource(0),
    interval: currentSource(null),
    selection: currentSource(null),
    size: currentSource({ width: 640, height: 480 }),
  };
  const panels = ["crossplot", "histogram", "pickett", "vega", "correlation"].map((kind) => {
    const data = { identity: `${kind}-data` };
    const viewport = { identity: `${kind}-viewport` };
    const counts = Object.fromEntries(PLOT_INVALIDATION_KINDS.map((event) => [event, 0]));
    let cancelled = 0;
    const subscription = subscribePlotInvalidationContract(sources, {
      theme: () => counts.theme++,
      dataRevision: () => counts.dataRevision++,
      interval: () => counts.interval++,
      selection: () => counts.selection++,
      size: () => counts.size++,
      cancelPending: () => cancelled++,
    });
    return { kind, data, viewport, counts, subscription, cancelled: () => cancelled };
  });

  assert.deepEqual(PLOT_INVALIDATION_KINDS, ["theme", "dataRevision", "interval", "selection", "size"]);
  for (const panel of panels) {
    assert.deepEqual(panel.counts, {
      theme: 0,
      dataRevision: 0,
      interval: 0,
      selection: 0,
      size: 0,
    }, `${panel.kind} initializes from the current snapshot without treating it as a change`);
  }

  const retained = panels.map(({ data, viewport }) => ({ data, viewport }));
  sources.theme.set(1);
  for (let index = 0; index < panels.length; index++) {
    assert.equal(panels[index].counts.theme, 1, `${panels[index].kind} redraws exactly once for one theme change`);
    assert.strictEqual(panels[index].data, retained[index].data, `${panels[index].kind} retains its data`);
    assert.strictEqual(panels[index].viewport, retained[index].viewport, `${panels[index].kind} retains its viewport`);
  }

  sources.dataRevision.set(1);
  sources.interval.set({ wellId: "well-a", topName: "interval", depthMin: 100, depthMax: 101 });
  sources.selection.set({ wellId: "well-a", depths: new Set([100]) });
  sources.size.set({ width: 800, height: 600 });
  for (const panel of panels) {
    assert.deepEqual(panel.counts, {
      theme: 1,
      dataRevision: 1,
      interval: 1,
      selection: 1,
      size: 1,
    }, `${panel.kind} receives every governed invalidation once`);
    panel.subscription.dispose();
    panel.subscription.dispose();
    assert.equal(panel.cancelled(), 1, `${panel.kind} cancels pending work exactly once`);
  }
  for (const source of Object.values(sources)) assert.equal(source.listenerCount(), 0, "disposal removes every governed subscription");

  sources.theme.set(2);
  sources.dataRevision.set(2);
  sources.interval.set(null);
  sources.selection.set(null);
  sources.size.set({ width: 900, height: 700 });
  for (const panel of panels) {
    assert.deepEqual(panel.counts, {
      theme: 1,
      dataRevision: 1,
      interval: 1,
      selection: 1,
      size: 1,
    }, `${panel.kind} performs no work after disposal`);
  }

  // The executable contract alone would let a dead helper pass. Inventory the five live
  // builders and exclude their old independent invalidation lists as the opposite side.
  const liveRegistrations = new Map();
  for (const panel of [
    "crossplotPanel.ts",
    "histogramPanel.ts",
    "pickettPanel.ts",
    "vegaPanel.ts",
    "correlationPanel.ts",
  ]) {
    const source = await readFile(new URL(`../src/ui/${panel}`, import.meta.url), "utf8");
    assert.equal((source.match(/registerPlotInvalidationContract\(/g) ?? []).length, 1, `${panel} registers the shared contract exactly once`);
    assert.doesNotMatch(source, /appState\.(?:themeVersion|dataVersion|selectedInterval|brushedDepths)\.subscribe/, `${panel} has no private governed subscription list`);
    const start = source.indexOf("registerPlotInvalidationContract(");
    const end = source.indexOf("\n  });", start);
    assert.ok(end > start, `${panel} has one inspectable complete registration`);
    const registration = source.slice(start, end + 6);
    for (const event of ["theme", "dataRevision", "interval", "selection", "size", "cancelPending"]) {
      assert.match(registration, new RegExp(`\\b${event}\\s*:`), `${panel} declares a live ${event} handler`);
    }
    liveRegistrations.set(panel, registration);
  }

  for (const pattern of [/theme:\s*\(\)\s*=>\s*redraw\(\)/, /reload\(true\)/, /reloadContext\(\)/, /applySelectedInterval/, /recomputeBrush\(selection\)/, /size:\s*\(\)\s*=>\s*redraw\(\)/, /reloadGen\+\+/, /coreGen\+\+/, /cancelContextReload\(\)/, /cancelAnimationFrame/]) {
    assert.match(liveRegistrations.get("crossplotPanel.ts"), pattern, `crossplot's handler is not a no-op: ${pattern}`);
  }
  for (const pattern of [/theme:\s*\(\)\s*=>\s*redraw\(\)/, /reload\(true\)/, /reloadContext\(\)/, /applySelectedInterval/, /recomputeBrushValues\(selection\)/, /refreshStatistics\(\)/, /size:\s*\(\)\s*=>\s*redraw\(\)/, /reloadGen\+\+/, /cancelContextReload\(\)/, /cancelAnimationFrame/]) {
    assert.match(liveRegistrations.get("histogramPanel.ts"), pattern, `histogram's handler is not a no-op: ${pattern}`);
  }
  for (const pattern of [/theme:\s*\(\)\s*=>\s*redraw\(\)/, /reload\(true\)/, /reloadContext\(\)/, /applySelectedInterval/, /brushSet\s*=\s*next/, /size:\s*\(\)\s*=>\s*redraw\(\)/, /reloadGen\+\+/, /cancelContextReload\(\)/, /cancelAnimationFrame/]) {
    assert.match(liveRegistrations.get("pickettPanel.ts"), pattern, `Pickett's handler is not a no-op: ${pattern}`);
  }
  for (const pattern of [/applyBrush\(selection\)/, /repaint\(\)/, /loadCurveNames\(\)/, /render\(\)/, /applySelectedInterval/, /const resized = current/, /beginPlotAsyncGeneration\("vega-resize"/, /fitContainer\(resized\)/, /current === resized/, /gen\+\+/, /cancelAnimationFrame/]) {
    assert.match(liveRegistrations.get("vegaPanel.ts"), pattern, `Vega's handler is not a no-op: ${pattern}`);
  }
  for (const pattern of [/theme:\s*\(\)\s*=>\s*draw\(\)/, /refreshWells\(\)/, /reload\(\)/, /selectedInterval\s*=\s*interval/, /brushSelection\s*=\s*selection/, /size:\s*\(\)\s*=>\s*draw\(\)/, /reloadGen\+\+/, /clearTimeout\(fitTimer\)/, /removeWellsMenu\(\)/]) {
    assert.match(liveRegistrations.get("correlationPanel.ts"), pattern, `Correlation's handler is not a no-op: ${pattern}`);
  }

  const { captureVegaViewportDomains } = await load("/src/ui/vegaPanel.ts");
  assert.deepEqual(
    captureVegaViewportDomains([
      { axis: "x", min: 10, max: 20, tier: "user" },
      { axis: "y", min: 30, max: 40, tier: "user" },
      { axis: "colour", min: 0, max: 1, tier: "finite_data" },
    ]),
    { x: [10, 20], y: [30, 40] },
    "a theme re-embed restores the current pan/zoom domains rather than the original data domains",
  );
});

test("a_chart_missing_its_source_revision_is_blocked_on_screen_save_template_svg_and_pdf_while_one_complete_public_primary_record_survives_all_five", async () => {
  // CORRECTNESS — SB-PLT-023 / SB-PLT-T35. docs/PRD_v2/23_plotting-interactivity.md
  // §§4.5 and 6 require the complete record and the missing-revision refusal on every
  // deliverable route. Pittman, E.D. (1992), AAPG Bulletin 76(2), 191-198, Table 1 is
  // the public-primary citation already classified in chapter 15 §5; this test transports
  // metadata for a non-shipped contract fixture and does not transcribe chart values.
  const { chartRecordForSurface } = await load("/src/ui/chartProvenance.ts");
  const { normalizeCrossplotOptions } = await load("/src/ui/crossplotPanel.ts");
  const payload = JSON.stringify({ fixture: "metadata-only", values: [] });
  const complete = {
    chart_id: "pittman-1992-metadata-fixture",
    title: "Pittman 1992 metadata fixture",
    chart_type: "published-primary-metadata-fixture",
    x_quantity: "porosity",
    x_unit: "%",
    y_quantity: "permeability",
    y_unit: "mD",
    citation: "Pittman, E.D. (1992), AAPG Bulletin 76(2), 191-198, Table 1",
    publisher: "AAPG",
    revision_date: "1992",
    digitizer: "SandiBumi acceptance fixture",
    approved_derivation_path: "independently_digitized_public_primary_source",
    payload_checksum: createHash("sha256").update(payload).digest("hex"),
    transform_applied: "metadata-only; no chart values transcribed",
  };
  const surfaces = ["screen", "save", "template", "svg", "pdf"];

  for (const surface of surfaces) {
    assert.deepEqual(
      chartRecordForSurface(complete.chart_id, complete, surface),
      complete,
      `${surface} must carry the same complete stable record`,
    );
  }

  const saved = normalizeCrossplotOptions({
    chartOverlay: complete.chart_id,
    chartProvenance: complete,
  });
  assert.deepEqual(saved.chartProvenance, complete, "save/template normalization must not discard provenance");

  const missingRevision = { ...complete, revision_date: "" };
  for (const surface of surfaces) {
    assert.throws(
      () => chartRecordForSurface(complete.chart_id, missingRevision, surface),
      new RegExp(`${surface}.*revision`, "iu"),
      `${surface} must refuse the same incomplete record`,
    );
  }
  assert.throws(
    () => chartRecordForSurface("different-chart", complete, "screen"),
    /screen.*identity/iu,
    "a complete record for a different chart must not authorize the selected payload",
  );

  const [crossplot, ipc, backend] = await Promise.all([
    readFile(new URL("../src/ui/crossplotPanel.ts", import.meta.url), "utf8"),
    readFile(new URL("../src/ipc.ts", import.meta.url), "utf8"),
    readFile(new URL("../src-tauri/src/lib.rs", import.meta.url), "utf8"),
  ]);
  assert.match(crossplot, /authorizeProvenancedChart\([\s\S]*?"screen"/u);
  assert.match(crossplot, /savePlotProps\("crossplot",\s*persistedChartState\("save"\)\)/u);
  assert.match(crossplot, /buildPlotTemplateBar<[\s\S]*?persistedChartState\("template"\)/u);
  assert.match(crossplot, /surface === "svg" \|\| surface === "pdf" \? surface : "save"/u);
  assert.match(crossplot, /chartRecordForSelectedSurface\(chartSurface\)/u);
  assert.match(crossplot, /chartRenderRecord:\s*chartRenderRecord\s*\?\?/u);
  assert.match(ipc, /chartRenderRecord:\s*scope\?\.chartRenderRecord\s*\?\?/u);
  assert.match(backend, /validate_chart_render_record\(chart_render_record\.as_ref\(\)\)/u);
  assert.match(backend, /embed_chart_render_record_json_in_svg/u);
  assert.match(backend, /embed_chart_render_record_json_in_pdf/u);
});

test("a_focused_accessible_canvas_changes_view_by_keyboard_and_removes_the_handler_on_dispose", async () => {
  // CORRECTNESS — SB-PLT-030 / SB-PLT-T39 cites plotCanvas.ts:527-618 and
  // docs/PRD_v2/23_plotting-interactivity.md §4.6: every interactive plot canvas
  // keeps its current label, focus, pan/zoom, Properties and export routes.
  const { attachKeyboardPanZoom, makeCanvasAccessible } = await load("/src/ui/plotCanvas.ts");
  const attributes = new Map();
  const listeners = new Map();
  const canvas = {
    tabIndex: -1,
    setAttribute(name, value) {
      attributes.set(name, value);
    },
    hasAttribute(name) {
      return attributes.has(name);
    },
    addEventListener(name, listener) {
      listeners.set(name, listener);
    },
    removeEventListener(name, listener) {
      if (listeners.get(name) === listener) listeners.delete(name);
    },
  };
  makeCanvasAccessible(canvas, "Earlier finite-pair crossplot");
  makeCanvasAccessible(canvas, "Current finite-pair crossplot");
  assert.equal(attributes.get("role"), "img");
  assert.equal(attributes.get("aria-label"), "Current finite-pair crossplot");
  assert.equal(canvas.tabIndex, 0);

  const view = { current: null };
  let redraws = 0;
  let propertiesRoutes = 0;
  let exportRoutes = 0;
  const accessibility = attachKeyboardPanZoom({
    canvas,
    getPlot: () => ({
      x: { min: 0, max: 10, log: false },
      y: { min: 100, max: 200, log: false },
    }),
    view,
    redraw: () => {
      redraws += 1;
    },
    getLabel: () => "Current finite-pair crossplot",
    openProperties: () => {
      propertiesRoutes += 1;
    },
    focusExport: () => {
      exportRoutes += 1;
    },
  });
  accessibility.refresh();
  let prevented = false;
  listeners.get("keydown")({
    key: "ArrowRight",
    shiftKey: false,
    preventDefault: () => {
      prevented = true;
    },
  });

  assert.deepEqual(view.current, { xMin: 0.8, xMax: 10.8, yMin: 100, yMax: 200 });
  assert.equal(redraws, 1);
  assert.equal(prevented, true);
  assert.equal(attributes.get("aria-label"), "Current finite-pair crossplot");
  assert.match(attributes.get("aria-keyshortcuts"), /ArrowLeft.*Home.*P.*E/u);
  listeners.get("keydown")({ key: "p", shiftKey: false, preventDefault() {} });
  listeners.get("keydown")({ key: "E", shiftKey: false, preventDefault() {} });
  assert.equal(propertiesRoutes, 1, "P reaches Properties without a pointer");
  assert.equal(exportRoutes, 1, "E reaches export without a pointer");
  accessibility.dispose();
  assert.equal(listeners.has("keydown"), false);

  const panelContracts = new Map([
    ["histogramPanel.ts", "attachKeyboardPanZoom"],
    ["crossplotPanel.ts", "attachKeyboardPanZoom"],
    ["pickettPanel.ts", "attachKeyboardPanZoom"],
    ["correlationPanel.ts", "attachAccessiblePlotKeyboard"],
    ["vegaPanel.ts", "attachAccessiblePlotKeyboard"],
  ]);
  for (const [file, helper] of panelContracts) {
    const source = await readFile(new URL(`../src/ui/${file}`, import.meta.url), "utf8");
    assert.match(source, new RegExp(`${helper}\\(`), `${file} must use the governed keyboard contract`);
    assert.match(source, /getLabel:/u, `${file} must refresh a current accessible label`);
    if (helper === "attachAccessiblePlotKeyboard") {
      assert.match(source, /changeView:/u, `${file} must route the keyboard command into its real viewport`);
    }
    assert.match(source, /openProperties:/u, `${file} must expose a non-pointer Properties route`);
    assert.match(source, /focusExport:/u, `${file} must expose a non-pointer export route`);
    assert.match(source, /\.dispose\(\)/u, `${file} must remove the accessibility handler on close or replacement`);
  }
  const correlation = await readFile(new URL("../src/ui/correlationPanel.ts", import.meta.url), "utf8");
  assert.match(correlation, /viewTop \+= command\.direction \* span/u);
  assert.match(correlation, /zoomAtCenter\(command\.direction === "in"/u);
  const vega = await readFile(new URL("../src/ui/vegaPanel.ts", import.meta.url), "utf8");
  assert.match(vega, /domains\[command\.axis\] = \[domain\[0\] \+ delta, domain\[1\] \+ delta\]/u);
  assert.match(vega, /void repaint\(domains\)/u);
  const styles = await readFile(new URL("../src/styles.css", import.meta.url), "utf8");
  assert.match(styles, /\.plot-canvas:focus-visible,\s*\.vega-chart-host canvas:focus-visible/u);
});

test("an_uninterpreted_pay_summary_renders_absent_values_while_a_real_zero_net_zone_renders_zero", async () => {
  // CORRECTNESS — SB-CORE-002 / SB-CORE-T05 cites the R4 reporting contract in
  // 04_CORE_REQUIREMENTS.md: n_classified=0 is absent interpretation, while a classified
  // zero is a real result. Both rows are required so substituting either for both cannot pass.
  const { renderPaySummaryTable } = await load("/src/ui/summaryDialog.ts");
  const host = document.createElement("div");
  const base = {
    well_id: "reporting-surface",
    zone: "WHOLE",
    flag: "PAY",
    top: 1000,
    bottom: 1001,
    gross: 1,
    net: 0,
    ntg: 0,
    avg_vsh: 0.8,
    avg_phie: 0.05,
    avg_swe: 1,
    hpv: 0,
    perm_cutoff_no_data: false,
  };
  renderPaySummaryTable(host, [
    { ...base, well_name: "UNINTERPRETED_INTERVAL", n_classified: 0 },
    { ...base, well_name: "CLASSIFIED_ZERO_NET", n_classified: 2, avg_vsh: 0.8, avg_phie: 0.05, avg_swe: 1 },
  ]);

  const table = host.children[0].children[0];
  const tbody = table.children[0];
  const [absentRow, zeroRow] = tbody.children;
  assert.equal(absentRow.classList.contains("row-uninterpreted"), true);
  assert.equal((absentRow.innerHTML.match(/<td>—<\/td>/g) ?? []).length, 3, "Net, N/G and HPV must be absent");
  assert.equal(zeroRow.classList.contains("row-uninterpreted"), false);
  assert.match(zeroRow.innerHTML, /<td>0\.0<\/td>/, "classified zero Net must render numerically");
  assert.match(zeroRow.innerHTML, /<td>0\.00<\/td>/, "classified zero N/G and HPV must render numerically");
  assert.match(host.children[1].textContent, /1 of 2 row\(s\).*no sample could be classified/);
});

test("the_pay_summary_table_heads_and_converts_its_thicknesses_together_and_leaves_the_ratios_alone", async () => {
  // CORRECTNESS — SB-ENV-057. The other place these numbers are read, and the one where the
  // stale label was quietest: only HPV carried a unit at all, and it said metres over whatever
  // the project stored, while Top through Net said nothing. Heading and value are asserted
  // together because either alone still misreports — the same rule the Field Dashboard's CSV
  // follows. HPV converts with the thicknesses because it is one; N/G and the volume-fraction
  // averages are dimensionless and must come through untouched.
  const { appState } = await load("/src/state.ts");
  const { M_PER_FT } = await load("/src/units.ts");
  const { renderPaySummaryTable } = await load("/src/ui/summaryDialog.ts");
  const project = appState.projectDepthUnit.get();
  const display = appState.displayDepthUnit.get();
  const row = {
    well_id: "w1",
    well_name: "SANDI-1",
    zone: "A",
    flag: "PAY",
    top: 1000,
    bottom: 1050,
    gross: 50,
    net: 25,
    ntg: 0.5,
    avg_vsh: 0.3,
    avg_phie: 0.18,
    avg_swe: 0.4,
    hpv: 12.5,
    n_classified: 100,
    perm_cutoff_no_data: false,
  };

  try {
    appState.projectDepthUnit.set("FT");
    appState.displayDepthUnit.set("FT");
    const asStored = document.createElement("div");
    renderPaySummaryTable(asStored, [row]);
    const storedHead = asStored.children[0].children[0].innerHTML;
    assert.match(storedHead, /<th>Net \(ft\)<\/th>/);
    assert.match(storedHead, /<th>HPV \(ft\)<\/th>/);
    assert.doesNotMatch(storedHead, /\(m\)/);
    const storedBody = asStored.children[0].children[0].children[0].children[0].innerHTML;
    assert.match(storedBody, /<td>25\.0<\/td>/, "a foot project read in feet converts nothing");
    assert.match(storedBody, /<td>12\.50<\/td>/);

    appState.displayDepthUnit.set("M");
    const asShown = document.createElement("div");
    renderPaySummaryTable(asShown, [row]);
    const shownHead = asShown.children[0].children[0].innerHTML;
    assert.match(shownHead, /<th>HPV \(m\)<\/th>/, "the heading moves with the values");
    assert.doesNotMatch(shownHead, /\(ft\)/);
    const shownBody = asShown.children[0].children[0].children[0].children[0].innerHTML;
    assert.match(shownBody, new RegExp(`<td>${(25 * M_PER_FT).toFixed(1)}</td>`));
    assert.match(shownBody, new RegExp(`<td>${(12.5 * M_PER_FT).toFixed(2)}</td>`));
    assert.match(shownBody, /<td>0\.50<\/td>/, "N/G is a ratio and does not convert");
    assert.match(shownBody, /<td>0\.180<\/td>/, "a volume fraction does not convert");
  } finally {
    appState.projectDepthUnit.set(project);
    appState.displayDepthUnit.set(display);
  }
});

test("a_partial_ml_run_reports_the_written_count_and_an_all_failed_run_writes_no_success_history", async () => {
  // CORRECTNESS — SB-CORE-002 / SB-CORE-T06 cites R18 in 04_CORE_REQUIREMENTS.md:
  // visible status and persistent History count successful well outcomes, never requested scope.
  const { reportMlWriteOutcome } = await load("/src/ui/reportingHonesty.ts");
  const { clearProcessLog, getProcessLog } = await load("/src/processLog.ts");
  const statusLine = document.createElement("div");
  let globalStatus = "";
  clearProcessLog();
  reportMlWriteOutcome({
    statusLine,
    setStatus: (text) => {
      globalStatus = text;
    },
    algorithmLabel: "Regression",
    outputs: ["PREDICTED_CURVE"],
    wells: [
      { well_id: "finite-input", rows_predicted: 2, error: null },
      { well_id: "missing-input", rows_predicted: 0, error: "no usable samples" },
    ],
    fallbackTotal: 2,
    elapsedMs: 12,
  });
  assert.match(statusLine.textContent, /1 well\(s\) need attention/);
  assert.match(globalStatus, /wrote PREDICTED_CURVE to 1\/2 well\(s\)/);
  assert.equal(getProcessLog().length, 1);
  assert.match(getProcessLog()[0].detail, /1\/2 well\(s\)/);

  clearProcessLog();
  reportMlWriteOutcome({
    statusLine,
    setStatus: (text) => {
      globalStatus = text;
    },
    algorithmLabel: "Regression",
    outputs: ["PREDICTED_CURVE"],
    wells: [
      { well_id: "missing-a", rows_predicted: 0, error: "no usable samples" },
      { well_id: "missing-b", rows_predicted: 0, error: "no usable samples" },
    ],
    fallbackTotal: 2,
    elapsedMs: 13,
  });
  assert.match(statusLine.textContent, /2 well\(s\) need attention/);
  assert.match(globalStatus, /wrote PREDICTED_CURVE to 0\/2 well\(s\)/);
  assert.equal(getProcessLog().length, 0, "an all-failed run must not become a success-history entry");
});

test("a_stats_only_dashboard_run_says_no_flag_curves_were_written", async () => {
  // CORRECTNESS — SB-CORE-002 / SB-CORE-T08 cites R19 in 04_CORE_REQUIREMENTS.md:
  // the stats-only path must deny a write and name the separate action that persists flags.
  const { reportDashboardCompletion } = await load("/src/ui/reportingHonesty.ts");
  const status = document.createElement("div");
  reportDashboardCompletion(status, 3, 9, 3);
  assert.match(status.textContent, /Stats only — no FLAG curves written/);
  assert.match(status.textContent, /run Cutoffs & Summary to persist flags/);
  assert.doesNotMatch(status.textContent, /\. FLAG curves written\./);
});

/** Every hard-coded depth-unit label left in the frontend, each classified. A row is a claim
 *  that the literal is CORRECT as written; the sweep below refuses any occurrence that is not
 *  on this list, and any row here that no longer exists.
 *
 *  - `unit-picker` — the control whose whole job is choosing between metres and feet.
 *  - `map-coordinate` — a UTM easting or northing. Metres because the PROJECTION is, which has
 *    nothing to do with which unit this project's depths are logged in. These must never be
 *    swept along with the depth family.
 *
 *  There is deliberately no third category. Every label over a depth, a thickness or a
 *  hydrocarbon pore thickness now resolves from the project, and each was converted in the same
 *  change that relabelled it — a converted value under a stale heading and a stale value under a
 *  converted heading are the same lie.
 */
const HARD_CODED_DEPTH_UNIT_LABELS = [
  // `buildDepthUnitSelect` is the ONE depth-unit picker (core wizard, Import Deviation, Import
  // SCAL). Three copies of these labels would be three places for this classification to drift,
  // so the helper is where they live and this list stays one file long.
  ["src/ui/followCore.ts", "Metres (m)", "unit-picker"],
  ["src/ui/followCore.ts", "Feet (ft)", "unit-picker"],
  ["src/ui/ribbon.ts", "easting (m)", "map-coordinate"],
  ["src/ui/ribbon.ts", "northing (m)", "map-coordinate"],
];

test("every_hard_coded_depth_unit_label_left_in_the_frontend_is_one_somebody_classified", async () => {
  // CORRECTNESS — SB-ENV-057. A depth a user TYPES is labelled in the project's stored unit
  // (it reaches the backend unconverted); a depth a user READS is labelled in the display unit.
  // Neither can be a literal, because the project decides. This sweep is the standing guard: a
  // new dialog that hard-codes a metre label fails here instead of shipping a foot project a
  // form that asks for metres. Rows are matched as (file, literal) pairs, so moving a line is
  // free and changing what it claims is not.
  const files = [];
  const walk = async (dir) => {
    const { readdir } = await import("node:fs/promises");
    for (const entry of await readdir(dir, { withFileTypes: true })) {
      const full = `${dir}/${entry.name}`;
      if (entry.isDirectory()) await walk(full);
      else if (entry.name.endsWith(".ts")) files.push(full);
    }
  };
  await walk("src");

  const found = [];
  for (const file of files) {
    const text = await readFile(file, "utf8");
    for (const raw of text.split(/\r?\n/)) {
      const trimmed = raw.trim();
      // Prose about the rule is not the rule being broken.
      if (trimmed.startsWith("//") || trimmed.startsWith("*") || trimmed.startsWith("/*")) continue;
      for (const pattern of [
        /"([^"\n]*(?:^|\s)\((?:m|ft)\)[^"\n]*)"/g,
        /`([^`\n]*(?:^|\s)\((?:m|ft)\)[^`\n]*)`/g,
      ]) {
        let match;
        while ((match = pattern.exec(raw))) found.push(JSON.stringify([file, match[1]]));
      }
    }
  }

  const classified = new Set(HARD_CODED_DEPTH_UNIT_LABELS.map(([f, l]) => JSON.stringify([f, l])));
  const unclassified = [...new Set(found)].filter((row) => !classified.has(row));
  assert.deepEqual(
    unclassified.map((row) => JSON.parse(row)),
    [],
    "a hard-coded depth-unit label must be resolved from the project, or classified as a unit picker, a map coordinate, or a display label still awaiting its conversion",
  );

  const present = new Set(found);
  const stale = HARD_CODED_DEPTH_UNIT_LABELS.filter(([f, l]) => !present.has(JSON.stringify([f, l])));
  assert.deepEqual(
    stale.map(([f, l]) => [f, l]),
    [],
    "a classified row that no longer exists must be deleted, so the list keeps meaning what it says",
  );
});

test("a_project_native_parameter_is_labelled_in_the_stored_unit_and_never_follows_the_view_preference", async () => {
  // CORRECTNESS — SB-ENV-057. A module argument declared with the project-native depth token
  // has no fixed unit: the number the user types goes to the backend unconverted and is
  // differenced against the stored depth grid. So its label must name the STORED unit — and
  // deliberately NOT the display unit, which is the opposite choice from a read-only panel
  // like the Field Dashboard, and for the opposite reason: there the number is leaving, here
  // it is arriving. Labelling a free-water level with a view preference would invite exactly
  // the mis-entry the token exists to prevent. Every genuinely fixed unit — including the
  // metres a module converts for itself — must pass through untouched.
  const { appState } = await load("/src/state.ts");
  const { argumentUnitLabel, PROJECT_DEPTH_UNIT_TOKEN } = await load("/src/depthUnitPref.ts");
  const project = appState.projectDepthUnit.get();
  const display = appState.displayDepthUnit.get();

  try {
    appState.projectDepthUnit.set("FT");
    appState.displayDepthUnit.set("FT");
    assert.equal(argumentUnitLabel(PROJECT_DEPTH_UNIT_TOKEN), "ft");

    // The user switches the VIEW to metres. The stored grid has not moved, so neither does
    // the label on an input whose value is compared against that grid.
    appState.displayDepthUnit.set("M");
    assert.equal(
      argumentUnitLabel(PROJECT_DEPTH_UNIT_TOKEN),
      "ft",
      "an input label follows the stored unit, never the view preference",
    );

    appState.projectDepthUnit.set("M");
    assert.equal(argumentUnitLabel(PROJECT_DEPTH_UNIT_TOKEN), "m");

    // Fixed units are untouched, the converted metres among them.
    for (const fixed of ["m", "ft", "g/cc", "v/v", "mD", "dyn/cm", "degC"]) {
      assert.equal(argumentUnitLabel(fixed), fixed);
    }
    assert.equal(argumentUnitLabel(""), "");
    assert.equal(argumentUnitLabel(null), "");
  } finally {
    appState.projectDepthUnit.set(project);
    appState.displayDepthUnit.set(display);
  }
});

test("a_dashboard_csv_carries_lengths_and_a_heading_in_one_resolved_unit_and_leaves_the_dimensionless_columns_alone", async () => {
  // CORRECTNESS — the Field Dashboard's CSV is a client deliverable. It printed a
  // hard-coded "(m)" over values the backend returns in the PROJECT's stored unit, so a
  // foot-declared project exported a header claiming metres above columns of feet: wrong by
  // 3.28084x with every number plausible. The two halves are pinned separately because
  // either alone still ships a wrong file — a converted value under a stale heading is the
  // same lie as a stale value under a converted heading. HPV rides with the lengths because
  // it is a hydrocarbon pore THICKNESS; N/G and the volume-fraction averages are
  // dimensionless and must survive the conversion untouched.
  const { appState } = await load("/src/state.ts");
  const { M_PER_FT } = await load("/src/units.ts");
  const { buildDashboardCsv } = await load("/src/ui/dashboardPanel.ts");
  const project = appState.projectDepthUnit.get();
  const display = appState.displayDepthUnit.get();

  const row = {
    well_id: "w1",
    well_name: "SANDI-1",
    zone: "A",
    flag: "PAY",
    top: 1000,
    bottom: 1050,
    gross: 50,
    net: 25,
    not_net: 20,
    unknown: 5,
    ntg_known: 0.55,
    residual_absorbed: 0,
    frame: "MD",
    weights_source: "MD",
    unfiltered: [],
    ntg: 0.5,
    avg_vsh: 0.3,
    avg_phie: 0.18,
    avg_swe: 0.4,
    hpv: 12.5,
    n_classified: 100,
    perm_cutoff_no_data: false,
    quicklook_phie_excluded: false,
  };
  const cell = (csv, label) => {
    const [head, data] = csv.split("\r\n");
    const at = head.split(",").indexOf(label);
    assert.ok(at >= 0, `no column headed ${label} in: ${head}`);
    return data.split(",")[at];
  };

  try {
    // A foot project read in feet: nothing to convert, and the heading says so.
    appState.projectDepthUnit.set("FT");
    appState.displayDepthUnit.set("FT");
    const asStored = buildDashboardCsv([row]);
    assert.match(asStored.split("\r\n")[0], /HPV \(ft\)/, "the heading follows the displayed unit");
    assert.equal(cell(asStored, "Net (ft)"), "25");
    assert.equal(cell(asStored, "HPV (ft)"), "12.5");

    // The same foot project read in metres: the lengths convert, the heading moves with them,
    // and the dimensionless columns do not move at all.
    appState.displayDepthUnit.set("M");
    const asDisplayed = buildDashboardCsv([row]);
    assert.match(asDisplayed.split("\r\n")[0], /HPV \(m\)/);
    assert.doesNotMatch(asDisplayed.split("\r\n")[0], /\(ft\)/);
    assert.equal(Number(cell(asDisplayed, "HPV (m)")), 12.5 * M_PER_FT);
    assert.equal(Number(cell(asDisplayed, "Net (m)")), 25 * M_PER_FT);
    assert.equal(cell(asDisplayed, "N/G"), "0.5", "a ratio is not a length");
    assert.equal(cell(asDisplayed, "Avg PHIE"), "0.18", "a volume fraction is not a length");

    // A metre project stays byte-identical to what it always exported.
    appState.projectDepthUnit.set("M");
    const metric = buildDashboardCsv([row]);
    assert.match(metric.split("\r\n")[0], /HPV \(m\)/);
    assert.equal(cell(metric, "HPV (m)"), "12.5");
    assert.equal(cell(metric, "Top (m)"), "1000");
  } finally {
    appState.projectDepthUnit.set(project);
    appState.displayDepthUnit.set(display);
  }
});

test("a_training_well_that_contributes_no_samples_is_warned_in_the_rendered_ml_result", async () => {
  // CORRECTNESS — SB-CORE-002 / SB-CORE-T09 cites R21 in 04_CORE_REQUIREMENTS.md:
  // a zero-contributor advisory is a rendered warning, while a clean result renders none.
  const { renderResults } = await load("/src/ui/mlDialog.ts");
  const result = {
    outputs: ["PREDICTED_CURVE"],
    metrics: null,
    wells: [],
    notes: [
      "1 of 2 training well(s) contributed no usable samples; the model was fit on remaining 1",
    ],
    model_id: null,
    model_name: null,
    split: null,
    error: null,
  };
  const warned = document.createElement("div");
  renderResults(warned, result);
  assert.equal(warned.children[0].className, "mc-note mc-note-err");
  assert.match(warned.children[0].textContent, /1 of 2 training well\(s\) contributed no usable samples/);
  assert.match(warned.children[0].textContent, /model was fit on remaining 1/);

  const clean = document.createElement("div");
  renderResults(clean, { ...result, notes: [] });
  assert.equal(clean.children.some((child) => child.classList.contains("mc-note-err")), false);
});

test("the_live_despike_ceiling_names_every_estimator_branch_and_what_the_percentage_means", async () => {
  // CORRECTNESS — SB-ENV-031 presentation half. docs/PRD_v2/20_envcorr-qc.md §4.4 and
  // §6 T40/T69 require 33.33 % for the zero-MAD fallback at k=3, 50.00 % for true MAD,
  // and the explicit masking meaning. The percentages arrive from the Rust estimator preview;
  // this test pins that the dialog does not collapse two actual branches into one number.
  const { renderDespikeContaminationPreview } = await load("/src/ui/moduleDialog.ts");
  const host = document.createElement("div");
  renderDespikeContaminationPreview(
    host,
    {
      branches: [
        { estimator: "TRUE_MAD", ceiling_pct: 50, sample_count: 11 },
        { estimator: "MEAN_DEVIATION_FALLBACK", ceiling_pct: 100 / 3, sample_count: 7 },
      ],
      evaluated_wells: 2,
      unavailable_well_ids: ["missing"],
      issues: [],
    },
    (wellId) => (wellId === "missing" ? "Unavailable curve" : wellId),
  );

  assert.match(host.textContent, /True MAD: 50\.00%/);
  assert.match(host.textContent, /Mean-deviation fallback \(zero MAD\): 33\.33%/);
  assert.match(
    host.textContent,
    /Above this fraction of contaminated samples in a window, spikes mask each other and are not detected\./,
  );
  assert.match(host.textContent, /Computed from the selected curve and current window in 2 wells\./);
  assert.match(host.textContent, /Curve unavailable after the current mask: Unavailable curve\./);
});

test("a_missing_required_well_input_is_marked_beside_its_sourced_condition_before_the_run", async () => {
  // CORRECTNESS — SB-ENV-008 / SB-ENV-T14. docs/PRD_v2/20_envcorr-qc.md section 4.1
  // and section 6.1 T14 require the dialog to show the declared condition and source beside
  // its field, and to mark an absent required well input before launch. The two physical-state
  // fixtures below pin both sides; neither number is a petrophysical value or product default.
  const {
    renderValidityConditions,
    validityConditionViews,
  } = await load("/src/ui/moduleDialog.ts");
  const condition = {
    kind: "required_where_finite",
    id: "gr_hole_corr.caliper_coverage",
    statement: "Caliper is required at every finite GR sample.",
    source: "docs/PRD_v2/20_envcorr-qc.md SB-ENV-006 and section 6.2 T11/T12",
    input: "GR",
  };
  const logArg = (name, selected, validityConditions = []) => ({
    name,
    desc: `${name} input`,
    unit: "",
    kind: "log_in",
    default: selected,
    default_source: "",
    choices: [],
    validity_conditions: validityConditions,
    min: null,
    max: null,
    required: true,
  });
  const spec = {
    name: "gr_hole_corr",
    title: "GR environmental correction",
    category: "Condition",
    doc: "",
    args: [logArg("GR", "GR"), logArg("CALI", "CALI", [condition])],
  };
  const selected = { GR: "GR", CALI: "CALI" };
  const missing = validityConditionViews(
    spec.args[1],
    spec,
    selected,
    [
      { well_id: "CALIPER_PRESENT", available_arguments: ["GR", "CALI"], error: null },
      { well_id: "CALIPER_ABSENT", available_arguments: ["GR"], error: null },
    ],
    (id) => id,
  );
  const missingHost = document.createElement("div");
  renderValidityConditions(missingHost, missing);
  assert.match(missingHost.textContent, /gr_hole_corr\.caliper_coverage/);
  assert.match(missingHost.textContent, /Caliper is required at every finite GR sample/);
  assert.match(missingHost.textContent, /Source: docs\/PRD_v2\/20_envcorr-qc\.md/);
  assert.match(missingHost.textContent, /Cannot evaluate before run/);
  assert.match(missingHost.textContent, /CALI/);
  assert.match(missingHost.textContent, /CALIPER_ABSENT/);

  const available = validityConditionViews(
    spec.args[1],
    spec,
    selected,
    [{ well_id: "CALIPER_PRESENT", available_arguments: ["GR", "CALI"], error: null }],
    (id) => id,
  );
  const availableHost = document.createElement("div");
  renderValidityConditions(availableHost, available);
  assert.match(availableHost.textContent, /Inputs available before run/);
  assert.doesNotMatch(availableHost.textContent, /Cannot evaluate before run/);

  const source = await readFile(new URL("../src/ui/moduleDialog.ts", import.meta.url), "utf8");
  assert.match(source, /moduleInputAvailability\(/u, "the pane must query scoped runner input availability");
  assert.match(source, /renderValidityConditions\(/u, "the query result must reach the visible field-adjacent surface");
});

test("source_bearing_picking_guidance_is_rendered_beside_the_parameter_without_becoming_its_value", async () => {
  // CORRECTNESS — SB-CLY-042 and docs/PRD_v2/10_clay-volume.md sections 3.5 F17,
  // 4.3 and 5. The literal advice/source are chapter fixtures; the empty default is the
  // independently specified distinction between a picking convention and a numeric endpoint.
  const { argumentHint } = await load("/src/ui/moduleDialog.ts");
  const arg = {
    name: "GR_MA",
    desc: "Gamma ray matrix (clean)",
    unit: "gapi",
    kind: "param",
    default: "",
    default_source: "ABSENT",
    choices: [],
    guidance: [{
      text: "Pool comparable rock, pre-clip the distribution, then select the documented percentile convention.",
      source: "docs/PRD_v2/10_clay-volume.md section 3.5 F17",
    }],
    min: 0,
    max: 200,
    required: true,
  };

  const hint = argumentHint(arg);
  assert.match(hint, /Guidance: Pool comparable rock, pre-clip the distribution/);
  assert.match(hint, /Source: docs\/PRD_v2\/10_clay-volume\.md section 3\.5 F17/);
  assert.match(hint, /Default: ABSENT/);
  assert.equal(arg.default, "", "rendering advice must never populate the numeric value slot");

  const withoutGuidance = argumentHint({ ...arg, guidance: [] });
  assert.doesNotMatch(withoutGuidance, /Pool comparable rock/);
  assert.match(withoutGuidance, /Default: ABSENT/, "absence stays explicit even with no advice");
});

test("a_converted_clay_default_shows_its_artefact_unit_named_conversion_and_canonical_value", async () => {
  // CORRECTNESS — SB-CLY-054 / SB-CLY-T42. Chapter 10 section 6 gives the exact
  // 1000 k/m3 -> 1 g/cc instance through the cited Geolog RHO_FL default and requires the
  // artefact unit plus named conversion to remain visible; the fixture is not current UI text.
  const { argumentHint } = await load("/src/ui/moduleDialog.ts");
  const arg = {
    name: "RHO_FL",
    desc: "Fluid density",
    unit: "g/cc",
    kind: "param",
    default: "1",
    default_source: "Geolog vsh_dn.info RHO_FL DEFAULT 1000 k/m3",
    default_unit_custody: {
      artefact_value: 1000,
      artefact_unit: "k/m3",
      canonical_value: 1,
      canonical_unit: "g/cc",
      conversion: {
        identity: "curve-units-v2:kg/m3->g/cc",
        from_unit: "kg/m3",
        to_unit: "g/cc",
        factor: 0.001,
        offset: 0,
        derivation: "1 g/cc = 1000 kg/m3; kg/m3 -> g/cc divides by 1000",
      },
    },
    choices: [],
    min: 0.5,
    max: 1.5,
    required: true,
  };

  const hint = argumentHint(arg);
  assert.match(hint, /Artefact value: 1000 k\/m3/);
  assert.match(hint, /Canonical value: 1 g\/cc/);
  assert.match(hint, /Named conversion: curve-units-v2:kg\/m3->g\/cc/);
  assert.match(hint, /1 g\/cc = 1000 kg\/m3/);
  assert.match(hint, /Default source: Geolog vsh_dn\.info RHO_FL DEFAULT 1000 k\/m3/);
  assert.equal(arg.default, "1", "rendering custody must never rewrite the effective value");
});

test("a_disputed_parameter_stays_empty_beside_every_source_and_failed_evidence_loading_stays_visible", async () => {
  // CORRECTNESS — SB-CLY-050 requires every held position and source at the point of entry,
  // with no selected value. These unequal source rows are copied from SB-CLY-T18 in
  // docs/PRD_v2/10_clay-volume.md; the failure branch is the requirement's no-silent-selection
  // rule applied when the evidence cannot be loaded.
  const { withParamSources, buildParamSources } = await load("/src/ui/paramSources.ts");
  const input = document.createElement("input");
  input.value = "";
  const rows = [
    {
      product: "Techlog documentation",
      value: "2.40",
      note: "documented shale density",
      source: "Techlog petrophysics-vsh-from-neutrondensity.html",
      tier: "T1-prime",
    },
    {
      product: "Techlog template",
      value: "2.45",
      note: "shipped template shale density",
      source: "Techlog C2_method_defaults.json RHOB_shale",
      tier: "T3",
    },
  ];

  const stack = withParamSources(input, "shale_density", async () => rows);
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.equal(input.value, "", "rendering evidence must not choose or average a value");
  const panel = stack.children[1];
  assert.equal(panel.hidden, false);
  assert.match(panel.children[0].textContent, /Shipped values elsewhere \(2\)/);
  assert.equal(panel.children[1].hidden, true, "the evidence starts collapsed beside the input");
  panel.children[0].click();
  assert.equal(panel.children[1].hidden, false);
  assert.match(panel.children[1].textContent, /2\.40Techlog documentation/);
  assert.match(panel.children[1].textContent, /T1-prime · Techlog petrophysics-vsh-from-neutrondensity\.html/);
  assert.match(panel.children[1].textContent, /2\.45Techlog template/);
  assert.match(panel.children[1].textContent, /T3 · Techlog C2_method_defaults\.json RHOB_shale/);

  const unavailable = buildParamSources("shale_density", async () => {
    throw new Error("synthetic source registry outage");
  });
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.equal(unavailable.hidden, false);
  assert.match(unavailable.textContent, /Source comparison unavailable/);
  assert.match(unavailable.textContent, /not thereby adjudicated/);
});

// A module pane shows fields, not notes (Jauhar, 2026-12-31). What other products ship, where a
// default comes from, and a declared condition that needs nothing from the user are built as
// before and kept OFF the pane until Sources is turned on. A condition the selected wells cannot
// meet is a warning, not a note, and stays on the pane either way.
test("a_pane_keeps_source_notes_off_its_face_until_sources_is_on_and_a_condition_the_wells_cannot_meet_stays", async () => {
  const css = (await readFile(new URL("../src/styles.css", import.meta.url), "utf8")).replace(/\/\*[\s\S]*?\*\//g, "").replace(/\r/g, "");
  const rule = css.match(/((?::root:not\(\[data-show-sources\]\) [^,{]+,?\s*)+)\{\s*display: none;\s*\}/);
  assert.ok(rule, "one rule keeps the notes off the pane while Sources is off");
  const off = rule[1].split(",").map((selector) => selector.trim().replace(":root:not([data-show-sources]) ", ""));
  // Side one: every kind of note is off the pane.
  for (const cls of [".param-sources", ".module-custody-note", ".module-validity-evaluable", ".module-validity-inactive", ".module-validity-checking", ".module-validity-id", ".module-validity-source"]) {
    assert.ok(off.includes(cls), `${cls} must be off the pane while Sources is off`);
  }
  // Side two: a rule that hid every card would pass side one, and would hide the warning too.
  for (const cls of [".module-validity-un_evaluable", ".module-validity-check_failed", ".module-validity-item", ".module-validity-condition", ".module-validity-status"]) {
    assert.ok(!off.includes(cls), `${cls} is a warning or part of one and must stay on the pane`);
  }

  // The switch: off on a machine that never chose, kept once chosen, and it marks the document.
  const keepStorage = globalThis.localStorage;
  const keepRoot = document.documentElement;
  const keepDispatch = window.dispatchEvent;
  const stored = new Map();
  const marks = new Set();
  let fired = 0;
  globalThis.localStorage = { getItem: (k) => (stored.has(k) ? stored.get(k) : null), setItem: (k, v) => stored.set(k, v) };
  document.documentElement = { toggleAttribute: (name, on) => (on ? marks.add(name) : marks.delete(name)) };
  window.dispatchEvent = () => { fired += 1; };
  try {
    const { sourcesShown, setSourcesShown, applySourcesShown } = await load("/src/ui/paramSources.ts");
    assert.equal(sourcesShown(), false, "nothing chosen: the notes are off");
    applySourcesShown();
    assert.ok(!marks.has("data-show-sources"));
    setSourcesShown(true);
    assert.equal(sourcesShown(), true);
    assert.ok(marks.has("data-show-sources"), "turning it on marks the document, which is what the stylesheet reads");
    assert.equal(fired, 1, "every open pane is told, so its button agrees");
    setSourcesShown(false);
    assert.ok(!marks.has("data-show-sources"));
  } finally {
    globalThis.localStorage = keepStorage;
    document.documentElement = keepRoot;
    window.dispatchEvent = keepDispatch;
  }

  // What sits under a field while Sources is on: everything the full hint says beyond the field's
  // own description, without the conditions, which have cards of their own.
  const { custodyNote, argumentHint, renderValidityConditions } = await load("/src/ui/moduleDialog.ts");
  const arg = {
    name: "RHO_FL",
    desc: "Fluid density",
    unit: "g/cc",
    kind: "param",
    default: "1",
    default_source: "a named source",
    choices: [],
    validity_conditions: [{ kind: "numeric_range", id: "x.range", statement: "Inside the range.", source: "a named source" }],
    min: 0.5,
    max: 1.5,
    required: true,
  };
  const note = custodyNote(arg);
  assert.match(note, /Default source: a named source/);
  assert.doesNotMatch(note, /Fluid density/, "the description is the label's tooltip, not the note");
  assert.doesNotMatch(note, /x\.range/, "a condition has its card and is not said twice");
  assert.match(argumentHint(arg), /Condition x\.range/, "the full hint still carries the condition");

  // A card keeps its id and source in elements of their own, so the stylesheet can leave the
  // statement and the warning on the pane without them.
  const host = document.createElement("div");
  renderValidityConditions(host, [{ id: "x.range", statement: "Inside the range.", source: "a named source", state: "un_evaluable", status: "Cannot evaluate before run." }]);
  const card = host.children[0];
  assert.match(card.className, /module-validity-un_evaluable/);
  assert.equal(card.children[0].children[0].className, "module-validity-id");
  assert.equal(card.children[0].children[1].textContent, "Inside the range.");
  assert.equal(card.children[1].className, "module-validity-source");

  // The label's tooltip is the plain description in every field row of the pane.
  const source = await readFile(new URL("../src/ui/moduleDialog.ts", import.meta.url), "utf8");
  assert.doesNotMatch(source, /formRow\([^\n]*argumentHint\(/u, "a field row must not put the source notes in a tooltip");
  assert.equal((source.match(/formRow\([^\n]*withVisibleValidity\([^\n]*arg\.desc\)/gu) ?? []).length, 4);
});

test("the_lorenz_capacity_totals_follow_the_projects_depth_unit_while_the_coefficient_stays_unit_free", async () => {
  // CORRECTNESS - Codex whole-repo P1. Two different kinds of number share one headline and only
  // the capacity totals are lengths. k is in mD and phi is v/v, so each of Sigma-k-h and
  // Sigma-phi-h carries exactly one factor of depth; the coefficient is built from cumulative
  // FRACTIONS of those same sums, so a uniform depth factor cancels out of it exactly. The
  // fixture is the finding's own scenario: a 100 ft interval at 1 mD and phi 0.20, which the
  // backend returns as total_kh 100 and total_phih 20 in the project's own unit.
  const { lorenzHeadline } = await load("/src/ui/lorenzDialog.ts");
  const res = { lorenz_coefficient: 0.42, total_kh: 100, total_phih: 20 };

  // A metre project: nothing converts, and this is the control that says the fix did not move
  // the reading anyone already had.
  const metres = lorenzHeadline(res, "m", (v) => v);
  assert.match(metres, /100\.0 mD·m/);
  assert.match(metres, /20\.00 m/);

  // A foot project READ IN FEET: the numbers are unchanged and the LABEL is what must follow,
  // because these totals arrive in the project's own unit and are not being converted at all.
  const feet = lorenzHeadline(res, "ft", (v) => v);
  assert.match(feet, /100\.0 mD·ft/, "the totals are project-native, so feet must say ft");
  assert.match(feet, /20\.00 ft/);
  assert.doesNotMatch(feet, /mD·m/, "the hard-coded metre label is what this fixes");

  // A foot project read in METRES: now the numbers convert too, and both must move together -
  // 100 ft is 30.48 mD·m and 20 ft is 6.096 m, the finding's own arithmetic.
  const shown = (v) => v * 0.3048;
  const converted = lorenzHeadline(res, "m", shown);
  assert.match(converted, /30\.48 mD·m/);
  assert.match(converted, /6\.096 m/);

  // THE OTHER SIDE, and the one that matters most: the coefficient is unit-free and must be
  // byte-identical in all three. A fix that converted everything on the line would be a wrong
  // heterogeneity answer, which is the whole point of the plot.
  for (const line of [metres, feet, converted]) {
    assert.match(line, /Lorenz coefficient 0\.420 /, `coefficient must not convert: ${line}`);
  }
});

test("the_packed_ipc_envelope_decodes_to_the_columns_the_header_names_and_keeps_a_missing_sample_missing", async () => {
  // Codex whole-repository review, P2. `equations::pack_frame` writes a JSON header plus anonymous
  // f32 columns; `decodeFrame` is the reading half. The Rust side pins what is WRITTEN — this pins
  // what is READ, because a mistake in this offset arithmetic is silent: misaligned floats still
  // look like saturations, and nothing downstream can tell.
  const { decodeFrame } = await load("/src/ipc.ts");

  const header = JSON.stringify({ columns: ["depth", "ARCHIE"], n: 3 });
  const headerBytes = new TextEncoder().encode(header);
  const depth = [2000, 2000.5, 2001];
  // NaN is how rule 2 spells "missing"; an f32 column has no null, so it has to survive as NaN.
  // Values chosen exact in f32 — 0.4 is not, and would fail on the round trip for a reason that
  // has nothing to do with the envelope.
  const archie = [0.5, NaN, 0.75];
  const size = 4 + headerBytes.length + 4 + (4 + depth.length * 4) + (4 + archie.length * 4);
  const buf = new ArrayBuffer(size);
  const view = new DataView(buf);
  let off = 0;
  view.setUint32(off, headerBytes.length, true);
  off += 4;
  new Uint8Array(buf).set(headerBytes, off);
  off += headerBytes.length;
  view.setUint32(off, 2, true);
  off += 4;
  for (const column of [depth, archie]) {
    view.setUint32(off, column.length, true);
    off += 4;
    for (const v of column) {
      view.setFloat32(off, v, true);
      off += 4;
    }
  }
  assert.equal(off, size, "the fixture writes exactly the envelope it describes");

  const decoded = decodeFrame(buf);
  assert.deepEqual(decoded.header.columns, ["depth", "ARCHIE"], "the header round-trips");
  assert.equal(decoded.columns.length, 2, "one array per packed column");
  assert.ok(decoded.columns[0] instanceof Float32Array, "columns arrive as Float32Array, not JSON numbers");
  assert.deepEqual(Array.from(decoded.columns[0]), depth, "depth survives byte for byte");

  // The second column is the one that proves the offsets: it is only correct if the first
  // column's length prefix and payload were both consumed exactly.
  const values = decoded.columns[1];
  assert.equal(values[0], 0.5);
  assert.ok(Number.isNaN(values[1]), "a non-physical sample stays MISSING across the bridge");
  assert.equal(values[2], 0.75);

  // And pairing is BY NAME, the rule the callers follow.
  const byName = (name) => decoded.columns[decoded.header.columns.indexOf(name)];
  assert.equal(byName("ARCHIE")[0], 0.5, "a column is found by its name, never by its position");
});

test("a_curve_track_draws_its_point_series_as_points_over_the_curves", async () => {
  // The screen's half of the rule the print pins in composite.rs under the same name. A point
  // series is drawn in a point-data track with the display it asks for, and in a curve track as
  // points whatever it asks for; no other kind of track draws one.
  const { pointDisplayIn, trackDrawsPoints } = await load("/src/ui/plotCanvas.ts");
  assert.equal(pointDisplayIn("curves", "histogram"), "points", "over curves a histogram is points");
  assert.equal(pointDisplayIn(undefined, "box"), "points", "a track with no kind is a curve track");
  assert.equal(pointDisplayIn("curves", "text"), "points");
  assert.equal(pointDisplayIn("point_data", "histogram"), "histogram", "its own track keeps the display");
  assert.equal(pointDisplayIn("point_data", undefined), "points");
  assert.deepEqual(["curves", undefined, "point_data", "well_diagram", "array_log", "image"].map(trackDrawsPoints), [true, true, true, false, false, false]);
});

test("a_curve_is_placed_on_its_own_axis_when_it_names_one_and_on_the_tracks_when_it_does_not", async () => {
  // The screen's half of the rule the print pins in composite.rs under the same name.
  const { curveIsLog } = await load("/src/ui/plotCanvas.ts");
  assert.deepEqual(
    [
      curveIsLog("linear", undefined), curveIsLog("log", undefined),
      curveIsLog("linear", "log"), curveIsLog("log", "linear"),
      curveIsLog("linear", "semilog"), curveIsLog(undefined, undefined),
    ],
    [false, true, true, false, false, false],
    "its own axis when it names one, the track's when it does not, and an unknown word names none",
  );
  // The core overlay places plugs by the curve they are compared with, so it asks the same way.
  const panel = await readFile(new URL("../src/ui/logViewPanel.ts", import.meta.url), "utf8");
  assert.ok(panel.includes("curveIsLog(track.scale_type, curve.scale)"), "the core overlay reads the track's axis for a curve");
});

test("a_curve_line_is_the_standard_solid_line_unless_it_asks_for_a_thickness_or_a_dash", async () => {
  // Same numbers as layout.rs, which the print converts to millimetres.
  const { lineDashPx, lineWidthFactor } = await load("/src/ui/plotCanvas.ts");
  assert.deepEqual(
    [undefined, NaN, -3, 0, 100, 0.01, 2].map(lineWidthFactor),
    [1, 1, 1, 1, 8, 0.25, 2],
    "no thickness, or one that is not a usable number, is the standard line",
  );
  assert.equal(lineDashPx(undefined, 2), null, "no dash asked for is a solid line");
  assert.equal(lineDashPx("wavy", 1), null);
  assert.deepEqual(lineDashPx("dash", 2), [12, 8], "the dash lengthens with a thicker line");
  assert.deepEqual(lineDashPx("dash", 0.5), [6, 4], "and a thin line keeps the standard dash");
  assert.deepEqual(lineDashPx("dot", undefined), [1.5, 3]);

  // A styled line is one rectangle per segment. Every corner carries both ends of its segment,
  // and the running total that the dash is cut by carries on from one segment to the next -
  // here the vertical hold and then the sideways jump of a blocky curve.
  const { styledLineVertices } = await load("/src/LogCanvasRenderer.ts");
  const v = [...styledLineVertices([0, 100, 0, 101, 0, 101, 0.5, 101], 1.5)];
  assert.equal(v.length, 2 * 6 * 7, "six corners of seven numbers for each segment");
  assert.deepEqual(v.slice(0, 4), [0, 100, 0, 101], "a corner carries its whole segment");
  assert.deepEqual(v.filter((_, i) => i % 7 === 6), [0, 0, 0, 0, 0, 0, 0, 0, 0.5, 0, 0.5, 0.5], "the sideways run carries on");
  assert.deepEqual([...new Set(v.filter((_, i) => i % 7 === 5))].sort((a, b) => a - b), [-1.5, 1.5], "half the thickness each side");
});

test("a_shading_coloured_by_a_curve_takes_the_ramps_colour_for_that_value_and_missing_is_never_painted", async () => {
  // Same literals as composite.rs (`palette_bin`, `palette_hex`), which paints the print.
  const { COLOUR_FILL_OPACITY, PALETTE_STEPS, fillColourBy, paletteBin, paletteHex } = await load("/src/ui/plotCanvas.ts");
  assert.equal(PALETTE_STEPS, 32);
  assert.deepEqual([-1, 0, 0.5, 0.999, 1, 7].map(paletteBin), [0, 0, 16, 31, 31, 31], "a position past either end takes the end colour");
  assert.deepEqual([0, 16, 31].map((bin) => paletteHex(undefined, bin)), ["#450659", "#22948b", "#f3e626"]);
  assert.deepEqual([0, 16, 31].map((bin) => paletteHex("earth", bin)), ["#faeec0", "#b67d3c", "#412c21"]);
  assert.deepEqual([paletteHex("no such ramp", 16), paletteHex(undefined, 99)], [paletteHex("viridis", 16), paletteHex(undefined, 31)]);
  assert.equal(COLOUR_FILL_OPACITY, 0.85);

  // Which curve colours a shading is asked of one function, and only an edge shading has one.
  assert.equal(fillColourBy({ fill: "right", fill_by: " gr " }), "gr");
  assert.equal(fillColourBy({ fill: "left", fill_by: "  " }), null);
  assert.equal(fillColourBy({ fill: "left" }), null);
  for (const fill of ["curve", "stack", "flag", "blocks", "none", undefined]) {
    assert.equal(fillColourBy({ fill, fill_by: "GR" }), null, `a ${fill} display has colours of its own`);
  }

  // The triangles the screen draws, grouped by colour step. A track from x = 0 to x = 10.
  const { colourFillTriangles } = await load("/src/LogCanvasRenderer.ts");
  const depth = [100, 101, 102, 103, 104];
  const series = { depth, value: [0.5, 0.5, 0.5, 0.5, 0.5] };
  const by = (value, log = false) => ({ series: { depth, value }, min: 0, max: 1, log });
  const right = { min: 0, max: 1, fill: "right" };
  const bins = (style, colouring) => [...colourFillTriangles(series, style, colouring, "linear", 0, 10).keys()].sort((a, b) => a - b);
  // The MEAN of the colouring curve's two ends picks the colour; a missing end shades nothing.
  const shaded = colourFillTriangles(series, right, by([0, 0, 1, NaN, 1]), "linear", 0, 10);
  assert.deepEqual([...shaded.keys()].sort((a, b) => a - b), [0, 16]);
  assert.deepEqual(shaded.get(0), [5, 100, 10, 100, 5, 101, 10, 100, 10, 101, 5, 101], "two triangles from the curve to the RIGHT edge");
  assert.ok([...shaded.values()].every((tris) => tris.every((v, i) => i % 2 === 0 || v <= 102)), "nothing is painted from 102 down");
  assert.deepEqual(bins(right, by([5, 5, 5, 5, 5])), [31], "a value past the scale's end takes the end colour");
  // The first interval after a gap is shaded: a sample just below a missing one is a reading of
  // its own.
  const after = colourFillTriangles(series, right, by([NaN, 0, 0, 0, 0]), "linear", 0, 10).get(0);
  assert.deepEqual([after.length / 12, after[1], after[after.length - 1]], [3, 101, 104], "three intervals, from 101 to the base");
  const { sampleAtDepths } = await load("/src/stackLayers.ts");
  assert.deepEqual(
    [...sampleAtDepths({ depth: [100, 102, 104], value: [NaN, 2, 4] }, [99, 100, 101, 102, 103, 104, 105])].map((v) => (Number.isNaN(v) ? -1 : v)),
    [-1, -1, -1, 2, 3, 4, -1],
    "a sample's own depth gives the sample; between two it is the line; never across a missing one or past an end",
  );
  // A value exactly on a step's boundary falls the same side as in print, which holds the scale's
  // ends in single precision: 0.35 on a scale of 0 to 0.7 is step 16.
  assert.deepEqual(bins(right, { series: { depth, value: Float32Array.from([0.35, 0.35, 0.35, 0.35, 0.35]) }, min: 0, max: 0.7, log: false }), [16]);
  assert.deepEqual(bins(right, by([0, 0, 0, 0, 0], true)), [], "zero has no colour on a log axis");
  assert.deepEqual(bins({ ...right, draw_style: "step" }, by([0, 1, 1, 1, 1])), [0, 31], "a stepped curve takes its upper value's colour, not a mean");
  assert.equal(colourFillTriangles(series, { ...right, fill: "left" }, by([0, 0, 0, 0, 0]), "linear", 0, 10).get(0)[2], 0, "the left edge");

  // The renderer builds the line without a shading of its own, and resolves the colouring
  // curve inside the track only.
  const renderer = await readFile(new URL("../src/LogCanvasRenderer.ts", import.meta.url), "utf8");
  assert.ok(renderer.includes('colourBy ? { ...curveStyle, fill: "none" } : curveStyle'), "a coloured shading is drawn over a plain one again");
  assert.ok(renderer.includes("const by = this.resolveSibling(track, curveStyle, colourBy, true);"), "the colouring curve is looked up somewhere other than this track, or a curve coloured by its own name is not itself");
  // Both curves of a coloured shading are fetched whole: a thinned series states a wrong value.
  const panel = await readFile(new URL("../src/ui/logViewPanel.ts", import.meta.url), "utf8");
  assert.ok(panel.includes("references.has(style) || coloured.has(style)"), "a coloured shading is drawn from thinned samples again");
});

test("a_depth_scale_marks_the_depth_where_the_reference_reaches_each_round_value", async () => {
  // Same numbers as composite.rs (`depth_scale_ticks`, `depth_scale_span`, `depth_scale_step`),
  // which draws the print's scale.
  const { DEPTH_SCALE_MAX_TICKS, depthReference, depthScaleLabel, depthScaleSpan, depthScaleStep, depthScaleTicks, depthValueFactor } = await load("/src/depthScale.ts");
  // A well that builds angle: each 1000 of hole gains 1000, then 500, then 250 of TVD.
  const depth = [1000, 2000, 3000, 4000];
  const tvd = { depth, value: [1000, 2000, 2500, 2750] };
  assert.deepEqual(
    depthScaleTicks(tvd, 1000, 4000, 500),
    [[1000, 1000], [1500, 1500], [2000, 2000], [3000, 2500]],
    "2500 of TVD is reached at 3000 of hole, and a value on a sample is marked once",
  );
  assert.deepEqual(depthScaleTicks(tvd, 1500, 3500, 500), [[1500, 1500], [2000, 2000], [3000, 2500]]);
  assert.deepEqual(depthScaleSpan(tvd, 1500, 3500), [1500, 2625, 1500, 3500]);
  assert.deepEqual(depthScaleSpan(tvd, 0, 9000), [1000, 2750, 1000, 4000], "the reference covers 1000 to 4000 of a longer window");
  assert.deepEqual(depthScaleTicks({ depth, value: [1000, 2000, 2500, 3000] }, 3000, 4000, 500), [[3000, 2500], [4000, 3000]]);

  // A gap is not joined, and the reference is not carried past its ends.
  const holed = { depth, value: [1000, NaN, 3000, 4000] };
  assert.deepEqual(depthScaleTicks(holed, 0, 5000, 500), [[3000, 3000], [3500, 3500], [4000, 4000]]);
  assert.equal(depthScaleSpan(holed, 0, 2500), null, "a window that holds only the gap has no scale at all");
  assert.deepEqual(depthScaleTicks(tvd, 4500, 5000, 100), []);

  // A well that turns upward reaches 100 twice; both are marked, and the turn itself once.
  assert.deepEqual(
    depthScaleTicks({ depth: [0, 100, 200, 300], value: [0, 100, 60, 160] }, 0, 300, 50),
    [[0, 0], [50, 50], [100, 100], [240, 100], [290, 150]],
  );

  // A value HELD over several samples is marked where the reference first gets there, not where
  // it leaves; a window that opens part way down a flat stretch marks nothing for it.
  const held = { depth: [0, 100, 200, 300], value: [0, 50, 50, 100] };
  assert.deepEqual(depthScaleTicks(held, 0, 300, 50), [[0, 0], [100, 50], [300, 100]]);
  assert.deepEqual(depthScaleTicks(held, 150, 300, 50), [[300, 100]]);
  assert.deepEqual(depthScaleTicks(held, 100, 300, 50), [[100, 50], [300, 100]], "a sample on the window's top is the top's to mark");
  // Marks come back in depth order, whichever way the reference runs.
  assert.deepEqual(depthScaleTicks({ depth: [0, 100], value: [100, 0] }, 0, 100, 25), [[0, 100], [25, 75], [50, 50], [75, 25], [100, 0]]);
  // A curve that is not a depth reaches the limit, which the caller states instead of drawing.
  const along = Array.from({ length: 3000 }, (_, i) => i);
  const wiggle = along.map((i) => (i % 2 === 0 ? 0 : 100));
  assert.equal(depthScaleTicks({ depth: along, value: wiggle }, 0, 3000, 50), null);
  assert.ok(depthScaleTicks({ depth: along.slice(0, 900), value: wiggle.slice(0, 900) }, 0, 3000, 50), "1,799 marks are still a scale");
  // A hold is never marked where a window opens inside it or on its last sample - also when the
  // hold is the very start of the curve - and the mark the reference climbs to on the window's
  // top is kept.
  assert.deepEqual(depthScaleTicks({ depth: [0, 100, 200], value: [50, 50, 100] }, 50, 200, 50), [[200, 100]]);
  assert.deepEqual(depthScaleTicks({ depth: [0, 100, 200, 300], value: [0, 50, 50, 50] }, 200, 300, 50), []);
  assert.deepEqual(depthScaleTicks(held, 200, 300, 50), [[300, 100]]);
  // A value far too large to step through ends the work: nothing to mark, or too many.
  assert.deepEqual(depthScaleTicks({ depth: [0, 100, 200], value: [1e30, 1e30, 1e30] }, 150, 200, 0.2), []);
  assert.equal(depthScaleTicks({ depth: [0, 100], value: [1e30, 1.1e30] }, 0, 100, 0.2), null);
  // The window's edges are inside the window, and a top a hair above a sample still marks it.
  assert.deepEqual(depthScaleTicks({ depth: [0, 100], value: [0, 100] }, 100, 200, 50), [[100, 100]]);
  assert.deepEqual(depthScaleTicks({ depth: [200, 300], value: [200, 300] }, 100, 200, 100), [[200, 200]]);
  assert.deepEqual(depthScaleTicks({ depth: [0, 50, 100, 200], value: [0, 50, 100, 200] }, 99.99999999, 200, 100), [[99.99999999, 100], [200, 200]]);
  // Two samples at one depth hand over the same mark; it is returned once.
  assert.deepEqual(depthScaleTicks({ depth: [0, 100, 100, 200], value: [0, 100, 100, 200] }, 0, 200, 100), [[0, 0], [100, 100], [200, 200]]);
  assert.equal(DEPTH_SCALE_MAX_TICKS, 2000, "the same limit as composite.rs");

  assert.equal(depthScaleStep(1125, 180, 22), 100);
  assert.equal(depthScaleStep(0, 180, 22), 1, "a flat reference still has a step");
  assert.deepEqual([depthScaleLabel(2500, 100), depthScaleLabel(-0, 100), depthScaleLabel(12.5, 0.5)], ["2500", "0", "12.5"]);

  // What a scale counts in: its first named curve, and only when the track is a depth scale.
  const curve = { curve_name: " tvdss ", color: "#333333", min: 0, max: 1 };
  assert.equal(depthReference({ kind: "depth", curves: [curve] }), curve);
  assert.equal(depthReference({ kind: "depth", curves: [] }), null, "no curve is measured depth");
  assert.equal(depthReference({ kind: "depth", curves: [{ ...curve, curve_name: "  " }] }), null);
  assert.equal(depthReference({ kind: "curves", curves: [curve] }), null, "a curve track's first curve is a curve");
  assert.equal(depthReference({ curves: [curve] }), null);

  // Values go to the depth unit on display only when the reference is a depth.
  assert.equal(depthValueFactor("TVDSS", undefined, "FT", "FT"), 1);
  assert.equal(depthValueFactor("tvd", undefined, "FT", "M"), 0.3048, "TVD with no recorded unit is in the project's unit");
  assert.equal(depthValueFactor("TVDSS", "m", "FT", "FT"), 1 / 0.3048, "a recorded unit wins over the project's");
  assert.equal(depthValueFactor("TWT", "ms", "FT", "M"), 1, "a reference that is not a depth is shown as stored");
  assert.equal(depthValueFactor("TWT", undefined, "FT", "M"), 1);

  // The log view reads a scale's reference WHOLE, from the load of the well, never from the
  // visible stretch - "no TVDSS" is a statement about the well - and takes its step from the
  // length the reference covers.
  const panel = await readFile(new URL("../src/ui/logViewPanel.ts", import.meta.url), "utf8");
  assert.ok(panel.includes("const found = this.depthRefs.get(key);"), "the depth scale reads the visible stretch again");
  assert.ok(panel.includes("depthScaleStep(hi - lo, Math.abs(yOf(last) - yOf(first)), 64)"), "the step is taken over the whole view again");
  assert.ok(panel.includes("if (!ticks) {"), "a reference with too many marks is drawn in part");
  // "No TVDSS" is said only of a reference that was asked for and came back empty - never of
  // one whose load has not finished or has failed.
  assert.ok(panel.includes("if (!this.depthRefsAsked.has(key)) continue;"), "a reference that is not loaded yet is called missing");
  // Its unit comes from the resolver the print uses, not from a guess at which set serves it.
  assert.ok(panel.includes("this.depthRefUnits.get(key)") && !panel.includes("units.delete(key)"), "the depth scale guesses its reference's unit again");
  // A log dropped on a depth scale would become what it counts in.
  const chrome = await readFile(new URL("../src/ui/viewerChrome.ts", import.meta.url), "utf8");
  assert.ok(chrome.includes('if (track.kind === "depth") return;'), "a curve can be dropped on a depth scale");
  assert.equal(depthValueFactor("BHT", "F", "FT", "M"), 1, "F alone is a temperature, never feet");
});

test("a value with no place on a log axis is drawn by neither the screen nor the print", async () => {
  const { valueFrac } = await load("/src/ui/plotCanvas.ts");

  // The rule is `composite.rs::value_frac`, restated once so the two renderers cannot disagree.
  // ZERO IS NOT A SMALL PERMEABILITY. On a log axis it has no position at all, and the log view
  // used to substitute Math.max(v, 1e-6): a PERM written as exactly 0.0 over a tight streak drew
  // a continuous dip to the track edge, and the crossover shading filled the interval, while the
  // print showed an honest gap. Both statements cannot be right about the same rock.
  assert.equal(valueFrac(0, 0.1, 1000, true), null, "PERM = 0 has no position on a log axis");
  assert.equal(valueFrac(-2, 0.1, 1000, true), null, "and neither does a negative sample");
  assert.equal(valueFrac(NaN, 0.1, 1000, true), null, "missing stays missing");

  // A track whose own min is non-positive is refused rather than rendered against a substituted
  // decade - that was the version where screen and print disagreed about a WHOLE track, not one
  // sample: the screen drew something and the print drew nothing.
  assert.equal(valueFrac(5, 0, 1000, true), null, "a log track cannot start at zero");

  // What it DOES answer, and the decade arithmetic that has to stay right.
  assert.ok(Math.abs(valueFrac(10, 0.1, 1000, true) - 0.5) < 1e-12, "0.1..1000 puts 10 mid-track");
  assert.ok(Math.abs(valueFrac(0.1, 0.1, 1000, true) - 0) < 1e-12, "min sits at 0");
  assert.ok(Math.abs(valueFrac(1000, 0.1, 1000, true) - 1) < 1e-12, "max sits at 1");

  // Linear keeps zero and negatives, because there they are ordinary values - an SP of -80 mV
  // is a measurement, and refusing it would be the same defect wearing the opposite sign.
  assert.ok(Math.abs(valueFrac(0, -100, 100, false) - 0.5) < 1e-12, "0 is mid-track on linear");
  assert.ok(Math.abs(valueFrac(-80, -100, 100, false) - 0.1) < 1e-12, "a negative SP is a value");
  assert.equal(valueFrac(5, 3, 3, false), null, "a zero-width track has no position for anything");

  // Deliberately NOT clamped: off-scale is the caller's decision - a continuous curve clamps at
  // the track edge, a point sample is skipped. Folding that in here would take the choice away.
  assert.ok(valueFrac(2000, 0.1, 1000, true) > 1, "off-scale is reported, not clamped");
});

/** Line numbers where one doc block ends and the next begins with nothing between them. Both
 *  then attach to whatever the SECOND one describes, and the subject the first was written for
 *  is left bare. */
function stackedDocBlocks(text) {
  const lines = text.split(/\r?\n/);
  const found = [];
  for (let i = 0; i < lines.length - 1; i++) {
    if (lines[i].includes("*/") && /^\s*\/\*\*/.test(lines[i + 1])) found.push(i + 2);
  }
  return found;
}

test("a_doc_block_stays_on_the_thing_it_describes_instead_of_merging_onto_its_neighbour", async () => {
  // AUDIT-2026-08-20 finding 71 named one site; there were 14. Two `/** ... */` blocks with
  // nothing between them do not read as two comments - both bind to the declaration that follows,
  // so the subject the first was written for ends up with no documentation at all while its words
  // sit above someone else's. Every kind was present: a stale block still claiming ImageStyle has
  // "no stretch option" when the field has one, a decoder's layout notes stranded above a
  // different decoder, a whole class's description parked on a helper. The failure is silent -
  // the compiler has no opinion, and the reader gets a confident wrong answer.
  const files = [];
  const walk = async (dir) => {
    const { readdir } = await import("node:fs/promises");
    for (const entry of await readdir(dir, { withFileTypes: true })) {
      const full = `${dir}/${entry.name}`;
      if (entry.isDirectory()) await walk(full);
      else if (entry.name.endsWith(".ts")) files.push(full);
    }
  };
  await walk("src");

  const offenders = [];
  for (const file of files) {
    for (const line of stackedDocBlocks(await readFile(file, "utf8"))) {
      offenders.push(`${file}:${line}`);
    }
  }
  assert.deepEqual(
    offenders,
    [],
    "a doc block is followed immediately by another, so the first one's subject is left bare",
  );

  // And the sweep cannot pass by not looking: fed a stacked pair it must say so, or the green
  // above means only that the scanner stopped working.
  assert.deepEqual(
    stackedDocBlocks(["/** first. */", "/** second. */", "export const x = 1;"].join("\n")),
    [2],
    "the scan must find a stacked pair when one is put in front of it",
  );
  assert.deepEqual(
    stackedDocBlocks(["/** only. */", "export const x = 1;"].join("\n")),
    [],
    "a lone doc block is not an offence",
  );
});

/** Every `bumpDataVersion()` call site whose nearest preceding code line does not arm the
 *  wellPane self-bump latch (`suppressNextDataRebuild`). Comment-only and blank lines are
 *  skipped, so the arm may carry its own explanation. Returns 1-based line numbers. */
function unsuppressedSelfBumps(source) {
  const lines = source.split("\n");
  const offenders = [];
  for (let i = 0; i < lines.length; i++) {
    if (!/\bbumpDataVersion\(\)/.test(lines[i])) continue;
    if (lines[i].includes("suppressNextDataRebuild")) continue; // armed on the same line
    let j = i - 1;
    while (j >= 0 && (lines[j].trim() === "" || /^\s*(\/\/|\/\*|\*)/.test(lines[j]))) j--;
    if (j < 0 || !lines[j].includes("suppressNextDataRebuild")) offenders.push(i + 1);
  }
  return offenders;
}

test("the_report_pane_keeps_the_preview_its_own_render_just_drew", async () => {
  // CORRECTNESS — reported live 2026-08-27. The report pane's Render writes FLAG curves in
  // place, so it bumps dataVersion for every other open panel; but the pane itself is a
  // followData wellPane, so its own bump rebuilt its own content one microtask later — the
  // preview, the page count and the enabled Save buttons were destroyed by the very render
  // that produced them, and the form reset to defaults. The fix is a one-shot latch the
  // dialog arms immediately before each of its own bumps; wellPane consumes it and skips
  // exactly that rebuild. Pinned from BOTH sides, because each half passes alone under a
  // lazier implementation: a dialog that stops bumping (the composite-Render shape) keeps
  // its preview but starves every other panel of the refresh, and a latch nobody honours
  // keeps the bug while the dialog claims to prevent it.

  // Side 1 — the dialog: every self-bump is armed, and the bumps still exist.
  const dialog = await readFile("src/ui/reportDialog.ts", "utf8");
  assert.deepEqual(
    unsuppressedSelfBumps(dialog),
    [],
    "a report-pane bumpDataVersion() without suppressNextDataRebuild armed on the line before it rebuilds the pane and destroys its own preview",
  );
  assert.ok(
    /\bbumpDataVersion\(\)/.test(dialog),
    "the report pane must still bump dataVersion — its pay-summary pass writes FLAG curves in place, and other open panels rely on the refresh",
  );
  assert.ok(
    dialog.includes("suppressNextDataRebuild"),
    "the report pane never arms the latch, so its own bump tears the pane down",
  );

  // Side 2 — the pane host: the builder receives the latch, and the dataVersion
  // subscription consumes it BEFORE queueing the rebuild (deferring alone was the
  // original defect: it reorders the teardown, it does not prevent it).
  const ws = await readFile("src/ui/workspace.ts", "utf8");
  assert.ok(
    ws.includes("build(well, setStatus, paneCtx)"),
    "wellPane no longer hands its builder the pane context, so the dialog's latch is armed into nothing",
  );
  const sub = ws.slice(ws.indexOf("let dataPrimed = false"));
  const consume = sub.indexOf("selfBumpAt === generation");
  const queue = sub.indexOf("queueMicrotask");
  assert.ok(
    consume >= 0 && queue >= 0 && consume < queue,
    "wellPane's dataVersion subscription must consume the self-bump latch before it queues the rebuild",
  );

  // The latch's timing contract: the Observable notifies synchronously inside set(), so a
  // latch armed on the statement before the bump is consumed in the same call stack — no
  // window for a foreign bump to interleave. If notification ever becomes deferred, the
  // arm-then-bump adjacency stops being sufficient and the latch needs a token instead.
  const { appState, bumpDataVersion } = await load("/src/state.ts");
  let fired = false;
  const unsub = appState.dataVersion.subscribe(() => {
    fired = true;
  });
  fired = false; // subscribe fires immediately with the current value
  bumpDataVersion();
  assert.equal(fired, true, "dataVersion subscribers must be notified synchronously inside the bump");
  unsub();

  // And the scan cannot pass by not looking: fed an unarmed bump it must say so, and an
  // armed one (with an explaining comment between) must pass.
  assert.deepEqual(
    unsuppressedSelfBumps(["doWork();", "bumpDataVersion();"].join("\n")),
    [2],
    "the scan must flag a bump with no latch armed before it",
  );
  assert.deepEqual(
    unsuppressedSelfBumps(
      ["pane?.suppressNextDataRebuild();", "// keep this pane", "", "bumpDataVersion();"].join("\n"),
    ),
    [],
    "an armed bump is not an offence, comments and blanks between notwithstanding",
  );
});

test("a_box_track_bins_the_same_plugs_on_screen_as_it_does_on_paper", async () => {
  // AUDIT-2026-08-20 finding 40. Twin of distribution.rs's
  // a_box_track_with_no_declared_bin_height_takes_it_from_the_core_not_from_the_display -
  // same fixture, same literals, because agreeing on the ladder boundary is the whole point.
  const { binByDepth, defaultBinHeight } = await load("/src/distribution.ts");

  const dense = Array.from({ length: 17 }, (_, i) => 2000 + i * 0.25);
  assert.equal(defaultBinHeight(dense), Math.fround(0.2), "the cored interval sets the bin");
  assert.equal(defaultBinHeight([2000, 2001.5, 2004]), Math.fround(0.2), "sampling is not extent");
  assert.equal(defaultBinHeight([...dense, 2004.3]), Math.fround(0.2), "one more plug must not re-cut the bins");
  assert.equal(defaultBinHeight([]), 0, "an empty series yields no bins");
  assert.equal(defaultBinHeight([2000, 2000]), 1, "one depth is one bin");

  // The explicit half of the same defect: a bin height is STORED as a 32-bit float, so by the
  // time the printer divides by it, 0.2 is 0.20000000298... A plug sitting exactly on 2000 m
  // therefore belongs to the bin that STARTS below 2000 - and this side used to put it in the
  // bin starting AT 2000, so the two renderers drew it in different boxes.
  const [firstBin] = binByDepth([2000], [1], 0.2);
  assert.ok(
    firstBin.top < 2000 && firstBin.base > 2000,
    `a plug on a round depth must land in the same bin the printer puts it in: ${JSON.stringify(firstBin)}`,
  );

  // And the viewer must actually ask for that default rather than deriving one from the zoom.
  const logView = await readFile(new URL("../src/ui/logViewPanel.ts", import.meta.url), "utf8");
  assert.match(logView, /defaultBinHeight\(s\.depth\)/, "the viewer takes the shared default");
  assert.doesNotMatch(logView, /\(bottom - top\) \/ 20/, "and no longer divides the visible window");
});

test("a_class_block_track_cuts_the_same_runs_on_screen_as_it_does_on_paper", async () => {
  // AUDIT-2026-08-20 finding 43. Twin of composite.rs's
  // a_class_block_track_cuts_the_same_runs_the_viewer_does - same fixtures, same expectations.
  const { classRuns } = await load("/src/ui/plotCanvas.ts");

  // Exactly -0.5. Math.round is half-UP, so this is facies 0; Rust's f32::round is
  // half-away-from-zero and made it -1, which paints reject grey. The print follows this side.
  // `===` rather than a deep compare: Math.round(-0.5) is negative zero, which is the same
  // class as 0 everywhere it is used (faciesColor takes the palette branch, a Map keys them
  // together) and differs only under deepStrictEqual. What must not happen is -1.
  const boundary = classRuns([100, 101], [-0.5, -0.5]);
  assert.equal(boundary.length, 1);
  assert.ok(
    boundary[0].cls === 0,
    `a boundary value rounds half-up, and the print now rounds with it: ${boundary[0].cls}`,
  );

  // One sample has no measured sampling interval. The screen used to invent one unit - a metre
  // or a foot depending on the project - while the print drew nothing.
  assert.deepEqual(classRuns([100], [1]), [], "a lone sample states a class at a depth, not over one");

  // The ordinary case still extends the last run by the average step, and a NaN breaks a run
  // rather than joining the classes either side of it.
  assert.deepEqual(
    classRuns([100, 101, 102], [1, Number.NaN, 1]),
    [
      { cls: 1, top: 100, bottom: 101 },
      { cls: 1, top: 102, bottom: 103 },
    ],
    "a gap in a class curve is a gap, not a join",
  );

  // And the renderer must actually use the shared definition rather than keeping its own.
  const renderer = await readFile(new URL("../src/LogCanvasRenderer.ts", import.meta.url), "utf8");
  assert.match(renderer, /classRuns\(series\.depth, series\.value\)/, "the viewer takes the shared runs");
  assert.doesNotMatch(renderer, /n > 1 \? \(series\.depth/, "and no longer invents a step for one sample");
});

test("a_delivery_whose_file_states_no_depth_unit_is_asked_rather_than_assumed", async () => {
  // AUDIT-2026-08-20 finding 46. The LAS path refuses a depth it cannot unit; these three
  // dialogs pre-selected "Same as project", so a modal nobody read was indistinguishable from
  // one that was answered - and what rides on it is a silent factor of 3.28 on every depth.
  const { DEPTH_UNIT_UNSTATED, buildDepthUnitSelect } = await load("/src/ui/followCore.ts");
  const values = (sel) => sel.children.map((o) => o.value);

  // The file said nothing: the control opens unchosen, and "Same as project" is still offered -
  // it has only stopped being selectable by not looking.
  const unstated = buildDepthUnitSelect();
  assert.equal(unstated.value, DEPTH_UNIT_UNSTATED, "an undetected unit opens unchosen");
  assert.deepEqual(values(unstated), [DEPTH_UNIT_UNSTATED, "", "m", "ft"], "every answer stays available");

  // The file DID say: there is nothing to ask, so it is pre-selected and the sentinel is absent.
  const stated = buildDepthUnitSelect("ft");
  assert.equal(stated.value, "ft", "a declared unit is taken as declared");
  assert.deepEqual(values(stated), ["", "m", "ft"], "and no unchosen state is offered");

  // All three deliveries that carry this control must refuse on the sentinel. Checked at the
  // call sites because the guard lives inside a dialog's commit handler: fixing only the core
  // wizard the audit named would leave SCAL and deviation assuming exactly as before.
  const core = await readFile(new URL("../src/ui/coreImportDialog.ts", import.meta.url), "utf8");
  const ribbon = await readFile(new URL("../src/ui/ribbon.ts", import.meta.url), "utf8");
  assert.match(core, /unitSel\.value === DEPTH_UNIT_UNSTATED/, "the core wizard refuses");
  assert.match(ribbon, /scalUnitSel\.value === DEPTH_UNIT_UNSTATED/, "the SCAL import refuses");
  assert.match(ribbon, /\n\s+if \(unitSel\.value === DEPTH_UNIT_UNSTATED\)/, "the deviation import refuses");
});

test("a_porosity_axis_uses_the_shipped_display_row_instead_of_quietly_autoscaling", async () => {
  // CORRECTNESS — SB-PLT-005, AUDIT-2026-08-20 finding 63. The shipped effective-porosity row
  // could never activate. The unit registry resolves every porosity mnemonic to family POR, the
  // row was keyed "PHIE", and the `?? (mnemonic === "PHIE" ...)` arm beside it could never run
  // because registeredFamily("PHIE") had already returned "POR". So the lookup found no row and
  // reported a refusal, and every porosity axis on Pickett, crossplot, histogram and correlation
  // fell through to finite-data autoscale. The row's numbers are untouched here - what changes is
  // which curves it is matched against.
  //
  // The row test above audits every ROW and passes, which is why this went unseen: it never asks
  // the decision function about a porosity curve, so it pins the row and not the activation.
  // The decision's own range is read below rather than the curve-level range accessor beside it:
  // the repository owns that accessor as an export the application does not reference, a
  // reference from here would count, and it must not be laundered off that list by a test.
  const { auditedFamilyDisplayDecision, UNIT_LIMIT_ROWS } = await load("/src/ui/axisRange.ts");

  const curve = (mnemonic) => ({
    well_id: "SANDI-1",
    curve_id: `${mnemonic}-1`,
    mnemonic,
    quantity: "fraction",
    source_unit: "v/v",
    display_unit: "v/v",
    conversion: "none",
    sample_count: 8,
    resolution_reason: "",
    source_revision: "",
  });

  // Every porosity mnemonic the registry knows, not just the one the dead arm named.
  for (const mnemonic of ["PHIE", "PHIT", "PHIA", "DPHI", "PHIE_DEN", "PHIT_SSC"]) {
    const decision = auditedFamilyDisplayDecision(curve(mnemonic));
    assert.equal(decision.family, "POR", `${mnemonic} resolves to its registered family`);
    assert.ok(
      decision.enabled,
      `${mnemonic} must activate the cited porosity row rather than autoscale: ${decision.reason}`,
    );
    assert.deepEqual(
      decision.range,
      { min: 0.5, max: 0 },
      `${mnemonic} takes the cited limits, porosity increasing leftward`,
    );
  }

  // The saturation arm beside the dead one is NOT dead and must keep working: no SW family is
  // registered, so that mnemonic list is the only thing that can supply one.
  for (const mnemonic of ["SW", "SWE", "SWT"]) {
    const decision = auditedFamilyDisplayDecision(curve(mnemonic));
    assert.equal(decision.family, "SW", `${mnemonic} has no registered family, so the list supplies it`);
    assert.ok(decision.enabled, `${mnemonic} must still activate its row: ${decision.reason}`);
  }

  // Exactly one row may be the family default for a family, or two would race for the axis.
  const defaults = UNIT_LIMIT_ROWS.filter((row) => row.familyDefault).map((row) => `${row.family}:${row.unit}`);
  assert.equal(
    new Set(defaults).size,
    defaults.length,
    `each family+unit may hold one default row: ${defaults.join(", ")}`,
  );
});

test("a_refused_plot_restore_is_refused_once_and_rebuilds_on_the_next_selection_while_a_standing_expectation_still_refuses_a_changed_binding", async () => {
  const { createPlotRestoreGate } = await load("/src/ui/plotCommon.ts");
  const saved = {
    schema_version: 1,
    plot_type: "crossplot",
    well_ids: ["W1"],
    options: { x: "NPHI", y: "RHOB" },
    bindings: [
      {
        intent: { channel: "x", semantic_request: "NPHI", required: true },
        resolved: [
          {
            well_id: "W1",
            curve_id: "c1",
            mnemonic: "NPHI",
            quantity: "fraction",
            source_unit: "v/v",
            display_unit: "v/v",
            conversion: "none",
            sample_count: 10,
            resolution_reason: "mnemonic",
            source_revision: "r1",
          },
        ],
      },
    ],
    axis_ranges: [{ axis: "x", min: 0, max: 0.45 }],
  };
  const changed = structuredClone(saved);
  changed.bindings[0].resolved[0].source_revision = "r2";

  // One side: while the expectation stands, the strictness stands. A changed concrete
  // binding is refused, an unresolved required channel propagates, and a throw leaves
  // the expectation in place (a stale-generation dispose is not a refusal).
  const strict = createPlotRestoreGate(saved);
  assert.equal(strict.pending, true);
  assert.throws(() => strict.validate(() => changed), /refused/);
  assert.throws(
    () => strict.validate(() => {
      throw new Error("required channel 'NPHI' is unresolved for represented well(s): W1");
    }),
    /unresolved/,
  );
  assert.equal(strict.pending, true);
  // A matching reopen passes and consumes the expectation.
  strict.validate(() => structuredClone(saved));
  assert.equal(strict.pending, false);

  // Other side: a refusal is shown once and never latched. refuse() drops the
  // expectation, so the recovery rebuild re-resolves like a template (a differing
  // actual no longer throws), keeps the saved selections, and rebuilds on ANY
  // selection broadcast - same well and background pane included.
  const gate = createPlotRestoreGate(saved);
  gate.beginAttempt();
  gate.refuse();
  assert.equal(gate.failed, true);
  assert.equal(gate.pending, false);
  gate.validate(() => changed);
  assert.deepEqual(gate.initialOptions, { x: "NPHI", y: "RHOB" });
  assert.equal(gate.shouldRebuild({ built: true, sameWell: true, follows: false }), true);

  // And recovery must not widen the working-pane discipline for a HEALTHY pane.
  gate.beginAttempt();
  assert.equal(gate.failed, false);
  assert.equal(gate.shouldRebuild({ built: false, sameWell: false, follows: false }), true);
  assert.equal(gate.shouldRebuild({ built: true, sameWell: true, follows: true }), false);
  assert.equal(gate.shouldRebuild({ built: true, sameWell: false, follows: false }), false);
  assert.equal(gate.shouldRebuild({ built: true, sameWell: false, follows: true }), true);
});

test("a temperature is stored once: it is shown in the chosen unit and a typed scale goes back to the stored one", async () => {
  // The display unit is a view setting, so it must be exactly invertible and must leave every
  // other quantity alone. Both halves are asserted: a converter that touched every unit would
  // pass the temperature half, and one that did nothing would pass the pass-through half.
  const { convertTemp, parseTempUnit, shownTemp, storedTemp } = await load("/src/units.ts");
  assert.equal(parseTempUnit("DEGC"), "degC");
  assert.equal(parseTempUnit(" degF "), "degF");
  assert.equal(parseTempUnit("F"), null, "a bare F is not a declared degF");
  assert.equal(parseTempUnit(null), null);
  // The offset is applied, not only the factor.
  assert.equal(convertTemp(100, "degC", "degF"), 212);
  assert.equal(convertTemp(32, "degF", "degC"), 0);

  const shown = shownTemp(110, "DEGC", "degF");
  assert.equal(shown.unit, "degF");
  assert.equal(shown.value, 230);
  // A scale typed in the shown unit lands back on the stored value.
  assert.ok(Math.abs(storedTemp(shown.value, "DEGC", "degF") - 110) < 1e-9);
  // Already in the display unit: unchanged.
  assert.deepEqual(shownTemp(230, "degF", "degF"), { value: 230, unit: "degF" });
  // Not a temperature: value and unit pass through, in both directions.
  assert.deepEqual(shownTemp(2.65, "g/cc", "degF"), { value: 2.65, unit: "g/cc" });
  assert.equal(storedTemp(2.65, "g/cc", "degF"), 2.65);
  assert.deepEqual(shownTemp(75, undefined, "degF"), { value: 75, unit: undefined });
});

test("a_parameter_set_is_the_model_without_the_wells_the_zone_the_log_sets_or_the_custody", async () => {
  // A saved SandiMin parameter set must be runnable on any well and zone, so it carries the model
  // and nothing that belongs to one run. Pinned from both sides: the five run fields are gone,
  // and every other field of the request survives - a set that dropped the fluid properties or
  // the constraints would satisfy the first half alone.
  const { paramsOf, requestFor, parseParams } = await load("/src/ui/sandiminParams.ts");
  const request = {
    components: [{ name: "Quartz", kind: "mineral", zone: "", fluid_type: "", endpoints: { RHOB: 2.65 }, cec: 0, wet_clay_porosity: 0, max_vol: 1 }],
    tools: [{ key: "RHOB", curve: "RHOB", sigma: 0.0264 }],
    apply_well_ids: ["well-a"],
    output_prefix: "SM",
    input_set: "LQC",
    output_set: "SANDIMIN",
    unity: true,
    fluid: { rw: 0.1, rw_temp_f: 77, rmf: 0.1, rmf_temp_f: 62, ftemp_f: 150, m: 2, n: 2, mud_type: "OIL", archie_a: 1 },
    ftemp_curve: "FTEMP",
    fluid_responses: { pressure_psi: 2000, oil_api: 30, gas_sg: 0.65 },
    recon_qc: false,
    normalized: true,
    sw_model: "indonesia",
    porosity_source: "wet_clay_porosity",
    enforce_porosity: true,
    enforce_bndwat: true,
    enforce_water_mud: true,
    sigma_constraint: 0.0001,
    neutron_excavation: true,
    zone: "Upper Sand",
    custody: { actor: { kind: "HUMAN", identity: "tester" } },
  };
  const params = paramsOf(request);
  const runOnly = ["apply_well_ids", "custody", "zone", "input_set", "output_set"];
  for (const key of runOnly) assert.equal(key in params, false, `${key} belongs to a run, not to a parameter set`);
  assert.deepEqual(Object.keys(params).sort(), Object.keys(request).filter((k) => !runOnly.includes(k)).sort(), "every model field is kept");

  // Saved and read back, then given another well and zone, it is the same model on a new run.
  const reread = parseParams(JSON.stringify(params));
  const rerun = requestFor(reread, { wellId: "well-b", zone: "Lower Sand", inputSet: "RAW", outputSet: "FINAL", custody: request.custody });
  assert.deepEqual(rerun, { ...request, apply_well_ids: ["well-b"], zone: "Lower Sand", input_set: "RAW", output_set: "FINAL" });
  assert.equal(parseParams("{\"components\": 3}"), null, "text that is not a parameter set is refused, not loaded");
  assert.equal(parseParams("not json"), null);
});

test("a_zone_plan_runs_each_planned_zone_from_the_shallowest_down_and_names_a_zone_whose_set_is_gone", async () => {
  // Running a plan is one zone run per planned zone. Order matters only for reading the result,
  // but it must be the well's own order; a zone with no set is left alone; and a zone whose set
  // was deleted is reported, never silently skipped inside a run that said it ran the plan.
  const { planRuns, parsePlan } = await load("/src/ui/sandiminParams.ts");
  const zones = [
    { zone_name: "Deep", top_depth: 3000 },
    { zone_name: "Shallow", top_depth: 1000 },
    { zone_name: "Middle", top_depth: 2000 },
    { zone_name: "Unplanned", top_depth: 1500 },
  ];
  const sand = { components: [], tools: [] };
  const shale = { components: [], tools: [] };
  const plan = parsePlan(JSON.stringify({ Deep: "sand", Shallow: "shale", Middle: "gone", Stray: 7, Empty: " " }));
  assert.deepEqual(plan, { Deep: "sand", Shallow: "shale", Middle: "gone" }, "only zone-to-set text is a plan entry");
  const runs = planRuns(zones, plan, new Map([["sand", sand], ["shale", shale]]));
  assert.deepEqual(runs.map((r) => r.zone), ["Shallow", "Middle", "Deep"], "shallowest first, and the unplanned zone is not run");
  assert.equal(runs[0].params, shale);
  assert.equal(runs[2].params, sand);
  assert.equal(runs[1].params, null, "a zone whose set no longer exists is kept so it can be named");
  assert.equal(runs[1].set, "gone");
  assert.deepEqual(planRuns(zones, {}, new Map()), [], "an empty plan runs nothing");
  assert.deepEqual(parsePlan("[1, 2]"), {});
  assert.deepEqual(parsePlan("broken"), {});
});

test("a_stack_layer_sits_on_the_layers_before_it_and_a_missing_layer_adds_nothing", async () => {
  // Twin of composite.rs's test of the same name - same fixtures, same expectations. A stack
  // layer is drawn between the running total below it and its own. Pinned from both sides: a
  // layer missing at a depth adds nothing while the layer above carries on, and a depth where
  // every layer is missing has no total at all.
  const { stackLayerBounds, makeSampler, STACK_OPACITY } = await load("/src/stackLayers.ts");
  const depth = [100, 101, 102, 103];
  const quartz = { depth, value: [0.2, 0.2, NaN, NaN] };
  const clay = { depth, value: [0.3, 0.3, 0.3, NaN] };
  const f = Math.fround;

  const first = stackLayerBounds([], quartz);
  assert.deepEqual(Array.from(first.lower), [0, 0, 0, 0]);
  assert.deepEqual(Array.from(first.upper.slice(0, 2)), [f(0.2), f(0.2)]);
  assert.ok(Number.isNaN(first.upper[2]) && Number.isNaN(first.upper[3]), "the layer's own missing sample stays missing");

  const second = stackLayerBounds([quartz], clay);
  assert.deepEqual(Array.from(second.lower), [f(0.2), f(0.2), 0, 0], "a missing layer below adds nothing");
  assert.deepEqual(Array.from(second.upper.slice(0, 3)), [f(f(0.2) + f(0.3)), f(f(0.2) + f(0.3)), f(0.3)]);
  assert.equal(second.upper[0], 0.5, "the same total the print computes");
  assert.ok(Number.isNaN(second.upper[3]), "where every layer is missing there is no total");

  // A layer below on a coarser sampling is read at this layer's depths, never extrapolated.
  const coarse = stackLayerBounds([{ depth: [100, 102], value: [0.1, 0.3] }], { depth: [99, 101, 103], value: [0.5, 0.5, 0.5] });
  assert.deepEqual(Array.from(coarse.lower), [0, f(0.2), 0]);
  const at = makeSampler({ depth: [100], value: [0.4] });
  assert.ok(Number.isNaN(at(100)), "one sample has no interval to read between, as in the print");
  assert.equal(STACK_OPACITY, 0.85);
});

test("a_flag_is_shaded_where_it_is_not_zero_and_missing_is_never_painted_as_off", async () => {
  // Twin of composite.rs's test of the same name - same fixtures, same expectations. A flag is
  // one colour wherever it is not zero. Pinned from both sides: zero is left unpainted until an
  // off colour is given, and a missing sample is never painted even then.
  const { classRuns, flagColor, isClassDisplay } = await load("/src/ui/plotCanvas.ts");
  const runs = classRuns([100, 101, 102, 103, 104], [1, 1, 0, NaN, 2]);
  assert.deepEqual(runs.map((r) => [r.cls, r.top, r.bottom]), [[1, 100, 102], [0, 102, 103], [2, 104, 105]], "the missing sample has no run at all");

  const plain = { color: "#aa0000" };
  assert.deepEqual(runs.map((r) => flagColor(plain, r.cls)), ["#aa0000", null, "#aa0000"], "on takes the curve colour; off is not painted; any value that is not zero is on");

  const both = { color: "#aa0000", fill_color: "#ff8800", fill_color2: "#eeeeee" };
  assert.deepEqual(runs.map((r) => flagColor(both, r.cls)), ["#ff8800", "#eeeeee", "#ff8800"], "an off colour paints zero, and only zero");
  assert.equal(runs.some((r) => r.top >= 103 && r.bottom <= 104), false, "nothing covers the missing interval, so no colour can reach it");

  assert.equal(isClassDisplay("flag"), true, "a flag is read by class, never decimated");
  assert.equal(isClassDisplay("blocks"), true);
  for (const fill of ["stack", "curve", "left", "none", undefined]) assert.equal(isClassDisplay(fill), false);
});

// The spacing scale, and the count of declarations still off it.
//
// The stylesheet declares one spacing scale (--s-1 to --s-6: 2, 4, 6, 8, 12, 16) and until
// 2026-12-30 used it seven times against 963 raw pixel values, 31 different ones. Measured on
// screen that was a form whose twelve fields sat 3, 6, 8, 10, 13, 17 and 18 px apart. Putting
// the whole application on the scale is done surface by surface, each one measured before and
// after; this number is what is left. LOWER it in the same change that fixes a surface. It is
// never raised: a new rule takes its padding, margin and gap from the scale.
//
// On the scale: 2, 4, 6, 8, 12, 16, 20, 24, 32. A 1 px value is a hairline nudge and a negative
// one is an optical correction; neither is spacing and neither is counted.
const SPACING_SCALE = new Set([2, 4, 6, 8, 12, 16, 20, 24, 32]);
const OFF_SCALE_SPACING_LEFT = 11;

function offScaleSpacing(css) {
  const found = new Map();
  const rules = css.replace(/\/\*[\s\S]*?\*\//g, "");
  for (const [, , value] of rules.matchAll(/(?<![\w-])((?:padding|margin)(?:-(?:top|right|bottom|left|inline|block))?|gap|row-gap|column-gap)\s*:\s*([^;{}]+);/g)) {
    for (const [, px] of value.matchAll(/(?<![\w.-])(\d*\.?\d+)px/g)) {
      const size = Number(px);
      if (size <= 1 || SPACING_SCALE.has(size)) continue;
      found.set(size, (found.get(size) ?? 0) + 1);
    }
  }
  return found;
}

test("a_spacing_value_comes_from_the_one_scale_and_the_count_still_off_it_only_goes_down", async () => {
  const css = await readFile(new URL("../src/styles.css", import.meta.url), "utf8");
  const found = offScaleSpacing(css);
  const left = [...found.values()].reduce((a, b) => a + b, 0);
  const detail = [...found.entries()].sort((a, b) => a[0] - b[0]).map(([size, n]) => `${size}px x${n}`).join(", ");
  assert.equal(left, OFF_SCALE_SPACING_LEFT, `spacing declarations off the scale: ${detail}. If this went DOWN, lower OFF_SCALE_SPACING_LEFT to ${left}. If it went up, take the new value from the scale instead.`);

  // The counter itself, from both sides: it sees an off-scale value in any of the properties,
  // and it does not count the scale, a hairline, a negative nudge, a width or a comment.
  const seen = offScaleSpacing(".a { padding: 5px 8px; margin-top: 7px; gap: 10px; row-gap: 3px; }");
  assert.deepEqual([...seen.entries()].sort((a, b) => a[0] - b[0]), [[3, 1], [5, 1], [7, 1], [10, 1]]);
  assert.equal(offScaleSpacing(".b { padding: 4px 12px; margin: -3px 0 1px; gap: 16px; width: 7px; border-width: 5px; } /* margin: 9px; */").size, 0);
});

// The dock is given the space it has. `clientWidth` includes padding and #dock-root carries the
// window inset as padding, so a layout at the client size ran the rightmost card 10 px past the
// window (measured at 1440: shell to 1430, card to 1450). One method sizes the dock, from the
// content box, and nothing else calls dockview's layout.
test("the_dock_is_laid_out_in_its_content_box_and_from_one_place", async () => {
  const source = await readFile(new URL("../src/ui/workspace.ts", import.meta.url), "utf8");
  const calls = [...source.matchAll(/this\.dock\.layout\(/g)].length;
  assert.equal(calls, 1, "dockview's layout is called from exactly one place, Workspace.layoutDock");
  const method = source.slice(source.indexOf("private layoutDock(force: boolean): void {"));
  const body = method.slice(0, method.indexOf("\n  }\n"));
  assert.ok(body.includes("this.dock.layout("), "that one call is inside layoutDock");
  for (const side of ["paddingLeft", "paddingRight", "paddingTop", "paddingBottom"]) {
    assert.ok(body.includes(side), `the ${side} of the container is taken off the client size`);
  }
  assert.equal(/\.layout\(\s*(?:container|this\.rootContainer)\.clientWidth/.test(source), false, "no layout at the padded client size");
});

// Icons are drawn, not typed. A button's face used to be a character - a dingbat, an arrow or
// an emoji - which every machine draws with its own fallback font, some of them in colour.
// `src/ui/icons.ts` draws them once. Two things keep it that way.
test("every_icon_a_button_asks_for_is_one_that_is_drawn", async () => {
  const { ICON_NAMES, iconSvg, setFace } = await server.ssrLoadModule("/src/ui/icons.ts");
  const { readdir } = await import("node:fs/promises");
  const dir = new URL("../src/ui/", import.meta.url);
  const asked = new Map();
  let pictographs = [];
  for (const name of (await readdir(dir)).filter((n) => n.endsWith(".ts"))) {
    const source = (await readFile(new URL(name, dir), "utf8")).replace(/\/\*[\s\S]*?\*\//g, "").replace(/(^|\s)\/\/.*$/gm, "");
    for (const [, icon] of source.matchAll(/"icon:([A-Za-z]+)[ "]/g)) asked.set(icon, name);
    for (const [, icon] of source.matchAll(/iconSvg\("([A-Za-z]+)"\)/g)) asked.set(icon, name);
    // A pictograph is an emoji: Windows draws it as a colour picture, another machine as an outline.
    for (const [glyph] of source.matchAll(/[\u{1F300}-\u{1FAFF}]/gu)) pictographs.push(`${name}: U+${glyph.codePointAt(0).toString(16).toUpperCase()}`);
  }
  assert.ok(asked.size >= 20, `the scan found the icons in use (${asked.size})`);
  for (const [icon, file] of asked) assert.ok(ICON_NAMES.includes(icon), `${file} asks for the icon "${icon}", which is not drawn`);
  assert.deepEqual(pictographs, [], "no emoji in the interface code: draw the icon in icons.ts instead");

  // The drawing is decoration, and a face is the drawing plus an optional label, or plain text.
  assert.match(iconSvg("gear"), /^<svg class="ico" viewBox="0 0 20 20"[^>]*aria-hidden="true"[^>]*><path d="[^"]+"\/><\/svg>$/);
  const made = [];
  const el = { textContent: "x", classList: { add: (c) => made.push(c) }, insertAdjacentHTML: (_, html) => made.push(html), appendChild: (c) => made.push(c) };
  const keep = globalThis.document;
  globalThis.document = { createElement: () => ({ className: "", textContent: "" }) };
  try {
    setFace(el, "icon:gear Properties");
    assert.equal(el.textContent, "");
    assert.equal(made[0], "has-ico");
    assert.ok(String(made[1]).startsWith("<svg"));
    assert.deepEqual(made[2], { className: "ico-label", textContent: "Properties" });
    setFace(el, "Run");
    assert.equal(el.textContent, "Run", "text that names no icon is shown as it is");
    setFace(el, "icon:nosuchicon Label");
    assert.equal(el.textContent, "icon:nosuchicon Label", "an unknown name is not silently dropped");
  } finally {
    globalThis.document = keep;
  }
});

// The theme the menu calls Default is the default. Until 2026-12-30 a machine with nothing
// chosen followed the operating system, so on a Windows set to dark the application opened dark
// and the theme named Default had to be looked for.
test("a_machine_that_never_chose_a_theme_opens_in_the_one_called_default_and_a_chosen_theme_is_kept", async () => {
  const keepStorage = globalThis.localStorage;
  const keepDocument = globalThis.document;
  const stored = new Map();
  const root = { dataset: {} };
  globalThis.localStorage = { getItem: (k) => (stored.has(k) ? stored.get(k) : null), setItem: (k, v) => stored.set(k, v) };
  globalThis.document = { documentElement: root };
  try {
    const { getTheme, applyStoredTheme, setTheme, DEFAULT_THEME } = await server.ssrLoadModule("/src/theme.ts");
    assert.equal(DEFAULT_THEME, "light", "the fallback is the theme the menu lists as Default");
    assert.equal(getTheme(), "light", "nothing stored: Default, not the operating system's preference");
    applyStoredTheme();
    assert.equal(root.dataset.theme, "light");
    stored.set("sandibumi.theme", "no-such-theme");
    assert.equal(getTheme(), "light", "a stored value this build does not know falls back the same way");
    // The other side: a choice is a choice. Following the system stays available and stays chosen.
    setTheme("system");
    assert.equal(getTheme(), "system");
    assert.equal("theme" in root.dataset, false, "system leaves the attribute off so the OS preference applies");
    setTheme("dark");
    assert.equal(getTheme(), "dark");
    assert.equal(root.dataset.theme, "dark");
    stored.set("sandibumi.theme", "pertamina");
    assert.equal(getTheme(), "color-1", "an older stored name still resolves to its palette");
  } finally {
    globalThis.localStorage = keepStorage;
    globalThis.document = keepDocument;
  }
  const html = await readFile(new URL("../index.html", import.meta.url), "utf8");
  assert.match(html, /<html lang="en" data-theme="light">/, "the page is already in the default theme before any script runs");
  const menu = html.slice(html.indexOf('id="theme-select"'));
  assert.match(menu, /<option value="light">Default<\/option>/, "and that theme is the one the menu calls Default");
});

// Panels are white cards on the application ground. The docking library paints the dock with the
// variable that makes a CARD white, so the whole workspace was white behind the cards: white gaps
// between panels and a white square behind every rounded corner (measured in the running
// application, 2026-12-30). Three things keep the cards reading as cards.
test("panels_sit_on_the_application_ground_and_no_panel_body_is_painted_in_it", async () => {
  const css = (await readFile(new URL("../src/styles.css", import.meta.url), "utf8")).replace(/\/\*[\s\S]*?\*\//g, "");
  const block = (selector) => {
    const at = css.indexOf(`${selector} {`);
    assert.ok(at >= 0, `the rule ${selector} exists`);
    return css.slice(at, css.indexOf("}", at));
  };
  assert.match(block(".dockview-theme-sandibumi .dv-dockview"), /background-color:\s*var\(--bg-app\)/, "the dock's ground is the application ground");
  assert.match(css, /--dv-separator-border:\s*transparent;/, "no rule is drawn along one edge of a card");
  // The other side: a panel whose own body was the ground colour had no edge and read as a hole.
  for (const panel of [".proc-panel", ".health-panel"]) {
    assert.match(block(panel), /background:\s*var\(--bg-panel\)/, `${panel} is the card's colour`);
    assert.doesNotMatch(block(panel), /var\(--bg-app\)/, `${panel} is not painted in the ground colour`);
  }
});

// A control written without a class is still a control. The Workflow Builder and the Monte Carlo
// panes build most of their buttons, and some fields, with no class; only SandiMin's were styled,
// so the others kept the browser's grey outset buttons and white inset boxes (measured in the
// running application, 2026-12-30). The rules that reach them are pinned here by name.
test("a_plain_button_or_field_in_the_workflow_and_monte_carlo_panes_is_themed", async () => {
  const css = (await readFile(new URL("../src/styles.css", import.meta.url), "utf8")).replace(/\/\*[\s\S]*?\*\//g, "").replace(/\r/g, "");
  const ruleFor = (selector) => {
    const hit = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)].find(([, sel]) => sel.split(",").map((s) => s.trim()).includes(selector));
    assert.ok(hit, `a rule names ${selector}`);
    return hit[2];
  };
  for (const pane of [".sm-dialog", ".mc-dialog", ".workflow-dialog"]) {
    const body = ruleFor(`${pane} button:not([class])`);
    assert.match(body, /border:\s*1px solid var\(--border-strong\)/, `${pane}: a plain button has the application's border`);
    assert.match(body, /border-radius:\s*var\(--r-pill\)/, `${pane}: and is a pill`);
  }
  for (const mini of [".workflow-mini", ".mc-mini"]) {
    assert.match(ruleFor(mini), /border:\s*1px solid var\(--border-strong\)[\s\S]*background:\s*var\(--bg-panel\)/, `${mini} has a border and a face of its own`);
  }
  assert.match(ruleFor('.workflow-dialog input:not([class]):not([type="checkbox"]):not([type="radio"])'), /background:\s*var\(--bg-app\)/, "a plain field in the Workflow Builder is themed");
  assert.match(ruleFor(".sm-dialog input:not([type])"), /background:\s*var\(--bg-app\)/, "and so is a field written without a type in SandiMin");
  // The Monte Carlo family (flow units, Lorenz, the saturation-height fit): a plain field is
  // themed, and the rule weighs nothing, so a pane with field rules of its own keeps them. Both
  // halves: without the rule the Lorenz pane showed white browser boxes; with a rule of ordinary
  // weight SandiMin's dense matrix fields, which share the `.mc-dialog` root, would be restyled.
  assert.match(ruleFor(":where(.mc-dialog select:not([class]))"), /background:\s*var\(--bg-app\)/, "a plain dropdown in a Monte Carlo family pane is themed");
  const plainFieldRule = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)].find(([, sel]) => sel.includes(":where(.mc-dialog input:not([class])") && !sel.includes(":focus"));
  assert.ok(plainFieldRule && /border:\s*1px solid var\(--border\)/.test(plainFieldRule[2]), "and so is a plain field");
  assert.ok(!/(^|,)\s*\.mc-dialog (input|select):not\(\[class\]\)/.test(css), "only inside :where(), where it cannot outweigh a pane's own field rules");
  // The small-button base look must come BEFORE the active state, which has the same weight.
  assert.ok(css.indexOf(".workflow-mini,\n.mc-mini {") < css.indexOf(".workflow-mini-active {"), "the active state is stated after the base look so it wins");
});

// A run button is as wide as its label, in a pane as in a dialog. Unsized, a button in a column of
// fields is stretched to the column, and in a pane that is the width of the window: Run Curve
// Summary and Compute were 1,400 px wide (measured in the running application, 2026-12-30).
// Pinned from both sides: the button states its width, and no rule gives a run button the whole row.
test("a_run_button_is_as_wide_as_its_label_and_no_rule_stretches_one_across_its_pane", async () => {
  const css = (await readFile(new URL("../src/styles.css", import.meta.url), "utf8")).replace(/\/\*[\s\S]*?\*\//g, "").replace(/\r/g, "");
  const rules = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)].map(([, sel, body]) => ({ sel: sel.trim(), body }));
  const base = rules.find((r) => r.sel === ".form-run-btn");
  assert.ok(base, "the run button has a rule of its own");
  assert.match(base.body, /width:\s*fit-content/, "the run button is as wide as its label");
  const RUN = /\.(form-run-btn|mc-run-btn|sm-run-btn)\b|\.(mc|workflow)-run-row \.primary/;
  const stretched = rules.filter((r) => RUN.test(r.sel) && /(^|[;\s])width:\s*100%/.test(r.body)).map((r) => r.sel);
  assert.deepEqual(stretched, [], "no run button is given the whole width of its row");
});

// A shading may carry a hatch - the lithology patterns of a mineral column. Which shadings take
// one is ONE rule, asked through `fillPattern` on the screen and `CurveStyle::pattern` in the
// print (pinned there by `a_hatch_is_drawn_over_its_shading_and_a_shading_with_none_prints_as_it_did`).
// Pinned from both sides: a shading in one colour takes the hatch it names, and nothing else does.
test("a_hatch_is_drawn_over_its_shading_and_a_shading_with_none_prints_as_it_did", async () => {
  const { FILL_PATTERNS, PATTERN_MAX_DOTS, PATTERN_MAX_SEGS, fillPattern, patternUniform } = await load("/src/fillPatterns.ts");
  for (const fill of ["left", "right", "curve", "stack"]) {
    assert.equal(fillPattern({ fill, fill_pattern: "dots" })?.name, "dots", `${fill} takes a hatch`);
    assert.equal(fillPattern({ fill }), null, `${fill} with no hatch named draws none`);
  }
  assert.equal(fillPattern({ fill: "right", fill_by: "GR", fill_pattern: "dots" }), null, "a shading coloured by a curve's value takes none");
  assert.equal(fillPattern({ fill: "curve", fill_by: "GR", fill_pattern: "dots" })?.name, "dots", "colour-by is only read on an edge shading, so it does not stop a crossover's hatch");
  for (const fill of ["blocks", "flag", "none", undefined]) assert.equal(fillPattern({ fill, fill_pattern: "dots" }), null, `${fill} takes none`);
  assert.equal(fillPattern({ fill: "stack", fill_pattern: "zigzag" }), null, "a name that is not a pattern draws no hatch");

  // What the shader is handed: ink, then tile size and half the stroke, then how many strokes
  // and dots, then the strokes and the dots, four numbers each.
  const dots = FILL_PATTERNS.find((pattern) => pattern.name === "dots");
  const data = patternUniform(dots, [0, 0, 0, 0.6]);
  assert.equal(data.length, 12 + 4 * PATTERN_MAX_SEGS + 4 * PATTERN_MAX_DOTS);
  assert.deepEqual([...data.slice(0, 12)].map((v) => Math.round(v * 100) / 100), [0, 0, 0, 0.6, 8, 8, 0.5, 0, 0, 2, 0, 0]);
  assert.deepEqual([...data.slice(12 + 4 * PATTERN_MAX_SEGS, 12 + 4 * PATTERN_MAX_SEGS + 8)].map((v) => Math.round(v * 100) / 100), [2, 2, 0.9, 0, 6, 6, 0.9, 0]);
  // No tile holds more than the shader's arrays, or a stroke would be silently left out.
  for (const pattern of FILL_PATTERNS) {
    assert.ok(pattern.segs.length <= PATTERN_MAX_SEGS && pattern.dots.length <= PATTERN_MAX_DOTS, `${pattern.name} fits the shader`);
  }
});

// The Curve Catalog is one tab of the Inspector and is hidden while the Equation Editor is in
// front. It is read when it is shown: a start-up used to read the hidden catalog three times -
// the well's curve lists and its whole version history. Pinned from both sides: a hidden catalog
// reads nothing, and each way of showing it unhides the tab BEFORE asking for the lists.
test("the_curve_catalog_is_read_when_it_is_shown_and_not_while_its_tab_is_hidden", async () => {
  const source = (await readFile(new URL("../src/ui/inspectorPanel.ts", import.meta.url), "utf8")).replace(/\r\n/g, "\n");
  const refresh = source.slice(source.indexOf("public async refreshCatalog()"));
  const guard = refresh.indexOf("if (this.catalogTab.hidden) return;");
  const firstRead = refresh.search(/\blist[A-Z]\w*\(/);
  assert.ok(guard > 0 && firstRead > guard, "a hidden catalog returns before it asks the backend for anything");

  const tabClick = source.slice(source.indexOf('btn.addEventListener("click", () => {'), source.indexOf("this.equationTab = tabContents"));
  assert.ok(tabClick.indexOf("el.hidden = key !== target") < tabClick.indexOf("this.refreshCatalog()"), "choosing the tab shows it, then reads it");
  const focus = source.slice(source.indexOf("public focusCatalog("), source.indexOf("public async refreshCatalog()"));
  assert.ok(focus.indexOf("this.catalogTab.hidden = false") > 0 && focus.indexOf("this.catalogTab.hidden = false") < focus.indexOf("this.refreshCatalog()"), "opening the catalog from the Wells pane shows it, then reads it");
});

// A hatched shading is told from its neighbours by the hatch as much as by the colour, so the
// track header shows it: the shading's colour under its tile (the print's header does the same,
// pinned by `a_printed_track_header_shows_the_hatch_of_a_hatched_shading_and_a_plain_one_prints_as_it_did`).
// Pinned from both sides: a header that hatched every curve would pass a test that only asked
// for a hatch.
test("a_track_header_shows_the_hatch_of_a_hatched_shading_and_none_for_a_plain_one", async () => {
  const { FILL_PATTERNS, headerHatch, patternCssImage } = await load("/src/fillPatterns.ts");
  const { EDGE_FILL_OPACITY, CROSSOVER_FILL_OPACITY } = await load("/src/ui/plotCanvas.ts");
  const { STACK_OPACITY } = await load("/src/stackLayers.ts");
  const dots = FILL_PATTERNS.find((pattern) => pattern.name === "dots");
  const layer = headerHatch({ fill: "stack", fill_pattern: "dots", fill_color: "#ffff00", color: "#000000" }, []);
  assert.deepEqual(layer, { color: "#ffff00", opacity: STACK_OPACITY, image: patternCssImage(dots) }, "the shading's colour and strength under its own tile");
  assert.match(layer.image, /^url\("data:image\/svg\+xml,/);
  // The strength is the shading's own: each kind's when the style names none, the style's when it does.
  const edge = headerHatch({ fill: "left", fill_pattern: "bricks", color: "#008000" }, []);
  assert.deepEqual([edge.color, edge.opacity], ["#008000", EDGE_FILL_OPACITY], "a shading with no colour of its own is the curve's, at the edge strength");
  assert.equal(headerHatch({ fill: "left", fill_pattern: "bricks", color: "#008000", fill_opacity: 0.5 }, []).opacity, 0.5);
  assert.equal(headerHatch({ fill: "curve", fill_to: "rhob ", fill_pattern: "dots", color: "#000000" }, ["NPHI", "RHOB"]).opacity, CROSSOVER_FILL_OPACITY);
  assert.deepEqual([EDGE_FILL_OPACITY, CROSSOVER_FILL_OPACITY], [0.25, 0.3]);
  // None where none is drawn.
  assert.equal(headerHatch({ fill: "stack", fill_color: "#ffff00", color: "#000000" }, []), null, "no hatch named, none shown");
  assert.equal(headerHatch({ fill: "right", fill_by: "GR", fill_pattern: "dots", color: "#000000" }, ["GR"]), null, "a shading coloured by a curve's value has none");
  assert.equal(headerHatch({ fill: "curve", fill_to: "RHOB", fill_pattern: "dots", color: "#000000" }, ["NPHI"]), null, "a shading between two curves whose reference is not in the track shades nothing");
  for (const fill of ["blocks", "flag", "none", undefined]) assert.equal(headerHatch({ fill, fill_pattern: "dots", color: "#000000" }, []), null, `${fill} has none`);

  // The header asks through that one function: a layer's own mark carries the hatch, another
  // curve gets a box at the shading's strength, and both have a size in the stylesheet. The
  // renderer and Layout properties state the two default strengths through the same constants.
  const read = async (rel) => (await readFile(new URL(rel, import.meta.url), "utf8")).replace(/\r\n/g, "\n");
  const chrome = await read("../src/ui/viewerChrome.ts");
  assert.ok(chrome.includes("const hatch = headerHatch(curve, track.curves.map((c) => c.curve_name));"), "the header asks which shading is hatched in one place");
  assert.ok(chrome.includes('swatch.classList.add("hatched");') && chrome.includes('hatchBox.className = "legend-hatch";'));
  assert.ok(chrome.includes("color-mix(in srgb, ${hatch.color} ${Math.round(hatch.opacity * 100)}%, transparent)"), "the box is drawn at the shading's strength");
  const renderer = await read("../src/LogCanvasRenderer.ts");
  assert.ok(renderer.includes("style.fill_opacity ?? EDGE_FILL_OPACITY") && renderer.includes("style.fill_opacity ?? CROSSOVER_FILL_OPACITY"));
  assert.ok((await read("../src/ui/layoutPropsDialog.ts")).includes("isCrossover ? CROSSOVER_FILL_OPACITY : solid || colourBy ? COLOUR_FILL_OPACITY : EDGE_FILL_OPACITY"), "Layout properties shows the strength each display really uses");
  const css = await read("../src/styles.css");
  // Beside a hatched shading a layer with none takes a mark of the same size.
  assert.ok(chrome.includes('swatch.classList.add("boxed");'), "a plain layer beside a hatched one is marked for the box size");
  const rule = css.slice(css.indexOf(".legend-hatch,\n.legend-dot.blocks.hatched,\n.legend-dot.blocks.boxed {"));
  assert.ok(rule.startsWith(".legend-hatch,") && /height:\s*10px/.test(rule.slice(0, rule.indexOf("}"))), "the box is tall enough for a tile of the small patterns");
});

// The Field Map fits its view to the wells whenever its pane changes size, until the user pans
// or zooms. It used to fit ONCE, at the first size the pane had, which a docked pane does not
// keep: the wells of a field sat bunched in a corner of the map. Pinned from both sides: a view
// the user has moved is not taken from them by a resize.
test("the_field_map_fits_its_pane_until_the_user_moves_the_view", async () => {
  const { mapRefitsOnResize } = await load("/src/ui/mapPanel.ts");
  assert.equal(mapRefitsOnResize(false, 47, 428), true, "an untouched view follows the pane");
  assert.equal(mapRefitsOnResize(true, 47, 428), false, "a view the user moved is theirs");
  assert.equal(mapRefitsOnResize(false, 0, 428), false, "nothing to fit to");
  assert.equal(mapRefitsOnResize(false, 47, 0), false, "a pane with no width yet");
  const source = (await readFile(new URL("../src/ui/mapPanel.ts", import.meta.url), "utf8")).replace(/\r\n/g, "\n");
  assert.ok(source.includes("if (mapRefitsOnResize(viewIsUsers, wells.length, W())) {"), "the resize observer asks the rule");
  const wheel = source.slice(source.indexOf("const onWheel ="), source.indexOf("const onKey ="));
  const pan = source.slice(source.indexOf("if (panning) {"), source.indexOf("const onUp ="));
  assert.ok(wheel.includes("viewIsUsers = true;") && pan.includes("viewIsUsers = true;"), "zooming and panning make the view the user's");
  assert.ok(source.includes('fitBtn.addEventListener("click", () => { viewIsUsers = false; fitView(); redraw(); });'), "Fit gives the view back to the map");
});

// The Field Map's info line names the wells' zone. The project stores the zone as the file
// wrote it, and the shipped example file writes "UTM 50S", so a label that always put "UTM" in
// front read "UTM UTM 50S". Pinned from both sides: a bare zone still gets its "UTM", and a zone
// that already says so is not given a second one.
test("the_field_map_names_a_zone_once_whether_or_not_the_file_wrote_utm", async () => {
  const { zoneLabel } = await load("/src/ui/mapPanel.ts");
  assert.equal(zoneLabel(["50S"]), "UTM 50S", "a bare zone is named as a UTM zone");
  assert.equal(zoneLabel(["UTM 50S"]), "UTM 50S", "a zone that already says UTM is not given a second one");
  assert.equal(zoneLabel(["utm 48N"]), "utm 48N", "whatever case the file used");
  assert.equal(zoneLabel(["UTMX"]), "UTM UTMX", "only the word UTM counts, not a name that starts with those letters");
  assert.equal(zoneLabel([]), "no zone set");
  assert.equal(zoneLabel(["50S", "49S"]), "mixed zones (50S, 49S)");
  const source = (await readFile(new URL("../src/ui/mapPanel.ts", import.meta.url), "utf8")).replace(/\r\n/g, "\n");
  assert.ok(source.includes("const zoneLbl = zoneLabel(zs);"), "the info line asks the rule");
});

// On the Field Map a name is left out where it would be drawn over one already placed: the
// wells of one pad used to carry a pile of names nobody could read. Pinned from both sides:
// names that have room are all drawn, and of two that collide the first listed is the one kept.
test("a_field_map_name_is_left_out_where_it_would_cover_another_and_the_rest_are_drawn", async () => {
  const { namesThatFit } = await load("/src/ui/mapPanel.ts");
  const box = (x, y, w = 60) => ({ x, y, w, h: 13 });
  assert.deepEqual(namesThatFit([box(0, 0), box(200, 0), box(0, 40)]), [true, true, true], "names with room are all drawn");
  assert.deepEqual(namesThatFit([box(0, 0), box(30, 5), box(200, 0)]), [true, false, true], "the second of two that collide is left out");
  assert.deepEqual(namesThatFit([box(30, 5), box(0, 0)]), [true, false], "and which one is kept follows the order given");
  assert.deepEqual(namesThatFit([box(0, 0), box(60, 0), box(0, 13)]), [true, true, true], "touching is not covering");
  assert.deepEqual(namesThatFit([box(0, 0), box(30, 5), box(80, 8)]), [true, false, true], "a name left out takes no room from the next");
  // A name is not drawn across another well's marker either: it would read as that well's.
  assert.deepEqual(namesThatFit([box(0, 0), box(200, 0)], [{ x: 220, y: 2, w: 10, h: 10 }]), [true, false], "a name over a marker is left out");
  assert.deepEqual(namesThatFit([box(0, 0)], [{ x: -12, y: 2, w: 10, h: 10 }]), [true], "its own marker, beside it, is not in its way");
  const source = (await readFile(new URL("../src/ui/mapPanel.ts", import.meta.url), "utf8")).replace(/\r\n/g, "\n");
  assert.ok(source.includes("const rank = (wl: MapWell) => (enclosed.has(wl.id) ? 0 : activeIds.has(wl.id) ? 1 : 2);"), "a selection is the last to lose its names");
  assert.ok(source.includes("hidden, zoom in"), "the pane says how many names are hidden and what to do");
});

// The ML pane names an input log set and an output log set in its Input section. Data QC, Compare
// algorithms, Apply and Distribute each sent them; Run Model did not, so a fit read the current
// values whatever the picker showed - on a field run a survey-derived TVDSS where the delivered
// one was chosen - and wrote to the default set whatever was typed. Nothing on screen said so.
// Pinned from both sides: the run request carries both, and the other four requests still do.
test("run_model_sends_the_input_and_output_log_set_the_pane_shows", async () => {
  const source = (await readFile(new URL("../src/ui/mlDialog.ts", import.meta.url), "utf8")).replace(/\r\n/g, "\n");
  const start = source.indexOf("const req: MlRequest = {");
  assert.ok(start > 0, "the Run Model request is built in one literal");
  const request = source.slice(start, source.indexOf("\n    };", start));
  assert.ok(request.includes("input_set: setPicker.inputSet(),"), "Run Model reads the set the pane names");
  assert.ok(request.includes("output_set: setPicker.outputSet(),"), "Run Model writes to the set the pane names");
  const sends = (text) => source.split(text).length - 1;
  assert.equal(sends("input_set: setPicker.inputSet(),"), 4, "Data QC, Compare, Apply and Run Model");
  assert.equal(sends("input_set: distSetPicker.inputSet(),"), 1, "Distribute has its own picker");
});

test("a_run_with_a_blind_share_draws_its_picture_once_and_lists_the_blind_wells_worst_first", async () => {
  // The picture of a blind score (crossplot, error histogram, each well's score). A well whose
  // measured values do not vary has no R2: a dash, never zero. The worst well leads, because a
  // blind score over many wells hides the one it fails in.
  const { blindWellRows } = await load("/src/ui/mlDialog.ts");
  const plot = {
    actual: [], pred: [], well: [], sampled: 0, total: 30,
    hist: { lo: -1, hi: 1, counts: [], outside: 0 },
    wells: [
      { well: "a", n: 10, r2: 0.9, rmse: 0.05, bias: 0.001 },
      { well: "b", n: 12, r2: null, rmse: 0.2, bias: -0.03 },
      { well: "c", n: 8, r2: -0.4, rmse: 0.1, bias: 0 },
    ],
  };
  const rows = blindWellRows(plot, (id) => `SANDI-${id}`);
  assert.deepEqual(rows.map((r) => r.well), ["b", "c", "a"], "highest RMSE first");
  assert.equal(rows[0].name, "SANDI-b", "named as the Wells pane names it");
  assert.equal(rows[0].r2, "—", "no R2 is a dash");
  assert.equal(rows[1].r2, "-0.4000", "a negative R2 is printed, not hidden");
  assert.equal(rows[0].bias, "-0.0300");
  assert.equal(rows[2].bias, "+0.0010", "which way a model misses is always signed");
  assert.equal(rows[1].bias, "0.0000");

  const source = (await readFile(new URL("../src/ui/mlDialog.ts", import.meta.url), "utf8")).replace(/\r\n/g, "\n");
  assert.ok(source.includes('if (picture) renderBlindPicture(host, [{ label: "", res }], nameOf);'), "a single run draws its picture");
  assert.ok(source.includes("renderResults(inner, res, nameOf, false);"), "a compared run's own result does not draw it a second time");
  assert.ok(source.includes("renderBlindPicture(host, ordered.map("), "the comparison draws one picture with a picker");
});

test("a_plots_sample_box_counts_each_row_once_inside_the_limits_or_past_the_side_it_falls_off", async () => {
  // The sample box above a plot: rows drawn over rows in all, and the rows past each axis limit on
  // the side they fall off. A missing value is no row; a row past a corner is counted once, by x.
  const { limitCounts } = await load("/src/ui/plotCanvas.ts");
  const { binnedLimitCounts } = await load("/src/ui/mlPlots.ts");
  const axis = (min, max, extra = {}) => ({ label: "", min, max, log: false, invert: false, ...extra });
  const sum = (c) => c.shown + c.left + c.right + (c.above ?? 0) + (c.below ?? 0);

  //            inside  left  right above below corner  missing-x missing-y
  const xs = [  0.5,   -1,    2,   0.5,  0.5,    2,     NaN,      0.5 ];
  const ys = [  0.5,   0.5,  0.5,   2,   -1,     2,     0.5,      NaN ];
  const c = limitCounts(xs, ys, axis(0, 1), axis(0, 1));
  assert.deepEqual(c, { shown: 1, total: 6, left: 1, right: 2, above: 1, below: 1 }, "each row once; the corner row by its x");
  assert.equal(sum(c), c.total, "what is shown and what fell off add up to every row");

  // A reversed axis: a value above the upper limit falls off the LEFT of the drawing.
  const rev = limitCounts([2], [0.5], axis(0, 1, { invert: true }), axis(0, 1));
  assert.equal(rev.left, 1, "counted on the side of the drawing it falls off");
  assert.equal(rev.right, 0);
  const revY = limitCounts([0.5], [2], axis(0, 1), axis(0, 1, { invert: true }));
  assert.equal(revY.below, 1, "the same on a reversed y: depth increasing downward");

  // A decade axis: zero and a negative value have no place and are past the low end.
  const log = limitCounts([0, -3, 10, 1e6], null, axis(1, 1000, { log: true }), null);
  assert.deepEqual(log, { shown: 1, total: 4, left: 2, right: 1, above: null, below: null }, "one data axis states no above or below");

  // A chosen population: only the named rows are counted.
  assert.equal(limitCounts(xs, ys, axis(0, 1), axis(0, 1), [0, 1]).total, 2);

  // A histogram that arrives binned: a bin is inside when its centre is, and the rows the backend
  // left out of every bin are past the ends whatever the window.
  const hist = { lo: -1, hi: 1, counts: [1, 2, 3, 4], outside: 7, below: 5, above: 2 };
  assert.deepEqual(
    binnedLimitCounts(hist, -1, 1),
    { shown: 10, total: 17, left: 5, right: 2, above: null, below: null },
    "the full window shows every binned row",
  );
  const zoomed = binnedLimitCounts(hist, -0.5, 0.5);
  assert.deepEqual([zoomed.shown, zoomed.left, zoomed.right, zoomed.total], [5, 6, 6, 17], "a narrower window moves bins to the sides, never out of the total");

  // Every plot that draws rows against limits draws the box, and the ML pictures state no count
  // as a sentence.
  const read = async (p) => (await readFile(new URL(`../src/ui/${p}`, import.meta.url), "utf8")).replace(/\r\n/g, "\n");
  for (const panel of ["crossplotPanel.ts", "histogramPanel.ts", "pickettPanel.ts", "resultsQcPanel.ts", "cutoffDialog.ts", "sandiminDialog.ts", "mlPlots.ts"]) {
    assert.match(await read(panel), /drawSampleBox\(/, `${panel} draws the sample box`);
  }
  const ml = await read("mlDialog.ts");
  assert.ok(!/samples drawn|beyond the axis, not drawn|of \$\{res\.blind_total/.test(ml), "no count is written as a sentence under an ML plot");
  assert.match(await read("mlPlots.ts"), /attachZoomPan\(/, "an ML plot's scale is adjustable like every other plot's");

  // The plots the tool panes draw themselves: the calibration scatter, the flow units, the
  // saturation-height and the capillary-pressure fits state their counts the same way and zoom
  // through the one shared wiring; Monte Carlo's histogram states its count.
  for (const panel of ["fitScatter.ts", "hfuDialog.ts", "shfDialog.ts", "thomeerDialog.ts", "monteCarloDialog.ts"]) {
    assert.match(await read(panel), /drawSampleBox\(/, `${panel} draws the sample box`);
  }
  for (const panel of ["hfuDialog.ts", "shfDialog.ts", "thomeerDialog.ts"]) {
    const text = await read(panel);
    assert.match(text, /attachPlot\(/, `${panel} zooms through the shared wiring`);
    assert.ok(!/getContext\("2d"\)/.test(text), `${panel} draws on the shared plot canvas, not on a context of its own`);
  }
  assert.match(await read("fitScatter.ts"), /attachZoomPan\(/, "a calibration scatter's scale is adjustable");

  // The window a plot opens on. On a decade axis only a value above zero has a place, and the
  // room either side is a share of a decade; with nothing to place there is no window.
  const { openingLimits } = await load("/src/ui/plotCanvas.ts");
  const near = (got, want, what) => assert.ok(Math.abs(got - want) < 1e-9, `${what}: got ${got}, want ${want}`);
  const linear = openingLimits([2, NaN, 12, 7], false, 0.1);
  near(linear[0], 1, "a tenth of the span below the smallest");
  near(linear[1], 13, "a tenth of the span above the largest");
  const decade = openingLimits([0, -5, 1, 100, NaN], true, 0.5);
  near(Math.log10(decade[0]), -0.5, "half a decade below the smallest value above zero");
  near(Math.log10(decade[1]), 2.5, "half a decade above the largest");
  assert.equal(openingLimits([0, -1, NaN], true), null, "nothing above zero has no place on a decade axis");
  assert.equal(openingLimits([], false), null, "no value, no window");
  const one = openingLimits([5, 5], false);
  assert.ok(one[0] < 5 && one[1] > 5, "one value still gets a window round it");
  // With no room asked for, the limits are the values themselves. Worked back from a logarithm
  // the lower limit can come out a hair above the smallest value, and the sample on the limit is
  // then counted as past it while it is drawn in the first bar - seen on real core plugs.
  const awkward = [0.069, 0.3, 17.578];
  assert.deepEqual(openingLimits(awkward, true, 0), [0.069, 17.578], "the smallest and the largest, untouched");
  const edge = openingLimits(awkward, true, 0);
  const onEdge = limitCounts(awkward, null, axis(edge[0], edge[1], { log: true }), null);
  assert.deepEqual([onEdge.shown, onEdge.left, onEdge.right], [3, 0, 0], "a value on the limit is inside");
  assert.deepEqual(openingLimits([2, 12], false, 0), [2, 12], "and on a plain axis too");

  // SandiMin's reconstruction scatter sets a rebuilt log against the log it rebuilds. The two
  // are paired by depth: a log that starts two samples higher is not read two samples off.
  const { pairByDepth } = await load("/src/ui/plotCanvas.ts");
  const logDepth = [98, 99, 100, 101, 102, 103];
  const logValue = [9.8, 9.9, 10, NaN, 10.2, 10.3];
  const rebuiltDepth = [100, 101, 102, 104];
  const rebuiltValue = [1.0, 1.1, 1.2, 1.4];
  assert.deepEqual(pairByDepth(logDepth, logValue, rebuiltDepth, rebuiltValue), [[10, 10.2], [1.0, 1.2]], "same depth only; a missing value and a depth one curve lacks give no pair");
  assert.notDeepEqual(pairByDepth(logDepth, logValue, rebuiltDepth, rebuiltValue)[0], [9.8, 9.9], "never the first values by position");
  const recon = await read("sandiminDialog.ts");
  assert.match(recon, /pairByDepth\(measC\.depth, measC\.value, recC\.depth, recC\.value\)/, "the reconstruction scatter pairs by depth");
  assert.ok(!/getCurveData/.test(recon), "and reads its two curves whole, not through a read that refuses a unit it cannot type");
});

test("a_pane_keeps_its_notes_and_record_lines_off_its_face_and_its_help_lists_the_notes", async () => {
  // Jauhar, 2027-01-01, with three screenshots: a crossplot carrying a range line, a paragraph of
  // instructions and two statistics records; a Pickett pane the same; a paragraph under Flow
  // Units. "lot of narration we dont need in the main ui, delete em or if that very2 important
  // keep straight forward or move it to help guide".
  const read = async (p) => (await readFile(new URL(`../src/${p}`, import.meta.url), "utf8")).replace(/\r\n/g, "\n");
  const css = await read("styles.css");
  const rule = (selector) => {
    const at = css.indexOf(selector);
    assert.ok(at >= 0, `the stylesheet states ${selector}`);
    return css.slice(at, css.indexOf("}", at));
  };
  // One rule keeps every note off a pane, and one keeps a plot's record lines behind Sources.
  assert.match(rule(".pane-note,"), /display:\s*none/, "a note is not shown on a pane");
  assert.match(rule(":root:not([data-show-sources]) .plot-record"), /display:\s*none/, "a plot's record lines follow the Sources switch");

  // The notes are still built - that is what the pane's Help reads - and are listed there.
  const workspace = await read("ui/workspace.ts");
  assert.match(workspace, /querySelectorAll<HTMLElement>\("\.pane-note, \.ml-norm-why"\)/, "the Help reads the notes the pane holds");
  assert.match(workspace, /for \(const note of paneNotes\(panel\)\)/, "and lists each of them");

  // The three texts of the screenshots are notes now, not lines of the pane.
  const noteWith = (source, words) => {
    const at = source.indexOf(words);
    assert.ok(at >= 0, `the text is still built: ${words}`);
    const before = source.slice(Math.max(0, at - 700), at);
    return /className = "[^"]*\bpane-note\b[^"]*";[^;]*(?:;[^;]*){0,6}$/.test(before) || /paneNote\($/.test(before.trimEnd());
  };
  assert.ok(noteWith(await read("ui/crossplotPanel.ts"), "Drag the ringed handle to set the X/Y parameters"), "the crossplot's instructions are a note");
  assert.ok(noteWith(await read("ui/pickettPanel.ts"), "Click TWO points along the water-bearing"), "the Pickett instructions are a note");
  assert.ok(noteWith(await read("ui/hfuDialog.ts"), "Clusters the core"), "the flow-unit explanation is a note");

  // The other side: the record is still made, and is on the plot when Sources is on. Each main
  // plot draws its range note and its count line only where the switch says so, and its
  // statistics record carries the class the stylesheet rule reads.
  for (const panel of ["crossplotPanel.ts", "histogramPanel.ts", "pickettPanel.ts"]) {
    const source = await read(`ui/${panel}`);
    assert.match(source, /if \(recordsShown\(\)\) plot\.drawTopNote\(formatAxisRangeSummary\(/, `${panel}: the range note follows the switch`);
    assert.match(source, /if \(recordsShown\(\)\) plot\.ctx\.fillText\(\s*`?\$?\{?formatPlotRangePolicySummary|if \(recordsShown\(\)\) plot\.ctx\.fillText\(\s*formatPlotRangePolicySummary/, `${panel}: the count line follows the switch`);
    assert.match(source, /statisticsInfo\.className = "modal-hint plot-record"/, `${panel}: the statistics record follows the switch`);
    assert.match(source, /formatPlotStatisticsRecord\(/, `${panel}: and the record is still built`);
  }
  const canvas = await read("ui/plotCanvas.ts");
  assert.match(canvas, /hasAttribute\("data-show-sources"\)/, "the switch is the application's one Sources switch");
  assert.match(canvas, /addEventListener\("sandibumi:sources-shown", redraw\)/, "and a plot is drawn again when it is flipped");
  // The sample box is not a record line: it is drawn whatever the switch says.
  assert.ok(!/recordsShown\(\)\)[^\n]*drawSampleBox/.test(await read("ui/crossplotPanel.ts")), "the sample box is always drawn");

  // The Help of a pane links to the pane's chapter of the guidebook. A link to a chapter that
  // was never written would open nothing, so every chapter a pane names has to be in the book's
  // sources; and the plot panes, whose notes moved to Help, each name one.
  const guide = workspace.slice(workspace.indexOf("PANEL_GUIDE: Record<string, string> = {"));
  const linked = [...guide.slice(0, guide.indexOf("};")).matchAll(/(\w+): "(tool_[a-z_]+)"/g)].map((m) => [m[1], m[2]]);
  assert.ok(linked.length >= 40, `the panes name their chapters: ${linked.length}`);
  for (const [kind, chapter] of linked) {
    await assert.doesNotReject(readFile(new URL(`../docs/guide/chapters/${chapter}.html`, import.meta.url), "utf8"), `${kind} links to ${chapter}, which is not written`);
  }
  for (const kind of ["crossplot", "histogram", "pickett", "hfu", "shf", "thomeer", "multimin", "ml"]) {
    assert.ok(linked.some(([k]) => k === kind), `${kind} has a chapter to link to`);
  }
  assert.match(workspace, /openModuleGuide\(chapter\)/, "the link opens that chapter");

  // A module pane, measured on the running application on 2027-01-01 (all 52 panes opened one by
  // one): 129 output labels ran to a sentence, some ending in an internal role tag, a sentence
  // sat under RUN ON in every pane, and an empty read-only "precondition flag" field was shown
  // where no run writes that flag. An output's label is a few words; the rest is its tooltip.
  const { shortOutputLabel } = await load("/src/ui/moduleDialog.ts");
  assert.equal(shortOutputLabel("PHIE from density (unlimited)"), "PHIE from density (unlimited)", "a short description is the label as it is");
  assert.equal(shortOutputLabel("Why each sample has a value or has none: 0 COMPUTED, 1 MISSING_INPUT, 2 MASKED_INPUT"), "Why each sample has a value or has none", "a list of codes is the tooltip's");
  assert.equal(shortOutputLabel("1 where N-D VSH is unreliable (off-model, or diverges from GR VSH)"), "1 where N-D VSH is unreliable", "a long description stops at its first bracket");
  const pane = await read("ui/moduleDialog.ts");
  assert.match(pane, /label\.textContent = shortOutputLabel\(arg\.desc \|\| arg\.name\);/, "the pane labels an output by its short name");
  assert.match(pane, /label\.title = `\$\{full\.join\(" — "\)\}\. Declared as \$\{arg\.name\}\.`;/, "and keeps the whole description, unit and role in the tooltip");
  assert.ok(!/label\.textContent \+= ` — POR/.test(pane), "no role tag is written on the face");
  assert.match(rule(".module-output-label[hidden]"), /display:\s*none/, "a hidden output row is not shown");
  const scope = await read("ui/wellScope.ts");
  assert.match(scope, /if \(resolveIds\(\)\.length === 0\) \{\s*const hint = document\.createElement\("div"\);/, "the RUN ON sentence is shown only where no well is in scope");
});

test("a_cluster_table_names_the_curve_its_ids_are_numbered_by_and_lists_curves_in_the_runs_order", async () => {
  // Cluster ids are numbered by the ascending mean of the run's FIRST input. Each row holds its
  // curves as an object whose keys arrive in alphabetical order, so the table alone cannot say
  // which curve was first: a run on GRN, DT_CLEAN, RHOB_CLEAN was captioned "ascending DT_CLEAN"
  // over ids that ran from low gamma ray to high. The run now sends its own order.
  const { renderClusterTable } = await load("/src/ui/mlDialog.ts");
  const cell = (mean) => ({ mean, p10: mean - 1, p90: mean + 1 });
  const stats = [
    { cluster: 0, n: 70, curves: { DT_CLEAN: cell(135), GRN: cell(83), RHOB_CLEAN: cell(2.1) } },
    { cluster: 1, n: 30, curves: { DT_CLEAN: cell(97), GRN: cell(150), RHOB_CLEAN: cell(2.48) } },
  ];
  // The table writes a cluster's number as a text node beside its colour swatch.
  document.createTextNode = (text) => ({ textContent: String(text) });
  const parts = (metrics) => {
    const host = document.createElement("div");
    renderClusterTable(host, stats, metrics);
    const box = host.children[0];
    const caption = box.children[0].textContent;
    const table = box.children.find((c) => c.tagName === "TABLE");
    const heads = table.children[0].children[0].children.map((th) => th.textContent);
    return { caption, heads };
  };
  const told = parts({ cluster_curves: ["GRN", "DT_CLEAN", "RHOB_CLEAN"] });
  assert.match(told.caption, /numbered by ascending GRN /);
  assert.deepEqual(told.heads, ["Cluster", "Samples", "GRN", "DT_CLEAN", "RHOB_CLEAN"]);
  // A result that does not say (an older one) names no curve rather than the wrong one.
  const untold = parts({});
  assert.match(untold.caption, /numbered by ascending the first input curve /);
  assert.doesNotMatch(untold.caption, /ascending DT_CLEAN/);
});

test("a_classifiers_accuracy_is_read_against_the_constant_answer_and_says_when_it_is_not_above_it", async () => {
  // On an uneven target accuracy cannot be read alone. Found on a field run: a coal flag at 1.6 %
  // of the rows, five classifiers at 0.96 to 0.97 on blind wells under the sentence "the fit
  // travels", every one of them BELOW answering "no coal" at every depth (0.9728), and finding
  // between 2 % and 23 % of the coal. Pinned from both sides: a model above the constant answer
  // must not be told it says nothing.
  const { classifierReading } = await load("/src/ui/mlDialog.ts");
  const below = classifierReading(
    { accuracy_blind: 0.9716, accuracy_trivial_blind: 0.9728, commonest_class: 0, found_blind: { 0: [135289, 135723], 1: [264, 3796] } },
    "blind",
    "the blind wells",
  );
  assert.equal(below.below, true);
  assert.match(below.text, /Answering class 0 at every depth scores 0\.9728 on the blind wells\./);
  assert.match(below.text, /scores 0\.9716, which is not above that, so its accuracy says nothing here/);
  assert.match(below.text, /class 1 264 of 3,796 \(7\.0 %\)/);
  const above = classifierReading(
    { accuracy_blind: 0.991, accuracy_trivial_blind: 0.9728, commonest_class: 0, found_blind: { 0: [135600, 135723], 1: [2900, 3796] } },
    "blind",
    "the blind wells",
  );
  assert.equal(above.below, false);
  assert.match(above.text, /scores 0\.0182 above that/);
  assert.doesNotMatch(above.text, /says nothing/);
  // A run that does not state the constant answer (an older result) gets no reading at all.
  assert.equal(classifierReading({ accuracy_blind: 0.97 }, "blind", "the blind wells"), null);
});

test("the_page_header_document_is_read_with_every_missing_part_empty_and_a_logo_keeps_its_proportions", async () => {
  // The Composite pane keeps the project's lines and logos for a printed page in one document.
  // A project that never set one, and a document that cannot be read, give the empty header.
  // Pinned from both sides: a logo with no bytes is left out, no more logos are kept than the
  // well block carries, and a picture is stored in its own proportions and never enlarged.
  const { readPrintHeader, logoSize, MAX_LOGOS } = await load("/src/ui/compositeDialog.ts");
  const empty = { company: "", project: "", author: "", logos: [] };
  assert.deepEqual(readPrintHeader(null), empty);
  assert.deepEqual(readPrintHeader("not json"), empty);
  const logo = { name: "a.png", mime: "image/jpeg", width: 10, height: 5, data: "AAAA" };
  const read = readPrintHeader(JSON.stringify({ company: "Sandi Energy", author: 7, logos: [logo, { ...logo, data: "" }, logo, logo] }));
  assert.equal(read.company, "Sandi Energy");
  assert.equal(read.author, "", "a line that is not text is no line");
  assert.equal(read.logos.length, MAX_LOGOS);
  assert.ok(read.logos.every((l) => l.data === "AAAA"));
  assert.deepEqual(logoSize(1200, 720), { width: 600, height: 360 });
  assert.deepEqual(logoSize(200, 50), { width: 200, height: 50 });
});

test("a_shading_to_a_fixed_value_is_read_through_one_function_and_is_keyed_without_a_reference_curve", async () => {
  // A quality curve is shaded from 1, not from a track edge and not from another curve. The
  // screen asks whether a shading has a fixed value through one function, as the print does
  // (`CurveStyle::baseline`). Pinned from both sides: zero is a value, a fixed value on another
  // kind of shading is not read, and a shading that names neither a value nor a curve of the
  // track is not keyed in the header.
  const { fillBaseline, headerHatch } = await load("/src/fillPatterns.ts");
  assert.equal(fillBaseline({ fill: "curve", fill_base: 1 }), 1);
  assert.equal(fillBaseline({ fill: "curve", fill_base: 0 }), 0);
  assert.equal(fillBaseline({ fill: "left", fill_base: 1 }), null);
  assert.equal(fillBaseline({ fill: "curve" }), null);
  assert.equal(fillBaseline({ fill: "curve", fill_base: Number.NaN }), null);
  assert.ok(headerHatch({ fill: "curve", fill_base: 1, fill_pattern: "dots", color: "#000000" }, ["SM_QUALITY"]));
  assert.equal(headerHatch({ fill: "curve", fill_pattern: "dots", color: "#000000" }, ["SM_QUALITY"]), null);
  // The renderer builds the reference from the curve's own depths and scale, as the print does.
  const renderer = await readFile(new URL("../src/LogCanvasRenderer.ts", import.meta.url), "utf8");
  assert.match(renderer, /const base = fillBaseline\(style\);/);
  assert.match(renderer, /new Float32Array\(own\.depth\.length\)\.fill\(base\)/);
});

test("a_saved_classifiers_row_reads_its_blind_accuracy_against_the_constant_answer", async () => {
  // The row a saved model is applied from showed a green "blind accuracy 0.97" for a classifier
  // that scores below answering the commonest class at every depth. Pinned from both sides: a
  // model above the constant answer, and a regression, keep the tag they had.
  const { blindTagReading } = await load("/src/ui/mlDialog.ts");
  const blind = { performed: true, metric: "accuracy", value: 0.9706 };
  // A model saved before the blind record held the constant answer: read from the run's metrics.
  const older = blindTagReading(JSON.stringify({ blind, accuracy_trivial_blind: 0.9757 }));
  assert.equal(older.below, true);
  assert.equal(older.grade, "weak");
  assert.equal(older.text, "blind accuracy 0.9706, not above the constant answer 0.9757");
  const newer = blindTagReading(JSON.stringify({ blind: { ...blind, constant_answer: 0.9757 } }));
  assert.equal(newer.text, older.text);
  const above = blindTagReading(JSON.stringify({ blind: { ...blind, value: 0.991, constant_answer: 0.9757 } }));
  assert.deepEqual(above, { text: "blind accuracy 0.99", grade: "good", below: false });
  const regression = blindTagReading(JSON.stringify({ blind: { performed: true, metric: "R2", value: 0.88 }, accuracy_trivial_blind: 0.99 }));
  assert.deepEqual(regression, { text: "blind R2 0.88", grade: "good", below: false });
  assert.equal(blindTagReading(JSON.stringify({ blind: { performed: false } })), null);
});

test("a_class_with_a_name_is_shown_by_its_name_and_a_class_without_one_by_its_number", async () => {
  // A formation curve holds a number per depth, and the project holds a name for each number.
  // The log view's key and readout and the crossplot's legend show the name. Pinned from both
  // sides: a class curve with no names (a facies) gets no key and reads as its number, and a
  // number the list does not name is never given a neighbour's name.
  const { classKey, classText, classesPresent } = await load("/src/ui/classLabels.ts");
  const labels = { labels: ["MENTARI", "LESTARI", "PURNAMA"], stale: false };
  const values = new Float32Array([2, 2, NaN, 0, 2]);
  assert.deepEqual(classesPresent(values), [0, 2], "a missing sample is not a class");
  assert.deepEqual(classKey(values, labels), { rows: [{ code: 0, label: "MENTARI" }, { code: 2, label: "PURNAMA" }], stale: false },
    "only the classes this well holds are keyed");
  assert.equal(classKey(values, null), null, "a class curve with no names has no key");
  assert.equal(classKey(new Float32Array([7, 9]), labels), null, "classes the list does not name give no key");
  assert.equal(classText(2, labels.labels), "2 · PURNAMA");
  assert.equal(classText(7, labels.labels), null, "no name for 7, so it reads as a number");
  assert.equal(classText(1.5, labels.labels), null, "a value between two classes is neither");
  assert.equal(classText(2, null), null);

  const { buildClassKey, renderReadout } = await load("/src/ui/viewerChrome.ts");
  const key = buildClassKey({ rows: [{ code: 0, label: "MENTARI" }, { code: 2, label: "PURNAMA" }], stale: true });
  assert.equal(key.children[0].className, "class-key-stale", "names that may not fit say so first");
  assert.match(key.children[0].textContent, /Run Formation Code on this well again/);
  assert.deepEqual(key.children.slice(1).map((row) => row.children[1].textContent), ["MENTARI", "PURNAMA"]);
  assert.notEqual(key.children[1].children[0].style.background, key.children[2].children[0].style.background, "each class in its own colour");
  assert.equal(buildClassKey({ rows: [{ code: 0, label: "MENTARI" }], stale: false }).children.length, 1, "no note when the names fit");

  const host = document.createElement("div");
  renderReadout(host, 1500, [{ curveName: "FORMATION", value: 2 }, { curveName: "GR", value: 2 }], undefined, undefined, undefined,
    new Map([["FORMATION", labels.labels]]));
  const items = host.children.slice(1).map((item) => item.textContent);
  assert.equal(items[0], "FORMATION: 2 · PURNAMA");
  assert.doesNotMatch(items[1], /PURNAMA/, "a curve that is not a class curve reads as it always did");
});

// In the log view's track header, neighbours drawn on one scale and axis share ONE scale line
// under their names, as they do in print (`composite.rs::scale_runs`): every layer of a mineral
// column used to carry a line of its own that said "stacked", 26 lines for 13 minerals. And a
// header is exactly as wide as the track under it. Pinned from both sides: a header that gave
// every curve its own line, and one that put a whole track under one line, both fail.
test("neighbours_on_one_scale_share_one_scale_line_in_the_track_header_and_a_header_is_as_wide_as_its_track", async () => {
  const { headerRuns, pointRuns, headerListsValues } = await load("/src/ui/viewerChrome.ts");
  const { appState } = await load("/src/state.ts");
  const curve = (curve_name, min, max, more = {}) => ({ curve_name, color: "#000000", min, max, ...more });
  const shape = (runs) => runs.map((run) => [run.curves, run.line.kind === "scale" ? [run.line.min, run.line.max, run.line.log, run.line.targets] : run.line.text]);

  // A stack is one quantity on its FIRST layer's ends, whatever a later layer's own say; a line
  // on the same ends and axis joins it; the same ends on another axis are another scale.
  const column = {
    title: "Volumes", scale_type: "linear",
    curves: [
      curve("VOL_QUARTZ", 0, 1, { fill: "stack" }), curve("VOL_CALCITE", 0, 5, { fill: "stack" }), curve("VOL_CLAY", 0, 1, { fill: "stack" }),
      curve("PHIE", 0, 1), curve("SW", 0, 1, { scale: "log" }), curve("GR", 0, 150),
    ],
  };
  assert.deepEqual(shape(headerRuns(column)), [
    [[0, 1, 2, 3], [0, 1, false, [0, 3]]],
    [[4], [0, 1, true, [4]]],
    [[5], [0, 150, false, [5]]],
  ], "three layers and a line share one line; an edit of it reaches the first layer and the line, never a later layer");
  // A layer listed after another curve is still on the first layer's scale.
  const split = { title: "T", scale_type: "linear", curves: [curve("A", 0, 1, { fill: "stack" }), curve("GR", 0, 150), curve("B", 0, 9, { fill: "stack" })] };
  assert.deepEqual(shape(headerRuns(split)), [[[0], [0, 1, false, [0]]], [[1], [0, 150, false, [1]]], [[2], [0, 1, false, [0]]]]);
  // Curves on their own scales each keep their own line.
  const mixed = { title: "T", scale_type: "linear", curves: [curve("GR", 0, 150), curve("SP", -160, 40), curve("CALI", 6, 16)] };
  assert.deepEqual(headerRuns(mixed).map((run) => run.curves), [[0], [1], [2]], "no curve borrows a neighbour's scale");
  // A log track: its curves are on the track's axis unless one names its own.
  const gas = { title: "Gas", scale_type: "log", curves: [curve("C1", 1, 1e5), curve("C2", 1, 1e5), curve("TG", 1, 1e5, { scale: "linear" })] };
  assert.deepEqual(shape(headerRuns(gas)), [[[0, 1], [1, 1e5, true, [0, 1]]], [[2], [1, 1e5, false, [2]]]]);

  // Flags and class curves have no scale: neighbours share a note, and a class curve with a key
  // of names stands alone, because its key follows its own row.
  const flags = { title: "F", scale_type: "linear", curves: [curve("COAL", 0, 1, { fill: "flag" }), curve("ORG", 0, 1, { fill: "flag" }), curve("FACIES", 0, 9, { fill: "blocks" }), curve("FORMATION", 0, 9, { fill: "blocks" })] };
  assert.deepEqual(shape(headerRuns(flags)), [[[0, 1], "flag"], [[2, 3], "class blocks"]]);
  assert.deepEqual(shape(headerRuns(flags, undefined, (c) => c.curve_name === "FORMATION")), [[[0, 1], "flag"], [[2], "class blocks"], [[3], "class blocks"]]);

  // Two curves share a line only where their ends are the same AS SHOWN: a temperature is shown
  // in the display unit, so the same stored ends are two scales while the display converts one.
  const warm = { title: "T", scale_type: "linear", curves: [curve("TEMP", 0, 100), curve("GR", 0, 100)] };
  const unitOf = (c) => (c.curve_name === "TEMP" ? "degC" : undefined);
  const was = appState.displayTempUnit.get();
  try {
    appState.displayTempUnit.set("degC");
    assert.deepEqual(headerRuns(warm, unitOf).map((run) => run.curves), [[0, 1]]);
    appState.displayTempUnit.set("degF");
    assert.deepEqual(headerRuns(warm, unitOf).map((run) => run.curves), [[0], [1]], "32 to 212 and 0 to 100 are not one scale");
  } finally {
    appState.displayTempUnit.set(was);
  }

  // Point series: neighbours on the same ends share a line; a series shown as text states none.
  const core = { title: "Core", kind: "point_data", scale_type: "linear", curves: [], points: [
    { source: "core", item: "CGD", color: "#000", min: 2.5, max: 3 }, { source: "core", item: "GD", color: "#000", min: 2.5, max: 3 },
    { source: "aux", item: "DST", color: "#000", min: 0, max: 1, display: "text" }, { source: "core", item: "CPOR", color: "#000", min: 0, max: 0.6 },
  ] };
  assert.deepEqual(pointRuns(core), [{ points: [0, 1], scale: [2.5, 3] }, { points: [2], scale: null }, { points: [3], scale: [0, 0.6] }]);
  // Over the curves of a curve track a series is always points, so it always has a scale.
  assert.deepEqual(pointRuns({ ...core, kind: "curves" }).map((run) => run.scale), [[2.5, 3], [0, 1], [0, 0.6]]);

  // What a header lists by value decides whether a narrow one is titled up its height.
  assert.equal(headerListsValues(flags), false, "flags and unnamed classes list nothing");
  assert.equal(headerListsValues(flags, (c) => c.curve_name === "FORMATION"), true, "a key of names is a list");
  assert.equal(headerListsValues(mixed), true);
  assert.equal(headerListsValues({ title: "DST", kind: "point_data", scale_type: "linear", curves: [], points: [core.points[2]] }), false, "text labels list nothing");
  assert.equal(headerListsValues(core), true);
  assert.equal(headerListsValues({ title: "TVDSS", kind: "depth", scale_type: "linear", curves: [] }), true, "a depth scale is never titled up");

  // The header is built from those runs, and an edit of a shared line reaches every curve of it.
  const read = async (rel) => (await readFile(new URL(rel, import.meta.url), "utf8")).replace(/\r\n/g, "\n");
  const chrome = await read("../src/ui/viewerChrome.ts");
  assert.ok(chrome.includes("for (const run of headerRuns(track, unitOf, (c) => !!keyOf(c))) {") && chrome.includes("for (const run of pointRuns(track)) {"), "the header is built run by run");
  assert.ok(chrome.includes("for (const curve of curves) curve[key] = storedValue(v, unitOf(curve));"), "a typed end is stored in every curve the line is the scale of, each in its own unit");
  const commit = chrome.slice(chrome.indexOf("const commit = () => {"), chrome.indexOf('input.addEventListener("blur", commit);'));
  assert.ok(commit.indexOf("const before = structuredClone(layout);") > 0 && commit.indexOf("const before = structuredClone(layout);") < commit.indexOf("curve[key] = storedValue") && commit.includes("callbacks.onUndoableEdit?.(before,"), "one typed value is one undo step, snapshotted before it is stored");
  assert.ok(!chrome.includes('"stacked"'), "no layer carries a line of its own that says stacked");
  assert.ok(chrome.includes('if (!headerListsValues(track, (c) => !!keyOf(c))) header.classList.add("lists-nothing");'));
  assert.ok(chrome.includes('counts.className = "track-header-depth";'), "the cell over the depth axis says what the axis counts in");

  // A header shares the width by weight alone, as the tracks do: no padding and no border of its
  // own. A narrow header that lists nothing is titled up its height, and points are diamonds.
  const css = await read("../src/styles.css");
  const rule = (selector) => { const at = css.indexOf(`\n${selector} {\n`); assert.ok(at >= 0, `${selector} has a rule`); return css.slice(at, css.indexOf("\n}\n", at)); };
  const header = rule(".track-header");
  assert.ok(/min-width:\s*0;/.test(header) && /container-type:\s*inline-size;/.test(header));
  assert.ok(!/\bpadding/.test(header) && !/\bborder(-right|-left)?:/.test(header), "a header with padding or a border of its own is wider than its share");
  const upright = css.slice(css.indexOf("@container (max-width: 56px) {"));
  assert.ok(upright.startsWith("@container") && /\.track-header\.lists-nothing \.track-header-title \{[^}]*writing-mode:\s*vertical-rl;/.test(upright));
  assert.ok(/\.track-header\.lists-nothing \.legend-name,\s*\.track-header\.lists-nothing \.scale-line \{\s*display:\s*none;/.test(upright), "the marks stay, the cut name and the note go");
  assert.ok(/transform:\s*rotate\(45deg\);/.test(rule(".legend-dot.points")), "a point series is marked by a diamond");
  assert.ok(/display:\s*contents;/.test(rule(".track-headers.compact .curve-entry")), "in compact mode each name is a chip of its own");
});

// The title cells of the log view's track headers are ONE height, the tallest title's, as the
// rule under the titles is at one height in print (`composite.rs::header_band`): under a
// one-line title the names started higher than under the two-line title beside it. Pinned from
// both sides: titles left at their own heights fail the first check, and a cell that kept an
// earlier measurement fails the second, where the wrapped title has gone back to one line.
test("the_rule_under_the_track_titles_is_at_one_height_set_by_the_longest_title_of_the_layout", async () => {
  const { equalizeTitleCells } = await load("/src/ui/viewerChrome.ts");
  // A title is as tall as its own lines, or as its minimum height where that is more - what a
  // browser reports for it.
  const title = (lines, upright = false) => ({
    lines, upright, style: { minHeight: "" },
    get offsetHeight() { return Math.max(this.lines * 13 + 2, parseInt(this.style.minHeight) || 0); },
  });
  const across = (t) => !t.upright;
  const heights = (row) => row.map((t) => t.style.minHeight);

  // One-line titles beside a two-line one: every cell is the two-line title's height. A title
  // written up its header takes no line across: it is not measured and not changed.
  const mixed = [title(1), title(2), title(1), title(7, true)];
  equalizeTitleCells(mixed, across);
  assert.deepEqual(heights(mixed), ["28px", "28px", "28px", ""]);
  assert.ok(mixed.slice(0, 3).every((t) => t.offsetHeight === 28), "the names under every title start at one height");

  // The pane is made wider and the long title fits on one line again: the cells follow it down.
  mixed[1].lines = 1;
  equalizeTitleCells(mixed, across);
  assert.deepEqual(heights(mixed), ["15px", "15px", "15px", ""], "an earlier measurement is not kept");

  // Every title on one line: each cell is the height its title already had, so nothing moves.
  const plain = [title(1), title(1)];
  equalizeTitleCells(plain, across);
  assert.ok(plain.every((t) => t.offsetHeight === 15));
  // A pane that is not in the page has nothing to measure and is left alone.
  const detached = [{ style: { minHeight: "" }, offsetHeight: 0 }, { style: { minHeight: "" }, offsetHeight: 0 }];
  equalizeTitleCells(detached, across);
  assert.deepEqual(heights(detached), ["", ""]);

  // It is measured when the headers are built and again when the pane changes size, because a
  // title wraps by its track's width.
  const read = async (rel) => (await readFile(new URL(rel, import.meta.url), "utf8")).replace(/\r\n/g, "\n");
  const chrome = await read("../src/ui/viewerChrome.ts");
  const built = chrome.slice(chrome.indexOf("export function renderTrackHeaders("), chrome.indexOf("export function equalizeTitleCells("));
  assert.ok(built.includes('equalizeTitleCells(container.querySelectorAll<HTMLElement>(".track-header-title"));'));
  const panel = await read("../src/ui/logViewPanel.ts");
  const resized = panel.slice(panel.indexOf("this.resizeObserver = new ResizeObserver(() => {"), panel.indexOf("this.resizeObserver.observe(body);"));
  assert.ok(resized.includes('equalizeTitleCells(this.headersEl.querySelectorAll<HTMLElement>(".track-header-title"));'));
});
