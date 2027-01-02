# SandiBumi — Petrophysical Software Engine

> **SandiBumi** (formerly *Arshilla*) — the project folder on disk is still `D:\XX. SandiBumi`; only the
> product/branding was renamed. The compiled binary is now `sandibumi.exe`, bundle id `com.sandibumi.petro`.

Desktop application for multi-well (2000+) petrophysical log analysis. Stack: **Tauri (Rust) + DuckDB (embedded, bundled) + TypeScript/WebGPU**.

**This file is the single authoritative home for every working rule and contract in this repository.**
`AGENTS.md` and `.cursorrules` are pointers at it, not copies — they used to be copies, and by
2026-08-06 `AGENTS.md` had fallen 383 lines behind while `.cursorrules` had never carried rules 6–11
at all, so an agent could break a contract it had never been shown. Both files read as authoritative,
which is what made the drift silent. Add a rule HERE and nowhere else.

## Critical implementation rules

1. **Data storage**: optimize DuckDB queries for columnar reading. Use compressed binary blobs or `LIST` types for array logs (NMR, waveforms).
2. **Missing values**: never use `Option<f32>` for continuous logs. Missing data is strictly `f32::NAN`, so matrix arithmetic stays branch-free.
3. **Serialization & IPC**: never pass raw data arrays over Tauri's IPC bridge as JSON strings. Convert `Vec<f32>` matrices to raw bytes with `bytemuck`, return `Vec<u8>`, and cast to `Float32Array` on the frontend.
4. **Concurrency**: `rayon` for CPU-bound cell/well-parallel work; `tokio` for background async scheduling (long-running inversions, I/O).
5. **Code delivery**: concise, modular, production-speed-focused. Do not pad a change with ceremonial coverage — a test that only restates the code it calls proves nothing and still has to be maintained. **A contract stated in this file gets exactly one named test that pins it**, and the name is the sentence it pins (`a_none_in_a_zone_batch_clears_the_row_instead_of_writing_zero`); where a rule could be satisfied by a lazier implementation, pin it from BOTH sides so neither alone would pass. A test whose subject needs an optional package (Pillow, scipy, scikit-learn, openpyxl) is `#[ignore]`d so the green gate can never depend on it, and a fixture test reads its data through `SANDIBUMI_FIELD_FIXTURES` and skips with a printed reason when unset. **A brace inside a comment or a string counts.** `core_ancestry_tests::production_rust` separates production code from `#[cfg(test)]` code by counting `{` and `}` textually, so an unbalanced brace anywhere inside a test module - a `"\n}"` needle, a brace drawn in a comment - ends the skip early and leaks the rest of that module into the production scan, which then reports violations at lines nobody changed. Keep any brace you write inside a test balanced, or say it in prose. The suite under `src-tauri/` is that record — it is what "Pinned by" means everywhere below, and it is not coverage for its own sake.
6. **Writes are whitelisted**: the frontend never sends SQL for writes — only explicit commands (`db.rs` `TABLE_SPECS` + update fns). The SQL Query panel is read-only (SELECT/WITH only).
7. **Python equations run as a SUBPROCESS** (`python_engine.rs`), never PyO3/embedded — a missing Python must never stop the app from launching. Discovery: `SANDIBUMI_PYTHON` (the pre-rename `ARSHILLA_PYTHON` is still honoured so no existing setup breaks, but is never named in a message) → `%LOCALAPPDATA%\Programs\Python\Python31x` → PATH; requires numpy. **scipy is OPTIONAL** — when present the worker binds `scipy` plus `signal`/`interpolate`/`optimize`/`stats`/`ndimage` into the user-equation namespace (despike, Savitzky-Golay, resample, `curve_fit`); when absent each name is a stub whose first use raises a message naming the interpreter and the pip command, never a bare `NameError`. A CURVE MNEMONIC ALWAYS SHADOWS a scipy name — the user's data never yields. This is for the user's own equations; core petrophysics stays in Rust. `python_status()` probes numpy+scipy once per session so the editor can say so before a run. **DLIS import (`dlis.rs`) reuses the same subprocess mechanism** (`find_python` + a `dlisio` helper script), never a native parser; needs the `dlisio` pip package (installed: `dlisio 1.0.4` in the Python312 env). A missing `dlisio` fails only the DLIS import, with a clear message — never the app.
8. **Data/UI edits must be undoable** (`src/undo.ts` `pushUndo`); module runs are re-runnable, not undone.
9. **New petrophysics modules** = Rust fn + manifest in `modules.rs`; parameter dialogs auto-generate — write no UI code for them. Heavy solvers can live in their own file (e.g. `multimin.rs` — deterministic NNLS mineral inversion; do NOT confuse with `inversion.rs`, which is the separate background async stochastic-job registry) and be referenced from `modules.rs::list_modules`/`run_module`.
10a. **Import sets (2026-07-30)**: one delivery = one named SET in the generic store. LAS/DLIS
    import take a set name (`ingest::LasImportOptions`, `canonical_set_name`/`resolve_set_name`);
    a name already used on a well is auto-suffixed (`FPROOH`→`FPROOH_1`) — **an import never
    overwrites an existing set**. With `attach`, a file whose well name matches exactly ONE
    existing well writes ONLY the generic store on that record (never `standard_curves`, never
    a second well row); >1 match is ambiguous → separate record + warning. **Curve resolution:
    set RAW has ABSOLUTE priority in `equations::fetch_generic_curve_aligned` — do not
    reorder that; other sets are consulted only for mnemonics RAW does not carry.** Browse via
    the Wells-pane ▸ twisty (`objectTree.ts`, lazy per well). **A single-well DLIS
    (2026-09-23) follows the LAS well rule too**: it lands on the well its ORIGIN WELL-NAME
    names (`upper(trim())`, exactly one match), creates that well when the project lacks it,
    and uses the selection only where the file names none (a WELL-ID is not a name); a file
    that disagrees with the selection writes nothing until the user picks
    (`dlis::single_well_target`). The whole DLIS write is one transaction.
11. **Module inputs are generic-store aware**: `equations::fetch_curve_frame` resolves any non-standard, non-computed curve name from `curve_meta`/`curve_samples` (set RAW) by mnemonic-then-family, so modules/equations can take PEF/CALI/DRHO/extra runs — not just the fixed six. (Log-view rendering `get_track_data` still reads only `standard_curves`.) Runs can pass `opts["MASK"]="<flag curve>"` (e.g. BADHOLE) to NaN-out flagged samples in every output.

## Shipped capability, and the conventions it set

A running record, not a snapshot — it was headed "Current state (2026-07-20)" long after it had
stopped being either, which is its own hazard: a phase marked **STARTED** below may well have
shipped since, and several have. Newest entry here is 2026-08-01; **for what a section is worth
today, trust the dated build record below and `ROADMAP.md` over the phase labels here.** What does
not go stale is the second half of each entry — where a thing lives, what it is called, and the UI
conventions the work settled.

Phases 1–7 CODE-COMPLETE + Phase 8a shipped: dockview docking workspace, Office-style
5-tab ribbon, light/dark/system + client-branded themes (Pertamina/Halliburton/Schlumberger/
LAPI-ITB/white — `theme.ts` THEMES + `:root[data-theme="…"]` var blocks in styles.css; theme
change fires `appState.themeVersion` so canvas panels repaint live), WebGPU log views,
histogram/crossplot/Pickett/correlation with synchronized
hover, Database Inspector with undo, Python(numpy)/Rhai equations, LAS 2.0 both ways + DLIS
import (dlisio subprocess), generic curve store (any mnemonic, units canonicalized,
family-tagged, RAW/EDIT/FINAL sets) feeding module inputs by mnemonic-or-family,
deviation/TVD (minimum curvature), bad-hole QC + universal run mask, multimin NNLS
inversion (`multimin.rs`), saturation-height (`satheight.rs`, scal_pc + Leverett-J fit +
sw_height), pragmatic environmental corrections, interactive Thomas-Stieber crossplot
with draggable endpoints → zone params, and **composite log plots** (`composite.rs`) at
true print scale exporting vector SVG + a dependency-free multi-page PDF (Plot ribbon →
Composite…).

Phase 8.5 shipped (2026-07-18) — **Jauhar's method suite** ported from his 7 reference
projects: `ssc.rs` (SSC Kuttan/GAP-2023 port of `ssc_lqr_gap_edit_jau.lls` + SSPW
reconstructed from spec — *SSPW needs validation vs his the reference suite LAS exports*), `lrlc.rs`
(sw_rtc excess-conductivity + sw_imts iterative mineral-textural-scaled Waxman-Smits from
his LRLC research), `gr_normalize` (two-point percentile GRN, Rokan P3 53.68/P97 133.93)
and `log_predict` (leave-one-out KNN synthetic logs, MAX_RAW washout rule) in `modules.rs`,
Bunga mnemonic table merged into `curves.rs` FAMILIES. Method math is banked IN THIS REPO:
`docs/method_ssc_sspw.md`, `docs/method_lrlc_rtc_imts.md`, `docs/workflow_standards.md`
(portable — do not rely on any machine-local Claude auto-memory for it).

Phase 8b shipped (2026-07-18) — **report generator** (`report.rs` + `reportDialog.ts`,
Plot ribbon → Deliverables → Report…): cover → editable methodology table (persisted as
`report_template` document) → zone-parameter table → pay-summary table → composite pages,
one PDF via the 8a DrawOp machinery; batch export per well; PNG page export (`save_png`).

Phase 9 STARTED (2026-07-18) — **workflow chains** (`chain.rs`): run an ordered list of
modules across many wells in one click, steps sequential + wells rayon-parallel per step,
pollable progress + cancellation (registry pattern like `inversion.rs`; frontend supplies
the job id and polls `get_chain_status`). Chains persist as `workflow` documents; UI =
`workflowDialog.ts` (Petrophysics → Batch → Workflow…). Steps use manifest defaults,
overridden per zone by `zone_params`; increment 2 adds **per-step parameter editing** (an
expandable ⚙ editor per step — manifest-driven curve/option/param fields + Mask, storing only
non-default overrides; zone_params still win per zone). Increment 3 adds **Monte Carlo
uncertainty** (`montecarlo.rs`, Petrophysics → Batch → Monte Carlo…): normal/uniform/triangular
distributions on model params → N seeded realizations of a chain, P10/P50/P90 net/NTG/PHIE/SWE/
HPV per zone + HPV histogram. Runs **entirely in memory** (`run_module` returns vectors; zero
`computed_curves` writes), rayon-parallel, seeded from `(seed, index)` — dodges the write
bottleneck by design. Also this session: **BLSO real-data pipeline test**
found+fixed two bugs — coverage-aware LAS alias resolution (`parsers.rs`, skip all-null
placeholder columns) and sw_rtc/sw_imts default RT input (`lrlc.rs`, `RT`→`RES_DEEP`). See
`pipeline_blso_test.rs`.

Phase 9 increment 5 shipped (2026-07-19) — **write-path perf hardening**. The field-scale
write bottleneck was `computed_curves`'s 3-column `PRIMARY KEY` (ART uniqueness index = ~3.4×
insert overhead, proven by the probe in `pipeline_blso_test.rs`). Fix: **dropped the PK**
(schema is now PK-less; `db::migrate_drop_computed_curves_pk` rebuilds existing projects on
launch, idempotent via `duckdb_constraints()`) — uniqueness is upheld by the write discipline
(`ancestry::write_versioned_rows_raw`, which every production write reaches through
`write_computed_curves_with_ancestry`, DELETEs a well's target curve names before appending and
does it inside ONE transaction; point-updates UPDATE in place; **nothing inserts a duplicate — do
not add ON CONFLICT/upsert paths that assume a PK**). It was `equations::write_computed_curves_batch`
when this shipped, and that name is now a `#[cfg(test)]` fixture front door which builds a
TEST_FIXTURE ancestry and delegates — so it is the wrong place to read the discipline or to change
it. Pinned by `the_pk_less_write_discipline_names_the_function_that_performs_it`. Also batched each well's whole module output into one DELETE + one
Appender (used by `workflow.rs`). Real 100-well × 4-module chain: ~50s → **21s**. GPU stays
render-only; DuckDB single-writer (`Mutex<Connection>`) is fundamental, so the win is the
per-row index removal, not parallelism.

Phase 9 increment 4 shipped (2026-07-18) — **Field Dashboard** (`dashboardPanel.ts`,
Petrophysics → Batch → Field Dashboard…): runs `run_pay_summary` across every well →
per-zone aggregation table + per-zone box plots (inline SVG) + a sortable multi-well×zone
grid (flag-filterable) + CSV export. Frontend-only; reuses the pay-summary command.

Phase 10 increment 1 shipped (2026-07-18) — **Electrofacies** (`facies.rs`
`electrofacies` module, new **Facies** ribbon category): per-well k-means (k-means++,
seeded SplitMix64, best-of-8) over up to 5 z-scored curve slots (GR required) → FACIES
curve (0..K-1), cluster labels ordered by ascending GR mean so numbering is monotone in
shaliness. Runs through the normal module framework (mask/chain/zone_params free). QC:
crossplot **categorical coloring** for discrete curves (`plotCanvas.ts` `faciesColor`/
`categoricalColors`/`looksDiscrete`, `FACIES_PALETTE`) with a swatch legend. Deferred:
colored FACIES block track in the log view (increment 2), GMM + supervised (core-trained,
scikit-learn subprocess) + field-wide clustering (increment 3).

Workspace UX pass shipped (2026-07-18) — **per-panel right-click context menus**
(`contextMenu.ts`; items vary by panel type, then a shared window block), **Ctrl+scroll
zoom-at-cursor** on log views (`LogCanvasRenderer.zoomAt`; plain scroll still pans),
**Split right / Split down** window actions (group header buttons + context menu), and a
**refined Equation Editor** (styled `.field-label` inputs, grouped fields, `.btn`/`.btn-accent`
actions). Panels already drag between windows (dockview built-in).

Selection-driven workspace shipped (2026-07-19) — **the Wells & Tops pane decides what
every panel shows**. `appState.selectedInterval` (`TopInterval` in `state.ts`) is set by
clicking a top in `topsPanel.ts` (interval = that top down to the next; last top → TD via
`depthMax: null` — backend treats min/max independently). `workspace.ts` `createPlot`
rebuilds histogram/crossplot/pickett when the selected well changes: builders take an
`initial` state and expose `PlotContent.getState`, so curve/zone choices survive the
rebuild (generation counter drops stale async builds; panel retitles "Kind — WELL"; the
old "select a well first" dead placeholder now builds on first selection).
`buildZoneSelect` (plotCommon.ts) follows `selectedInterval`: inserts/updates an
auto-selected `@top` option and **fires `change` on the select** so panels reload without
any panel-side wiring — but it returns a `dispose` every builder must call. Log views
scroll to the selected top (`LogCanvasRenderer.scrollToDepth`). Interval is cleared
BEFORE the well broadcast on well switch (order matters — followers must never see a
foreign interval). Selected rows highlight via `.tree-selected`/`.top-selected`.

**Ribbon homes, reorganised 2026-08-01** on Jauhar's call, after "where is core cond. menu?"
— five tools were buried in the Data ▸ Tools ▾ dropdown and are now labelled buttons in
groups of their own. **Data ▸ Core**: Register Depth… / Shift Core… / Data Sets… (core depth
work is one job done in sequence, so the tools sit together). **Advance ▸ Core Imaging**:
Core Photos… (conditioning, the CPHOTO traces and depth strips are an interpretation method,
not a data-management chore, so they sit with the other in-house methods). **Advance ▸
Petrography** gains Plate Details…, beside Condition Plates… / Pore Area… / Mineral
Classifier… / Plug QC…. Note the Petrography group is in the **Advance** tab, not
Petrophysics — older notes here said otherwise and were wrong. A dropdown is for a long tail
of rarely-used items; anything in a workflow gets a button.

**A tool opens as a WORKING PANE, never a popup** (Jauhar, 2026-08-01: *"make this module
shown as working pane not pop up, remember dont use pop up for future except my request"*).
This is a standing rule for all new work, not a one-off: a popup covers the workspace and
cannot be left open beside the Wells pane, and these tools are worked through iteratively —
point counting runs plate by plate through a whole delivery, a threshold is tuned against a
preview, a QC scatter is read next to the log. Add a `case` in `workspace.ts::createComponent`
+ an `openX()` singleton + a `＋` menu entry, and point the ribbon button at the workspace;
`buildMineralClassContent` / `buildPlugQcContent` are the shape to copy (return `{el, dispose?}`,
class `module-pane`, and give the pane a padding rule beside `.dock-plug-qc` or its labels sit
flush against the card edge). `openModal` stays for genuine interruptions — confirmations,
refusals (`needWell.ts`), Help — and for anything Jauhar explicitly asks to be a popup.
**The sweep is done (2026-08-01, "check if those tools still pop up, make it panes").** Every
ribbon TOOL is now a pane: Pore Area…, Plate Details…, Condition Plates… / Core Photos…, Register
Depth…, Calibrate RtC… and Calibrate S… joined Mineral Classifier…, Plug QC… and SandiMin. Three
things the conversion turned up, all worth keeping:

- **A modal has no close hook**, so anything outliving the DOM leaked. `plateStrip.dispose()`
  (an IntersectionObserver plus one object URL per thumbnail, on a delivery of hundreds) was never
  called by Pore Area OR by the already-converted Mineral Classifier; the conditioning workspace
  had to watch `#modal-root` with a `MutationObserver` for its own detachment. `asyncPane` hands
  every builder a real teardown, so all three are fixed and that observer is gone. **A converted
  pane must return a `dispose` whenever it holds an observer, an object URL or a subscription.**
- **A pane must not close itself on success.** `depthRegDialog`'s Apply called the modal's
  `close()`; a pane stays, so it now clears the PROPOSAL instead — the core has moved and pressing
  Apply again on a shift computed against the old depths would double it — and refreshes the
  barrels and the history, which is what the per-barrel path already did.
- **`.module-pane` caps at 620px, which is right for a form column and wrong for a picture.** The
  picture and table panes (pore area, plate details, conditioning, depth registration, mineral
  classifier) opt out via `.dock-<x> .module-pane { max-width: none }`; the calibration fits
  (`.dock-rtc-fit`, `.dock-sfactor-fit`) keep the cap because they genuinely are a column of
  fields. A picture tool squeezed into a form column in a wide pane is exactly the "not
  proportional" complaint. **The test is what the pane HOLDS, and it is re-applied, not assumed:**
  SHF Fit and Pc Fit kept the cap on the same grounds until 2026-08-29, by which time they held a
  fit plot, two plots and a twelve-column table — measured at 877px of a 1497px pane sitting
  empty — so they moved across the split. Filling is not stretching, and it is not only about
  fields: in those two panes a two-column key/value table and the Pd-G CROSSPLOT (both axes are
  data) stay bounded while the wide table and the read-left-to-right curves fill. **A canvas that
  can now change size needs `attachResizeRedraw`** — a CSS box that grows without one is a scaled
  bitmap, not a bigger plot.

A pane that needs a well says so IN THE PANE rather than calling `requireWell` — that refusal
exists for a click where nothing visible happens, and a pane opening IS visible.

Still modal, and correctly so: naming prompts (Save Layout/Session As, Open Session), import
wizards (LAS/DLIS set, SCAL, Aux, Deviation, Images, Well Locations), export dialogs (Workbook…,
Deck…), and the short one-shot forms (Shift Core…, Well Header…, Data Sets…). Each is filled once
and dismissed; none is a tool you work beside a log view.

UX conventions (2026-07-19 fix batch, from Jauhar's click-through): dialogs are
NON-BLOCKING — `.modal-scrim` is pointer-transparent, only Esc/✕ close (never re-add
scrim-click-to-close or a blocking overlay). Ribbon groups with >1 button MUST wrap
buttons in `.ribbon-btn-row` or they stack past the 80px ribbon height. Log views all
follow `selectedWell` unless per-panel PINNED (📌 in the panel's own `.logview-tools`
toolbar, which also owns depth scale/zoom/track width — these were removed from the View
ribbon; don't re-add ribbon controls that target "the active log view"). Window resize
preserves pane sizes: `workspace.relayoutKeepingPaneSizes` restores every grid group's
size except the largest (dockview hardcodes `proportionalLayout: true`, so this is done
by snapshot/restore around `dock.layout()`).

Interactive plots (2026-07-19) — `PlotCanvas` draws in LOGICAL (CSS) pixels, not raw
canvas.width. Every redraw calls `fitCanvasBackingStore(canvas)` first (sizes the backing
store to clientW/H × dpr, capped at 2.5) so plots are crisp at the real panel size; the
panel root is `.plot-content` (flex column) so the canvas fills. Mouse handlers use CSS
px (`clientX - rect.left`), NOT the old `/rect.width*canvas.width` scaling — don't
reintroduce that. Zoom/pan is `attachZoomPan({canvas,getPlot,view,redraw,axes?,onPanStart?})`
driving a shared `ViewportRef` (wheel=zoom-to-cursor, drag=pan, dblclick=reset), math done
in each axis's transformed space so log axes are correct; `attachResizeRedraw` re-renders
on ResizeObserver. drawCrossplot/drawHistogram/drawPickett take an optional `view` that
overrides the axis window (histogram keeps full-range binning). Crossplot draggable
parameter handle lives at (X pick, Y pick); a press on a handle vetoes the pan, and a
pointer that moved >4px suppresses the click-pick. Reset the viewport on new data.

Well groups (2026-07-19) — `well_groups` + `well_group_members` tables; at most ONE group
active (`set_active_well_group` clears all then sets one). `appState.activeWellGroup` is
kept in sync by `syncWellGroups()` (call after any mutation, then `bumpWellGroupsVersion()`).
Global-filter semantics: the Wells pane filters to members and EVERY batch dialog wraps its
well list in `filterByActiveGroup(...)` — when adding a new batch/run dialog, do the same so
it respects the active group. Membership is explicit (manual); `rule_json` is reserved.

Shell UX (2026-07-19, superseded 2026-07-30) — The icon-only **quick access toolbar**
(`.qat`, left of the ribbon tabs) is GONE. Every one of its buttons is a LABELLED ribbon tool
in the **Project** tab, grouped Project (Open / New / **Save Project As…** / Recent ▾) — note
this reverses the old "Save Project As is NOT a ribbon button" rule — Session (Save Session… /
Open Session…), Edit (Undo / Redo), Monitor (History / **Processing** / **Performance**, both
moved out of the Petrophysics Batch group because they watch the whole application, not a
petrophysics run) and Help. Ids are `#undo-btn`/`#redo-btn`/`#save-project-btn`/
`#save-session-btn`/`#open-session-btn`/`#history-btn`/`#processing-btn`/`#health-btn`/
`#help-btn`. The tabstrip is 24px tall and the ribbon body 80px — that height difference is
the whole reason these could not carry captions before. **The unsaved-state dot is mirrored
onto the Project TAB itself** (`.ribbon-tab-dirty`), not only onto Save Session…: the button
now lives inside the tab, and a warning you only see after opening the tab that holds the fix
is not a warning. Keep it a `::after` dot, never a text prefix — a tabstrip that reflows when
work goes dirty shifts every other tab under the cursor.
Undo state is broadcast via `undo.ts::onUndoChange` (with `redoDepth`/`nextUndoLabel`).
**Processing history** is `processLog.ts`: call `recordProcess(kind, detail, well?)` after any
meaningful op (imports, module runs, edits, exports, pins) — it persists to the `documents`
table (`history`/`log`, debounced) and `main.ts` calls `loadProcessLog()` at startup;
`HistoryPanel` subscribes. **Well lock** is a GLOBAL active-well lock (`appState.pinnedWellId`
+ `setPinnedWell`/`isSelectionBlocked`), NOT per-panel — log views just follow `selectedWell`,
which the lock holds steady; the tree's click handler must call `isSelectionBlocked` before
switching. The old per-panel log-view pin was removed. **Custom right-click** only fires on
empty pane background + `.plot-canvas`; `attachContextMenu` bails on any interactive control/
editor/table/toolbar/tree-row (keep that denylist current when adding controls). **Plot image
export** (`plotExport.ts`: `copyCanvasToClipboard`/`saveCanvasAsPng` via `save_png`/`printCanvas`
via hidden iframe) is added to each canvas plot's toolbar (`buildImageExportButtons`) and its
canvas context menu; the WebGPU log view can't `toDataURL`, so it routes to the Composite
dialog. **Plot templates** (`buildPlotTemplateBar` in plotCommon, doc_type `plottmpl:<kind>`)
save/recall a plot kind's display opts by name — distinct from `savePlotProps` (last-used) and
from named log **layouts** (doc_type `layout`).

Advance tab + Sessions (2026-07-19) — The **Advance ribbon tab** (between Petrophysics and
Plot) holds Jauhar's flagship methods, promoted OUT of the auto-generated dropdowns. `ribbon.ts`
`Ribbon.ADVANCED_MODULE_IDS = ["ssc","sspw","sw_rtc","sw_imts"]`; `loadAllModules` fetches
manifests once, `renderCategoryModules` filters those ids OUT (so they don't double-appear) and
`renderAdvancedModules` builds grouped icon buttons in `#advance-modules`. The ML Models button
was moved into the Advance panel in index.html (id-based wiring unchanged). To promote another
module: add its `name` to ADVANCED_MODULE_IDS + a META `[short, caption, iconPath]` entry. **Sessions**
are named workspace snapshots (distinct from Save Project As, which copies the whole .duckdb):
`workspace.ts` `SessionSnapshot {version, layout: dock.toJSON(), well}` + `snapshotSession()`/
`applySession()` (sets selectedWell BEFORE `dock.fromJSON` so recreated panels init on it),
stored in `documents` doc_type `session`. Project ▸ Session buttons `#save-session-btn`/
`#open-session-btn` → ribbon `handleSaveSession`/`handleOpenSession`. dockview toJSON does NOT
serialize a log view's chosen Layout, so `snapshotSession` also captures `logViewLayouts`
(panelId → Layout, from each view's `getLayout()`) and `applySession` reapplies them by id
right after `dock.fromJSON` (which synchronously recreates the log-view panels, repopulating
the `logViews` map). Plot-panel internal state (selected curves/props) is still not carried —
extend the snapshot the same way if that's needed.

SandiMin (2026-07-19, as "Generalized Multimin v2"; internals renamed 2026-08-20:
`src-tauri/src/sandimin.rs`, `src/ui/sandiminDialog.ts`, commands `run_sandimin`/`sandimin_*`,
default output prefix now **SM** — old projects keep their MM_* curves; the retired module id
`"multimin"` and the workspace component id `"multimin"` are deliberately FROZEN so saved chains
and sessions still resolve) — `sandimin.rs` is a the reference suite-Multimin/IP-Mineral-
Solver-style optimizer, SEPARATE from the fixed 4-component `multimin.rs` (untouched). Spec was
extracted from the local the reference install helpset + IP2018 install: `docs/multimin_ref_spec.md` and
`docs/multimin_ip_spec.md` — consult those before touching the physics. Architecture:
`Component{name, kind: mineral|clay|fluid, zone: ""|X|U, fluid_type, endpoints, cec, max_vol}`;
28-entry `LIB` (the 27 of the IP dropdown, in its order, plus the empty `Special Sxo` row of 2026-12-28; merged the reference suite/IP endpoint defaults over 14 tool keys — RHOB,
NPHI, DT, GR, PEF, U, THOR, POTA, URAN, VP, VS, EPT, EATT, SIGMA). Zone convention: only CT (deep
conductivity) sees U-zone fluids, everything else sees X-zone; CT/CXO tools take a RESISTIVITY
curve, converted per sample to conductivity and entered as the DUAL WATER LINEAR row
Ct^(1/w) = Σ v·C^(1/w) with w = 0.75m+0.25n (fluid_calc: Arps→Cw/Cmf, Bateman-Konen salinity,
Cbw = 0.0007(T+8.5)(T+298), α expansion below 20,455 ppm; auto σ = 0.03·C^(1/w)). Constraints:
hard UNITY over minerals+U-fluids (X excluded) via KKT equality; hard box 0≤v≤max_vol (fluids
0.5); soft σ=0.01 rows (the reference suite "Tool" constraints) POROSITY (ΣX=ΣU) and BNDWAT
(Σ 96·CEC·ρ/(T°C+298)·α·v_clay = v_bw, reproduces the reference suite's 0.1841 Illite multiplier); WATER MUD
(ΣXwater ≥ ΣUwater, WBM) enforced by re-solve on violation. Solver `solve_bounded_lsq` = active-set
with three states (free / at-0 / at-hi), fixed-at-hi folded into KKT RHS. Outputs VOL_<comp> +
`<prefix>`_PHIE/PHIT/SWE/SWT (+SXOT/MOVEDHC with X/U split)/VSH/RECON. Commands: `run_multimin`,
`multimin_library`, `multimin_fluid_calc` (dialog preview). Dialog `src/ui/multiminDialog.ts`
(Advance-tab `#multimin-btn`): grouped component picker, 16 input logs + "+ Add user-defined input"
(custom endpoint column, σ 0.015), editable endpoints matrix (U-zone fluid cells "—", CT/CXO
"auto"), CEC + Max columns, fluid-properties panel with live `multiminFluidCalc` preview.

SandiMin minimum volume and special fluid (2026-12-28) — `docs/multimin_ref_spec.md` E3 and E4 hold
the evidence; read them before touching either. **A minimum volume (`Component.min_vol`, the Min
column) is SOLVED, never clipped**: `solve_boxed_lsq` solves the same problem measured from the
minimums, so the rest of the rock is the best fit around a held mineral, and with every minimum at
zero it is the old call to the last bit. Minerals and clays only; a fluid, a minimum above the
maximum, minimums that fill the rock, and a wet clay/shale model are refused by name. It is what
the reference suite's user constraint turned out to be: **a stored constraint row reads
`value <= sum`, so `<= 0.05` on one mineral is AT LEAST 0.05** - read off its own results, where
the first reading (a maximum) was mine and wrong. **A special fluid (`fluid_type: "special"`,
flushed zone only) is pore volume the nuclear tools see with TYPED responses, counts as water in
the flushed saturation and the mud rule, and is LEFT OUT of the Indonesia equation** (the dual-water
equation treats it differently - see the 2026-12-29 entry below) - it adds
neither conductivity nor pore volume there (`ZoneSets::x_cond`). Its responses are never computed
and none is shipped: the library row `Special Sxo` is empty by design (provenance `N`), and a
density log with no typed density is refused. Do not seed it from a vendor default table. Pinned
by `a_minimum_volume_is_held_and_the_rest_of_the_rock_is_solved_around_it`,
`a_minimum_volume_that_cannot_be_honoured_is_refused_by_name` and
`a_special_fluid_fills_flushed_pore_space_is_left_out_of_the_conductivity_equation_and_counts_as_water`.

SandiMin dual water inside the inversion (2026-12-29) — `docs/multimin_ref_spec.md` E5. The
non-linear dual-water model solves the dual-water EQUATION as part of the inversion
(`CondModel::DualWater`, `dual_water_c`, the same `solve_with_readings` search Indonesia uses),
because that is what the reference suite's rebuilt resistivity follows to 0.02 %. **The linear
dual-water row is a DIFFERENT mixing law, not this equation in another form** - it mixes C^(1/w)
by volume - so `linear_dw` and `dual_water_nonlinear` are two methods, and the linear answer is only
where the search starts. A water-only model runs (it used to be refused), and with a hydrocarbon
the split is the inversion's own (E7, two entries below). **A special fluid enters the two equations differently, and both were read off results:
Indonesia leaves it out altogether; dual water counts it as a water of ZERO conductivity** (pore
volume, total water saturation, no conducting term). Do not unify them. **A check of a water
conductivity against the reference has to use each depth's own temperature** - with one
temperature per interval the right equation shows a 3 % scatter and looks wrong. Pinned by
`the_dual_water_equation_is_solved_inside_the_inversion_and_a_water_only_model_runs`.

SandiMin Archie inside the inversion (2026-12-29) — `docs/multimin_ref_spec.md` E6. `archie_total`
solves Archie on total porosity as part of the inversion, and **it is the dual-water reading with
the bound water conducting as the zone's free water** (`archie_inside` sets `c_bound = c_water`),
not a second equation: every water counts in the saturation and all of it conducts at Cw. That
was read off the reference's 27 Archie model files and its rebuilt resistivity, where Archie on
effective porosity, on free water only, and dual water all miss. A water-only model runs.
**A special fluid read by the flushed resistivity under Archie is REFUSED, not given a rule**: no
reference model holds one, and the two rules that were read off results (Indonesia, dual water)
already disagree - do not pick one for Archie without a result to read it from.
`archie_effective` stays a saturation step after the solve. Pinned by
`archie_on_total_porosity_is_solved_inside_the_inversion_with_bound_water_conducting_as_formation_water`.

SandiMin keeps the inversion's own saturation (2026-12-29) — `docs/multimin_ref_spec.md` E7. With
the dual-water or the Archie equation inside the inversion, **the water/hydrocarbon split the
inversion finds is the answer and nothing is recomputed from the resistivity afterwards**
(`post_solve` is off whenever `dual_water_inside`, hydrocarbon or not). The closed-form step that
used to follow gave the resistivity the last word over every other log and put a fluid above its
own maximum - oil at 0.75 to 0.90 against 0.5 in coal - and the reference's stored saturation is
the one its own volumes give. Such a run writes no unlimited twin and states no back-out rule:
no root is clipped. Do not put the step back to make a rebuilt resistivity lie on the log; a
rebuilt resistivity that misses is the inversion saying the logs disagree. **A comparison of a
stored saturation with stored volumes must count only the hydrocarbon kinds the model holds** - a
gas or oil volume curve left by an older run reads as a saturation that was edited afterwards.
Pinned by
`with_the_equation_inside_the_inversion_the_split_is_the_inversions_own_and_a_fluid_keeps_its_maximum`.

SandiMin runs a slow search to its minimum (2026-12-29) — `docs/multimin_ref_spec.md` H2. The
non-linear search (`search_with_readings`) may take `SEARCH_STEPS` = 20,000 steps, up from 200.
**A sample reported as not converged at 200 was a search cut short, not a search that failed**:
on the samples the model fits worst - a shale whose resistivity the equation cannot reach - each
step still lowers the misfit but gains little, and the slowest search of one field study needed
6,214 steps. Cut short, a sample sat up to 0.003 of a volume from where it was going. The limit
costs no measurable run time, because only one sample in two hundred runs past 200. **Do not
lower it to save time, and do not loosen the stopping rule to make a slow sample read as
converged** - the test below fails either way. A search still moving at the limit is reported,
as before. Pinned from both sides by `a_slow_search_is_run_to_its_minimum_and_not_cut_short`.

SandiMin neutron excavation effect (2026-12-29) — `docs/multimin_ref_spec.md` F5. With
`neutron_excavation` on, the neutron log is read as sum(v HI) - K (2H + 0.04)(phi - H), the
published K (2 phi^2 SwH + 0.04 phi)(1 - SwH) with SwH = H/phi written out; `phi` and `H` are the
volume and the hydrogen of the fluids the neutron log reads (`NeutronReading`). **It acts only in
a model that holds oil or gas the neutron log reads** - the reference suite's results show the
term in every such model and in NO water-only one, although saline water has a hydrogen index
below one too; do not apply it everywhere because the physics reads as general. **K is 1 plus
0.046 times calcite's share of the MINERALS; clay does not count**, and nothing is clipped where
the fluids' hydrogen index is above one. Every part was read off the reference's results, not
taken from a book. **Dolomite beside a hydrocarbon is refused by name**: its coefficient is
published, has no result to check against, and is not to be typed in from memory - add it only
with the page in hand or a result to read it from. The response is not linear, so the neutron log
leaves the linear rows and joins the conductivity search, with its plain row kept as the start;
off, or in a water-only model, the solve is unchanged to the last bit. On for a new model in the
pane; a saved set without the field loads with it off. Pinned from both sides by
`the_neutron_log_is_read_with_the_excavation_effect_only_where_the_model_holds_a_hydrocarbon`.

SandiMin normalised volumes and grain density (2026-12-30) — `docs/multimin_ref_spec.md` K3. With
`normalized` on, SandiMin writes `VOL_<COMPONENT>_NORM` and `<prefix>_VSH_NORM`; off (the
default, and what a saved set without the field loads as) it writes neither. **The grain density
`<prefix>_RHOG` is NOT behind that tick any more** - see the 2027-01-02 entry after this one.
Each was read off the reference's results, not taken from its name. **A normalised
volume is the component's share of the model's NON-FLUID components, a wet clay/shale counted
whole** (`solid_part`, `normalise_solids`). That sum is 1 - PHIE in a wet-clay model and 1 - PHIT
in a dry-clay one, and neither porosity is the rule - do not rewrite it as a division by a
porosity. **`VSH_NORM` is the clays' share**, never VSH divided by anything. **The grain density is
the dry solids' densities weighted by their volumes, and a wet clay/shale states none**: it is
given by its density as it sits in the ground, the reference uses its dry part and dry density,
and SandiMin holds neither - so the curve is NOT written and the run says which component stands
in the way (`grain_density_note`). Do not work a dry density out of the wet one; that needs the
density of the clay's own water, which the model does not state. The core grain-density
comparison reads the same rule, so a wet-clay model is no longer compared with core, and the well
says why (`core_gd_note`). **A whole-well run CLEARS the shares and the grain density an earlier
run left and it does not produce** - the box unticked, a component dropped, a clay made wet -
because the write only replaces the names it writes, and a grain density of the previous model
would otherwise sit beside the new volumes under a note saying none was written. Plain volumes of
a dropped component still stay after a whole-well run, as they always did; a zone run clears
them inside its zone. **Two outputs never share a name**: a share is named after its component's
volume, and a run whose names would collide is refused. **A check
against a stored volume set must first find which components the current model holds** - curves
left by older runs sit in the same set, and with them counted the solids add up to more than one.
Pinned from both sides by
`normalised_volumes_are_shares_of_the_models_solids_and_a_wet_clay_states_no_grain_density`.

SandiMin writes the grain density in every run (2027-01-02) — Jauhar, on a printed composite
whose grain-density track held core points and no curve: *"did sandimin predict grain density
yet, it should"*, and then yes to writing it by default. `<prefix>_RHOG` is now a standard
output: every run whose model can state a grain density writes it, with the normalised volumes
ticked or not, so a saved set and a zone plan from before this write it too. What the curve IS
did not change (the entry above, K3). Five rules. **A model with a wet clay/shale still writes
none** and the run still says which component stands in the way; the note no longer speaks of
shares unless shares were asked for, and the pane draws it dim unless they were. **Nothing
else a run writes moves**: on a field well the 29 curves of the earlier runs came back the same
and the grain density was added. **A run's record says whether it wrote one**
(`grain_density`), and the unit rule reads that. A record from before this does not say; there
the tick that then governed it is the answer, so an older run that only HELD a cleared grain
density is still given no unit for it. Do not read an older record by its components instead:
a dry-clay run with the tick off did not write one. **The name is checked in every run**: a
component or prefix that would produce `<prefix>_RHOG` twice is refused by name, as a share's
name is. **A whole-well run still clears a grain density it does not produce**, and a zone run
clears it inside its zone. Pinned from both sides by
`every_run_writes_the_grain_density_its_model_can_state_and_a_wet_clay_run_writes_none`.

SandiMin pane proportions (2026-12-29) — measured, not eyeballed: the pane was captured at 760 and
430 px and changed where it wasted room or cut content. Three conventions to keep. **The run's
own settings share ONE row of labelled cells** (`.sm-run-grid`: input set, output set, zone,
prefix) under Run on, still ABOVE the tabs as the 2026-07-23 field review asked; stacked one per
line they took 310 px, 43 % of the pane, before the model began. **Guidance is `.sm-hint` (dim),
never `.mc-chain-note` (accent)**: the accent is for what needs attention after a run, and a pane
where every explanation is coloured cannot say that something is wrong. **A field's size comes
from its grid cell** (`.sm-fluid-grid` is a CSS grid, label above value), not from a pixel width
on the input, so `numInput`'s width is cleared for cells; a pixel width is right only for a dense
table cell. A list in a row and the zone plan's lists must shrink with the pane.

SandiMin quality curve (2026-12-28) — `<prefix>_QUALITY` is the SAME squared misfit as
`<prefix>_RECON` on a different scale: divided by the 95 % chi-square value for (live tools + ties
- 3) instead of by the number of tools (`docs/multimin_ref_spec.md` K2, checked sample by sample
on the reference suite's own results). **The ties counted are unity, the pore-volume tie, and one
bound-water tie per ZONE that has bound water - a bound-water volume shared by both zones counts
twice**, because it stands for the reference's two; counting SandiMin's own rows instead reads 5 %
high on every dual-water model. The 3 is the reference's convention, not the number of unknowns -
do not replace it with one. Three equations or fewer give NO value, never 0 or infinity. RECON is
kept: the Results QC panel reads it. Pinned by
`quality_is_the_misfit_on_the_chi_square_scale_of_tools_plus_ties_less_three`.

FACIES block track shipped (2026-07-19) — `CurveStyle.fill: "blocks"` marks a discrete
class curve (electrofacies) to render as full-track-width colored interval blocks instead
of a value line. Both renderers implement it: `LogCanvasRenderer.buildBlockGeometries`
(one geometry per class, existing fill pipeline; the line pass draws 0 vertices) and
`composite.rs draw_class_blocks` for print/SVG/PDF. Class colors come from
`FACIES_PALETTE` in `plotCanvas.ts`, **duplicated in `composite.rs`** — no longer by hand:
`the_screen_and_the_print_paint_the_same_facies_the_same_colour` reads the TypeScript file
and fails the build on any drift, in either direction.

**The palette's ORDER is load-bearing, not presentation** (2026-08-22). `faciesColor` maps
class *i* to slot *i*, so a run with K classes shows exactly slots 0…K−1 — the palette is a
nested family, and each slot must stay separable from every slot BEFORE it. The shipped order
was chosen by the `dataviz` skill's validator (`scripts/validate_palette.js`), never by eye,
because the previous one put two colours at slots 2 and 3 that measured **ΔE 0.7 apart under
deuteranopia** — the same colour to a red-green colour-blind reader, inside the default K = 5,
on two *neighbouring shaliness bands*. **Re-run that validator before touching a hex or the
order**, and note the ceiling: past K ≈ 6 no palette separates every pair, so a high-K scheme
needs class labels rather than more colours. The K ≤ 12 refusal is pinned to the real palette
length by `the_facies_class_ceiling_is_the_palette_length_and_the_refusal_says_so`, so the
message can never quote a ceiling that has moved. Built-in "Facies" layout lives in
`layout.rs`; min/max on a blocks curve is
ignored (header shows "class blocks" instead of editable scale). min/max decimation never
averages, so decimated class values stay valid integers.

Curve draw style + crossover shading (2026-07-30) — `CurveStyle` gained three optional
fields, all `#[serde(default)]` so every pre-existing saved layout still loads:
`draw_style: "line" | "step"` ("step" holds each sample's value down to the next sample's
depth, then jumps — the honest display for block-averaged / zone-constant / coarse curves,
where a diagonal would draw a gradient the data never measured), and `fill: "curve"` +
`fill_to` + `fill_color2` for **crossover shading** between two curves in the SAME track.
The reference curve is positioned with **its own min/max** — compatible scaling is the
entire meaning of a neutron-density crossover, so `fill_to` naming a curve outside the
track resolves to nothing and shades nothing. `fill_color` = where the styled curve reads
LEFT of the reference, `fill_color2` = RIGHT. Both renderers implement all of it and must
stay in agreement: `LogCanvasRenderer.buildCrossoverGeometries` (two fill-only geometries,
one colour each, same split `buildBlockGeometries` uses because the fill pipeline binds one
colour uniform per draw) and `composite.rs draw_crossover`. Where the pair crosses INSIDE a
sample interval both split that quad at the crossing so the colours meet on the crossover.
The two curves need not share a sampling — the viewer interpolates the reference onto the
styled curve's depths via `makeSampler` (NaN outside its range or across a NaN gap;
separation is never inferred across a gap), while the composite path already has one shared
depth column. Built-in Standard and Facies layouts now ship the NPHI/RHOB crossover.
Same-session fix: `composite.rs` used to treat ANY `fill` string other than "right" as a
left-edge fill, so a style saved with `fill: "none"` printed shaded while the screen showed
it clean — the match is explicit now (`left`/`right` only).

Stacked column (2026-12-28) — `fill: "stack"` makes a curve one LAYER of its track's stack: it is
drawn at the running total of the stack layers listed before it in the track plus itself, and
shaded back to the total below (zero for the first) in its own fill colour - the mineral or fluid
volume column. No new field, so every older layout loads. Three rules. **Every layer is placed on
the FIRST layer's min/max**: a running total is one quantity and has one scale, and a layer on
its own scale is a column that looks right and adds up to nothing; a reversed scale grows the
column from the right. **A layer missing at a depth adds nothing and draws nothing there, and a
depth where every layer is missing is a gap** - otherwise the column vanishes in every zone whose
model lacks one mineral, which on a zone-by-zone well is most of it. **The readout shows each
curve's own value**, never the total: the stored series is not touched. Both renderers build a
layer from the same two pieces - `stack_layer_bounds` / `stackLayerBounds` (in `stackLayers.ts`,
which also holds the sampler the crossover uses) and then the crossover shading with one colour
- so there is no second fill routine to keep in agreement. Pinned from both sides, in both
languages, by `a_stack_layer_sits_on_the_layers_before_it_and_a_missing_layer_adds_nothing`.

Flag track (2026-12-28) — `fill: "flag"` draws a yes/no curve as a full-track-width block wherever
it is NOT ZERO, in `fill_color` (the curve's own colour when none is given). Where it is zero
nothing is drawn unless `fill_color2` names an off colour, and **a missing sample is never
painted either way**: "not evaluated" must not read as "evaluated and off", the blank-is-not-zero
rule pointed at a track. A flag is a CLASS display like the facies blocks - same run cutter
(`classRuns` / `draw_class_blocks`), never decimated, no value axis, no line - and the one question
"is this drawn by class?" is asked through `CurveStyle::is_class_display` / `isClassDisplay`, never
by comparing `fill` to `"blocks"` at a call site: a flag that was fetched decimated would be
shredded exactly as a facies track once was. Pinned from both sides, in both languages, by
`a_flag_is_shaded_where_it_is_not_zero_and_missing_is_never_painted_as_off`.

Point-data tracks (2026-07-30) — `TrackKind::PointData` + `Track.points: Vec<PointStyle>`
(both `#[serde(default)]`, so every older layout loads). A point series is deliberately NOT
a `CurveStyle`: a curve has a value at every depth, a point series only where somebody
sampled, and joining core plugs with a line would state a continuity the data lacks.
`source` is `"core"` (a plug property of the ACTIVE core set, via the new
`db::get_core_point_series` — NULL cells are DROPPED, never read as 0) or `"aux"` (one item
of one point dataset, via the active-set-filtered `list_aux_data`); an aux row carrying
`depth_base` is anchored at the interval's MIDDLE. Four displays: `points`, `text`
(value_text labels, deduped so a densely described core is readable), `box`, `histogram`.
Drawn on the 2D overlay in `logViewPanel.drawPointTracks` (the renderer skips point tracks
for GPU geometry exactly as it skips well-diagram tracks, but still allocates the column)
and in `composite.rs draw_point_series` for print. Off-scale samples are SKIPPED, never
clamped to a track edge — same rule as the core overlay.

Points over curves (2026-12-29) — a CURVE track may also carry `points`, and draws them as marks
over its curves, each series on its own min/max and on the track's linear or log scale: core
plugs on the log they calibrate, in one track, the way a petrophysicist reads them. No new field,
so every older layout loads. **In a curve track a point series is always POINTS, whatever its
`display` says**: a box or a histogram per depth bin takes the whole track width and would bury
the curves, and a text label has no value to place it by. Two questions decide it and each is
asked through ONE function per language, never by comparing `kind` at a call site -
`track_draws_points` / `trackDrawsPoints` (point-data and curve tracks; no other kind) and
`point_display_in` / `pointDisplayIn`. The print goes through `draw_track_points` for both kinds
of track and draws a curve track's points LAST, so they sit over the curves. The track header
lists every point series with its own scale (`buildPointRow`), in point-data tracks too, which
used to show none. Pinned from both sides, in both languages, by
`a_curve_track_draws_its_point_series_as_points_over_the_curves`.

A computed curve is drawn on its own depths (2026-12-29) — `equations::fetch_track_frames`, the
one read behind the log view AND the print, gives an unqualified computed curve its OWN stored
depths (`fetch_computed_curves_native`), the rule a set-qualified imported curve already followed.
Aligned onto the well's standard frame, a result computed from a log set that reaches deeper than
that frame was cut off where the frame ends - 204 ft of basement on one real well - on screen and
in print, with nothing to say so. Three things it does NOT do, each pinned. **What a module reads
is not widened**: `fetch_curve_frame` is still the standard frame, so no interpretation changes.
**A standard column keeps the standard frame**, and a name holding no computed value resolves
computed-then-generic as before. **A gap stays a gap** because every write stores a row for each
depth of its frame with a missing sample as NULL; a writer that skipped those rows would have its
holes joined by a line here, so do not add one. Pinned from both sides by
`a_computed_curve_is_drawn_on_its_own_stored_depths_past_the_standard_frame`.

The composite preview is the drawing only (2026-12-30) — every FILE a composite is written to
carries the ancestry record of the well's computed curves, and that is unchanged
(`render_composite`, `render_composite_pdf`). The on-screen preview no longer does:
`render_composite_preview` returns the same pages as drawings, with no record in any page and an
empty `ancestry`, and it is what the pane's `render_composite` command calls. A preview never
leaves the application and nothing on screen reads the record; `report::render_report` had
already made the same choice. It was not a small saving: the record holds the full run record of
EVERY computed curve of the well and was repeated in every page, so on a well carrying a 26-step
workflow one previewed page was 156 million characters against 4.5 million of drawing and took
16.6 seconds. **Do not point a command that writes a file at the preview** - the file would leave
the application with no record of where its numbers came from - and do not put the record back in
the preview to "be safe". What this does NOT cure: the written files are as large as before (one
page of that well is a 134 MB PDF), because the record repeats each run's parameters for every
curve of the run. Changing that changes what a deliverable carries and is a decision, not a
fix. Pinned from both sides by
`the_composite_preview_is_the_drawing_only_and_a_written_file_still_carries_the_ancestry_record`.

The printed track header lists every curve (2026-12-30) — the print used to state the scale of
the FIRST curve of a track and nothing about the others, so a neutron-density track could not be
read on paper and a mineral column had no colour key. `composite.rs draw_track_header` now lists
what `header_rows` returns: every curve a CURVE track draws by value, then every point series
drawn by value. Six rules. **A curve track with one curve prints the header it always did** -
frame, title, the two scale ends - wherever those fit its width. (A point track with one series
used to print no scale at all and now prints its ends.) **With several, each name
has a line (a swatch of the colour, the name in ink) and the scale has a line of its own UNDER
the names it belongs to**: neighbours on the same ends and axis share one scale line, so a scale
line is always the scale of the names above it back to the scale line before. Beside the name an
ordinary track has no room for the name; and thirteen stack layers cost fourteen lines, not
twenty-six. **A stack is one quantity**: every layer is listed with its FILL colour, at the
strength the layer is printed, and carries the first layer's scale and axis, whatever its own
min and max say - a converted scale reaches it through the first layer. A shading coloured by a
curve's value shows its RAMP where the plain swatch would be (the seven steps the screen's header
shows, low to high), where the track has room; a narrow track keeps the plain swatch. **Not listed** (but see the printed key of a formation track, 2027-01-02): a class
display (facies blocks, a flag), a point series shown as text, and the curves of a track that is
no longer a curve track - the saved layout keeps them and nothing draws them. **The band has ONE
height for the whole layout** (`track_header_h`: the old 12 mm while no track lists more than one
entry, else the title and every line of the fullest track, at most `HEADER_MAX_LINES`, the last
then counting what is left out) and the page arithmetic uses that same height, so the stated
print scale stays true. It is measured with the CONVERTED scales the headers are drawn with: two
curves on one stored scale stop sharing a scale line when one is shown in another unit, and a
band measured before that prints the names over the title. **Every header text is fitted to its track** (`fit_text`: smaller down to
a floor, then cut with two dots; the two scale ends shrink together and are left out under
1.2 mm rather than printed over each other; the log note goes before the ends drop under
1.7 mm). Width is `text_w`, the Helvetica advance widths, and **the PDF writer places a centred
or right-aligned text by that same function** - it used to assume half a type size a character,
so a title "fitted" by one rule was placed by another and still crossed the edge. Do not give
either its own estimate again; `report.rs` wraps a table cell by the same function
(`wrap_to_width`) for the same reason - a right-aligned value wider than its cell now starts
inside the cell beside it. Screen and print are NOT pinned to each other here: the screen
header has its own rows and scrolls. Pinned from both sides by
`a_printed_track_header_lists_every_curve_with_its_own_scale_and_one_curve_prints_as_it_did`.

A track title wraps and curve names start at the left (2026-12-31) — Jauhar, on a printed
header: *"For log names make default left align, and for column header, automatically wrap
text"*. It changes two things of the entry above: a title is no longer made smaller and cut
first, and a name is no longer centred. Four rules. **A printed title wraps onto further lines
at word spaces** (`title_lines`: at most `TITLE_MAX_LINES` = 3, what is left stays on the last
line and is cut there), and **a title that fits prints the one line it always did**, same size
and place. **A word is never broken in print**: one wider than its track is made smaller and
then cut, as a whole title used to be, because a word broken in the middle reads as two.
**Every title line past the first is added to the band, and the band is still ONE height for
the layout**: `track_header_h` takes the width the tracks share and measures each title at the
width its track will have, and the track edges come from `track_spans`, the one statement the
page and the band both use. A band measured at another width prints the names over the title.
**Names start at the left edge, in ONE column after the widest marks of the track** (a hatch
box is wider than a plain swatch); a name too long for that column starts after its own marks,
so lining the names up never cuts one that fitted. The scale ends, the count of entries left
out and the class notes stay where they were. On screen the names were already at the left;
the title now wraps there too (`.track-header-title`), breaking inside a word only where one
word is wider than its track, since the screen does not make type smaller. Pinned from both
sides by
`a_printed_track_title_wraps_at_word_spaces_and_curve_names_start_in_one_column_at_the_left`.

A chain step reads the step before it below the standard frame (2026-12-30) — a run that names an
imported log set works on that set's depths, which can reach deeper than the well's standard
frame, and writes its outputs there. The next step used to get that output back through the
standard frame and so cut at its base: on one field study 34 zones, mostly basement, had no
result past the first step, with nothing to say so. `fetch_verified_import_set_frame` now reads a
computed input at its OWN stored rows - under three conditions, and each is what keeps the fix
from changing a read that was never wrong. **The curve was written on this frame**: a row at
every depth of the frame and at no other. A curve computed on another frame keeps the resampled
read; taking its samples where depths happen to coincide would turn an average into a sample and
splice the two elsewhere. **The standard-frame read already means this curve by that name**: it
has a value on a standard depth. An input's UNIT (`workflow::resolved_module_input_unit`) and the
identity a run RECORDS for it (`ancestry::resolve_ancestry_input`) are decided by that same test,
and a value read under one rule with a unit and a name resolved under another is the worst
outcome available - so a curve those two cannot see is left exactly as it was. That is a known
limit, not an oversight: a curve whose only values are below the standard frame, or on a frame
that shares no depth with it, is still not read. **The name is not a standard column and not a
curve the named set holds.** The first is answered from the well's own log by every read; the
second is what naming an input set means. Do not widen any of the three without moving the unit
and the recorded identity with it. `fetch_curve_frame` itself, and every run that names no
import set, are untouched. Pinned from both sides by
`a_run_on_an_import_sets_frame_reads_a_computed_input_at_its_own_depths_past_the_standard_frame`.

Curve axis, thickness and dash (2026-12-30) — `CurveStyle` gained three optional fields, all
`#[serde(default)]` and left out of the saved layout when unset, so every older layout loads and
saves as it did: `scale` (`"linear"` | `"log"`, the curve's OWN axis; left out it follows the
track), `line_width` (a multiple of the standard line, kept between 0.25 and 8) and `line_dash`
(`"dash"` | `"dot"`). It is what lets a resistivity share a track with linear curves, and a
second curve of one colour be told from the first. Four rules. **Which axis a curve is on is
asked through ONE function per language** - `CurveStyle::scale_in` / `curveIsLog` - never by
reading `track.scale_type` at a call site: a curve drawn by one and read by the other sits in the
wrong place with nothing to say so. A crossover reference goes on its own axis as well as its own
min/max; a stack is one quantity and every layer takes the FIRST layer's axis; the grid, the point
series and the "(log)" in a track's title stay the track's. **A dash is stated once, in screen
pixels** (`dash_px` / `lineDashPx`: 6 drawn 4 gap, or 1.5 drawn 3 gap, lengthened with the
thickness) and the print converts it through `MM_PER_CSS_PX`, so the two cannot drift. **The
standard solid line keeps its own code path on both sides**: the one-pixel line-list on screen,
and the same SVG and PDF bytes in print. Only a line that asks for a thickness or a dash becomes
rectangles (`styledLineVertices`, widened in the vertex shader so a pan or a zoom still rebuilds
nothing). **The screen cuts its dash by sideways run plus depth run**, which is exact on a
vertical or a horizontal stretch and up to 0.71 as long on a diagonal; the print's dashes are
true lengths. Do not "fix" the screen by rebuilding geometry on zoom. In the PDF a dash is
graphics state: it is set for the one path and cleared after it, or every later line on the page
is dashed. Pinned from both sides, in both languages, by
`a_curve_is_placed_on_its_own_axis_when_it_names_one_and_on_the_tracks_when_it_does_not` and
`a_curve_line_is_the_standard_solid_line_unless_it_asks_for_a_thickness_or_a_dash`.

Depth scale among the tracks (2026-12-30) — `TrackKind::Depth` (`"depth"`) is a depth scale placed
anywhere in a layout, and a layout may hold several: measured depth beside TVDSS, as the
reference suite's layouts do. No new field, so every older layout loads. **What the scale counts
in is its FIRST named curve** (TVD, TVDSS, or any curve that changes steadily with depth), and
with no curve it counts in measured depth. Both renderers already fetch every track's curves, so
the reference resolves like any other curve (a survey-derived TVDSS or an imported one, whichever
the well serves) and is read out at the cursor when it is over the scale. That question is asked
through ONE function per language - `Track::depth_reference` / `depthReference` - never by reading
`curves` at a call site. The arithmetic is `depth_scale_ticks` / `depthScaleTicks` in
`depthScale.ts`, and these rules are what it must keep:

- **A mark sits at the measured depth where the reference REACHES a round value**, by a straight
  line between two neighbouring samples. A value the reference HOLDS over several samples (a level
  stretch, a TVD stored in whole units) is marked where it first gets there, never where it leaves.
  A value reached more than once (a well that turns upward) is marked every time. A window that
  opens inside a hold marks nothing for it: the value was reached above the window.
- **Never across a gap and never past the reference's first or last sample** - the survey rule
  again: no geometry is stated where none was measured.
- **A named reference the well does not carry is NAMED ("no TVDSS") and draws no numbers.** Falling
  back to measured depth under a TVDSS title is the silent failure this track must never have.
- **"The well does not carry it" is asked of the WHOLE reference.** The screen keeps each
  reference whole and undecimated from the load of the well (`depthRefs`); the viewport reload
  replaces `series` with the visible stretch, and a scale read from that said "no TVDSS" on a well
  that has one as soon as the view was scrolled past its end. And it is said only of a reference
  the last FINISHED load asked for (`depthRefsAsked`): one still loading, or whose load failed,
  leaves its column empty.
- **The step comes from the length the reference COVERS, not from the page or the view.** A
  part-filled last page took its step from the full page height and printed a solid bar of marks;
  it also made a measured-depth scale disagree with the page's own depth column.
- **A curve that is not a depth is refused in the column** ("too many marks" past
  `DEPTH_SCALE_MAX_TICKS`, returned as `None` / `null`), never drawn as the part that fitted.
- **The marks of a piece are COUNTED before any is made.** A loop that stepped a counter through
  the values never ended on a held value too large to step through - an undeclared 1e30 null,
  where adding one to the counter changes nothing - and froze the view or the export.

The column is cleared before its marks are drawn, in both renderers, because the page's own grid
is in measured depth and would read as the scale's marks. On screen TVD and TVDSS follow the
display depth unit (`depthValueFactor`). **The unit of the stored values comes from
`resolve_track_curve_units`** - `workflow::resolved_module_input_unit`, the resolver the print and
the module runner use - and never from a guess at which stored curve serves the name: computed
first, then RAW, then the other sets is the backend's rule, and a screen that restated it applied
a metre unit to values in feet. A reference that is not a depth is shown as stored, and a unit of
`F` alone is a temperature, never feet. The print shows stored values, so its header states their
unit. In Layout properties,
turning a curve track into a depth scale sets its curves aside (the first would be read as a
depth) and turning it back restores them; a curve cannot be dropped on a depth scale in the track
header for the same reason. Pinned from both sides, in both languages, by
`a_depth_scale_marks_the_depth_where_the_reference_reaches_each_round_value`.

Shading coloured by a curve (2026-12-30) — `CurveStyle` gained `fill_by` and `fill_palette`, both
optional and left out of a saved layout when unset. On a shading to a track edge (`fill` left or
right) `fill_by` names the curve whose VALUE picks the colour: a gamma ray shaded by itself, a
clay volume shaded by the gamma ray. **Which curve colours a shading is asked through ONE
function per language** - `CurveStyle::colour_by` / `fillColourBy` - and it answers only for an
edge shading: a crossover, a stack, a flag and facies blocks have colours of their own. Five
rules. **The colouring curve is a curve of the SAME track**, read on its own min, max and axis
(its own name colours a curve by itself) - the crossover rule again; a name that is not in the
track shades NOTHING, never one plain colour, which would read as an ordinary shading. **The ramp
is cut into `PALETTE_STEPS` = 32 colours, the same on screen and in print** (`palette_bin` /
`paletteBin`, `palette_hex` / `paletteHex`), because the screen draws one colour per draw; the
print merges neighbouring intervals of one colour into one shape. **An interval takes the colour
of the MEAN of the colouring curve's two ends**, or of its upper end alone on a stepped curve,
which holds that value. **A value past the scale's end takes the end colour** - a colour is not a
place, so it is not left out as an off-scale point is. **A missing colouring value, or one with
no place on a log axis, is never painted** - the flag rule. Three things the first review of this
change found, each now pinned. **The colouring curve is read with its own reader**
(`sample_at_depths` / `sampleAtDepths`): the shared display reader answers a sample's own depth
from the pair of samples ABOVE it, so a sample just below a gap read as missing and the first
interval after every gap went unshaded - the crossover and the stack still read that way, and
changing the shared reader would redraw every saved one. **A curve coloured by its own name is
ITSELF**, not the first curve of that name: with one curve twice in a track, the second on a
backup scale, the first is another scale. **Both curves are fetched WHOLE on screen**
(`trackCurveRequests`): thinned for display, an interval's colour was the mean of a bucket's
lowest and highest sample - a clean sand drawn in the colour of a silt - and a short gap inside a
bucket was painted across. And in print **every coloured shading of a track is drawn before any
of its lines**, as the screen draws all fills first; curve by curve, a shading hid the line of
every curve listed before it, usually the one that colours it. The print has no key for the ramp
yet; the screen's track header shows it. The two ramps are viridis and `earth`
(pale sand to dark shale, lightness falling by an even step, measured); a ramp that does not
change steadily in lightness cannot say "more", so do not add a rainbow here. Pinned from both
sides, in both languages, by
`a_shading_coloured_by_a_curve_takes_the_ramps_colour_for_that_value_and_missing_is_never_painted`.

The printed page header: a well block, upright titles on narrow tracks, and a header cell
for the depth column (2027-01-02) — Jauhar, on a printed composite: *"Look at header and that annoying space,
refer to techlog and geolog header system"*, and of the page's title box, *"this header as
well"*. The first page's box held a title and two lines in 32 mm; and the header band of every
page was as tall as the longest list in any track, so a 13-layer mineral column cost 45 mm a
page and every other track carried that height empty. What he had settled for the header of his
own layouts in the reference suite is what this follows: ONE well block holding everything, in
small type. Six rules.

- **The well block lists only what the well holds** (`well_block_lines`): the name, then three
  short columns of "label: value" lines with the unit in the label and the value in bold. A
  property the well lacks is left out WITH its label; "TD: -" reads as a value that was looked
  for and not found. Position is printed only where both coordinates are held. The block is
  18 mm (`HEADER_H_FIRST`) for two lines and one pitch more for each line its fullest column
  holds past two (`well_block_h`, which the page arithmetic asks): the 14 mm it gave up goes
  to the log.
- **The project's logos and its company, project and author lines are ONE project document**
  (`print_header` / `default`, `PrintHeaderDoc`), written by the Composite pane's Page header
  box and read by `fetch_header` and `header_logos`. *"Not this, but part where well name and
  company logo exist"* (Jauhar, 2027-01-02, of the head of his own layouts). Up to two logos
  stand at the block's left, side by side, as tall as the block's text, each in its own
  proportions and never wider than 45 mm; the name and the columns start after them. **A logo
  is stored as the JPEG the pane makes of the chosen picture, on white, no taller than 360 px**:
  a JPEG is the one format the PDF writer carries, and a transparent logo flattened without a
  ground prints on black. **A logo whose bytes cannot be read is left out and takes no place**,
  never framed: the limit of two is counted after the unreadable ones are dropped. Logos are
  numbered after the plates of the same render, so the PDF names every picture once. A project
  with no such document prints the block without logos or extra lines.
- **A long list is listed in its own track header, and there is NO legend band.** For one
  day (the first form of this change) a run of seven or more names on one scale stood in a
  legend under the well block and its track header kept only the scale. He had it taken out
  the same day: *"Put circled legend back to original position, as i said reset em"*. The
  names of a mineral column belong over the column. So the band is again as tall as the
  fullest list (`track_header_h`, at most `HEADER_MAX_LINES`), and the empty room above a
  short list in the other tracks is the price of that; do not bring a legend band back to
  save it without asking him. `scale_runs` stays as the one statement of which neighbours
  share a scale line.
- **The page's own depth column has a header cell** (`draw_depth_column_header`): the frame
  a track header has, and up the middle of it what the column counts in, its unit and the
  print scale ("MD (ft)  1:500"). It had no frame and no words, and stood as a blank at the
  left of every page (*"dashed zone still blank"*). **It is written in the middle of the
  part ABOVE the page's first depth number**: that number stands on the cell's lower edge,
  and `DEPTH_NUMBER_ROOM` (4.2 mm: its size, its lift above the tick and clear space) is
  left to it. The first form started the text at the lower edge and printed it over the
  number (*"Overlap"*). The scale is left out before the depth is cut. It is on every page,
  not the first alone.
- **A colour mark is drawn as what its entry is** (`Mark`, `push_mark`): *"Differ legend in
  header by its own type such curve, fill, points etc"* (Jauhar, 2027-01-02). A curve read
  by its line is a stroke of that line across the mark's box, in its colour, thickness and
  dash; a point series drawn as points is the diamond its samples are printed as; an entry
  read by its area (a stack layer, a class, a box plot, a histogram) is the filled box.
  One box for all three said what colour an entry was and not what to look for in the
  track. **The stroke and the diamond are stated once** (`line_stroke`, `POINT_R`): the
  track and its header draw from the same statement, so a thick or dashed curve looks in
  the header as it does in the track. **The rule of 2026-12-31 that a layout's marks are
  one size is about the BOX, and it stands**: a stroke is as long as the box is wide and a
  diamond sits in its middle, so the names still start in one column. A hatched shading of
  a curve read by its line is still keyed in a second box beside the stroke, and a ramp
  still stands where the mark would. A shading with no hatch is still not keyed; keying
  it is a change to a pinned rule and needs his word.
- **A narrow track that lists nothing is titled UP its header** (`title_is_upright`: under
  `UPRIGHT_BELOW` = 9 mm, no entry and no class key, never a depth scale). Across, a flag
  track's title wrapped onto two or three lines above a note ("flag") that said less than the
  title, and each wrapped line made the band of the whole layout taller. Written up, it is
  whole, takes no line across, and the note is not printed. It is a drawing of its own
  (`DrawOp::TextUp`): a quarter turn about its start, in the SVG and in the PDF.
- **The title has a cell**: a rule under its last line where the header lists several entries
  or a class key, and the lines start `HEADER_TITLE_H` (6 mm) below the top. A track with one
  curve prints the header it always did, with no rule.
- **What this does NOT change:** the left-aligned names of a header's own lines and the one
  size of a layout's marks (the 2026-12-31 rulings stand: he was asked, and said keep left);
  class keys; the running
  header of later pages; and the ON-SCREEN track header, which still lists every curve in its
  track. Not done either: a print date, a spud date and a well status in the well block (the
  project holds none of the three, and a date taken from the clock would make two prints of
  one page differ).

The entry "The printed track header lists every curve (2026-12-30)" below stands as written.
Pinned from both sides by
`the_depth_column_has_a_header_cell_that_says_what_it_counts_in`,
`a_header_mark_is_a_line_for_a_curve_a_diamond_for_points_and_a_box_for_an_area`,
`a_narrow_track_that_lists_nothing_is_titled_up_its_header_and_any_other_across`,
`the_well_block_lists_only_what_the_well_holds_and_is_as_tall_as_its_lines`,
`the_well_block_carries_the_projects_logos_at_its_left_and_the_text_starts_after_them` and
`the_page_header_document_is_read_with_every_missing_part_empty_and_a_logo_keeps_its_proportions`.

The log view's track header follows the print (2027-01-02) - Jauhar had asked for the header
to be put right *"in both layout and composite"*, and with the printed header settled said
*"go ahead with the on-screen header"*. Measured on an eighteen-track field layout before the
change: a header band of 340 px, 26 lines for a mineral column of 13 (each layer under a line
of its own that said "stacked"), headers up to 35 px away from their own tracks, and flag
tracks whose names were cut to one letter. After: 228 px, 14 lines, 0.02 px. Seven rules.

- **Neighbours on one scale and axis share ONE scale line, under their names**
  (`viewerChrome.ts` `headerRuns`): the print's rule (`scale_runs`) carried over, so a scale
  line is always the scale of the names above it, back to the line before. A stack is one
  quantity on its FIRST layer's ends and axis, whatever a later layer's own say, also where
  another curve is listed between two layers. **Two curves share a line only where their ends
  are the same AS SHOWN**: a temperature curve is shown in the display unit, so the same stored
  ends are two scales while one of them is converted.
- **Editing a shared line changes every curve it is the scale of**, each stored in its own
  unit; for a stack that is its first layer and no other. That is what sharing the line says.
  A curve is given a scale of its own in Layout properties, and then has its own line again.
  **A typed scale is ONE undo step** (`onUndoableEdit`, the snapshot taken before anything is
  stored): it was never undoable, and one value now moves eight gas curves at once. Typing
  the value a line already shows changes nothing and pushes no step.
- **Flags and class curves have no scale and share a note** ("flag", "class blocks"). A class
  curve with a key of names stands alone: its key follows its own row.
- **Point series are grouped among themselves** (`pointRuns`), never with a curve: a curve's
  scale is typed here and a point series' is not. A series shown as text states no scale.
  This is the one place the screen does not group as the print does.
- **A header is exactly as wide as the track under it.** The tracks share the width by their
  weights and nothing else. A header with padding or a border of its own adds that before the
  width is shared, so narrow headers came out too wide and wide ones too narrow. `.track-header`
  carries neither: its rule is an inset shadow and its padding is its children's, and
  `min-width` is 0. **Do not put padding, a border or a minimum width back on it.**
- **A narrow header that lists nothing by value is titled UP its height**
  (`headerListsValues`, class `lists-nothing`, and a container query at 56 px): the print's
  rule at the width where a name no longer fits on screen. Its curves keep their marks, so a
  click still hides one and the row's tooltip names it; the cut name and the note are not
  shown. **A container query styles what is inside the container, never the container**, so
  the header is the container and its title and rows are what change.
- **The cell over the depth axis says what the axis counts in** ("MD (ft)", written up it),
  and **a point series is marked by a diamond**, the glyph its samples are drawn as. The
  header said a round dot "as it is drawn in the track", and the track never drew one.

What it does not do: a track with one curve keeps its name row on screen (the row is what is
clicked to hide the curve), the marks on screen keep their own sizes, and the band still
caps at a third of the pane and scrolls past it. In titles-only mode a narrow flag track's
upright title makes that strip as tall as the longest such title. Checked in the running
application on the field layout at 1900, 1100 and 800 px, in the three header modes, with a
shared line edited and put back. Pinned from both sides by
`neighbours_on_one_scale_share_one_scale_line_in_the_track_header_and_a_header_is_as_wide_as_its_track`
(a header that shares nothing and one that shares everything both fail it).

Shading to a fixed value (2027-01-02) — Jauhar, on a printed quality track shaded from its
left edge: *"In geolog baseline from 1 to log curve"*. `CurveStyle` gained `fill_base`, optional
and left out of a saved layout when unset: on a shading between a curve and a reference
(`fill: "curve"`) it is a FIXED VALUE to shade against instead of another curve - a quality
curve shaded from 1. Four rules. **Whether a shading has a fixed value is asked through ONE
function per language** - `CurveStyle::baseline` / `fillBaseline` (in `fillPatterns.ts`) - and
it answers only for `fill: "curve"`: a fixed value left on any other shading is not read.
**Where it answers, `fill_to` is not read**: a shading has one reference. **It is the crossover
drawn against a constant, not a second shading routine**: both renderers build a reference that
holds the value at every depth of the curve, on the curve's OWN min, max and axis, and hand it
to the crossover code, so the two colours (left of the value, right of it), the split where the
curve crosses the value, the hatch, the header key and the gap rule are the crossover's own. On
a log axis a value of zero or less has no place and shades nothing. **The value itself is not
drawn as a line.** In Layout properties the shading "To a curve or a value" takes either in one
box: a number is a value, anything else is the name of a curve of the track. Pinned from both
sides, in both languages, by
`a_shading_to_a_fixed_value_is_drawn_between_the_curve_and_that_value_on_the_curves_own_scale`
and `a_shading_to_a_fixed_value_is_read_through_one_function_and_is_keyed_without_a_reference_curve`.

Hatch over a shading (2026-12-30) — `CurveStyle` gained `fill_pattern`, optional and left out of
a saved layout when unset: the name of a hatch drawn over the curve's shading, the lithology
patterns of a mineral column (dots, dashes, bricks, slanted bricks, diagonal and crossed lines,
horizontal lines, plus signs). Six rules. **Which shadings take a hatch is asked through ONE
function per language** - `CurveStyle::pattern` / `fillPattern` (in `fillPatterns.ts`): a shading
in one colour does (to a track edge, between two curves, a stack layer); a shading coloured by a
curve's value does not, and facies blocks and a flag do not. A name that is not a pattern draws
no hatch. **The hatch is a SECOND shape over the plain shading, never a change to it**: on
screen the shading's own triangles drawn again with the pattern pipeline, in print a `Hatch`
after its `Fill`. So a shading with no hatch is drawn and printed exactly as it always was - no
definition in the SVG, no object in the PDF, the same bytes. **A tile is stated once, in screen
pixels** (`FILL_PATTERNS` in `layout.rs` and in `fillPatterns.ts`), and the print converts it
through `MM_PER_CSS_PX` as it converts a dash, so the hatch is the same size on paper; the build
reads the TypeScript table and fails when the two differ. A stroke may run past its tile: the
screen's shader reads the eight tiles around a point and the print cuts each tile at its edge,
so a stroke that meets a tile edge is stated on both sides of it. A tile holds at most 8 strokes
and 4 dots, the size of the arrays the shader reads. **On screen the tile's rows are counted from
depth zero, not from the top of the pane**, so the hatch scrolls with the rock and does not swim
over it. **In print a crossover or a stack layer gets ONE hatch shape for each unbroken
stretch** - the curve's side going down, the reference's side coming back - not one per sample
interval; where the two curves cross the shape crosses itself and both halves are still painted,
because both files fill by the rule that counts a crossing either way. A gap ends a stretch.
**The PDF tiles are objects AFTER the last page**, found by the name a page writes
(`/SBP_<name> scn`), so `assemble_pdf_with_images` took no new argument and a report gets them
too; a pattern's matrix places it in the page's own points from the top of the page, because a
PDF pattern ignores the transform in force where it is used. The ink is one colour for every
hatch (black at 0.6). Pinned from both sides, in both languages, by
`a_hatch_is_drawn_over_its_shading_and_a_shading_with_none_prints_as_it_did` and
`the_screen_and_the_print_draw_the_same_hatch_tiles`.

The track header shows the hatch (2026-12-31) — two minerals in one colour are told apart by the
hatch, and a key in colour alone cannot say which is which. A hatched shading now shows itself in
the header, on screen and in print. The rules. **Which entry gets one is the same question as
which shading is hatched**, asked through `CurveStyle::pattern` in the print's `header_rows` and
through `headerHatch` (which calls `fillPattern`) on screen - never by reading `fill_pattern` at
the header. **A stack layer is read by its shading alone, so its hatched shading stands where its
plain mark would; any other curve keeps the mark of its LINE and shows the shading in a box
beside it** - the line's colour and the shading's are two statements. **In print the box is
drawn by `push_shading`, the routine that draws the shading**, at the shading's own colour and
strength, so the key cannot drift from the column; the two default strengths have a name each
(`EDGE_FILL_OPACITY`, `CROSSOVER_FILL_OPACITY`) where they were literals, and the screen
states the same two in `plotCanvas.ts`, read by the print's test. **The box is 4.4 by 2.4 mm,
as tall as a header line allows** (the line pitch is 3 mm): a whole tile of the small patterns
and most of a large one. The band's height and the page arithmetic do not change, and a header
with no hatch holds the shapes it always held. **A narrow track keeps its names**: in a printed
track under 11 mm a hatch box is drawn only where the WHOLE name still fits beside it at the
smallest size a name is printed (1.5 mm), and otherwise the plain swatch and the name stay; on
screen the mark is 22 by 10 px and shrinks before the name does (a shrink factor is a share, not an order, so it is 100000 -
at 100 the name still lost a fifth of a pixel and showed an ellipsis). **A shading that is not
drawn is not keyed**: a shading between two curves whose reference is not in the track shades
nothing and shows no box, on both sides. **The colour marks of a printed layout are one size**
(Jauhar, 2026-12-31, twice: first on a mineral column whose hatched boxes sat above small plain
swatches, "not proportional", then on the core tracks beside it, which had no hatch and kept the
small squares). Where any header of the layout keys a hatch (`layout_keys_a_hatch`), EVERY colour
mark of every header is a box of the hatch box's size: a layer with or without a hatch, a curve
read by its line, a point series. A track takes the boxes whole or not at all - from 11 mm wide,
where a box leaves a name at least the box's own width - and a name beside a box is made smaller
(down to 1.5 mm; the floor was 1.7 until a 14 mm track needed 1.6 for a name of eight letters)
before it is cut. A curve read by its line shows its hatch in a second box where the whole name
still fits; where two boxes are too many the line's mark gives way first. A layout with no hatch
anywhere keeps the small swatches it always had. On screen the rule is still per track: a stack
layer with no hatch takes the box in a track that shows one (`boxed`). Three things the key does NOT do: a track with ONE
curve prints the header it always did, hatch or not; a crossover with two colours is keyed in
its first; and a tile is laid from the page's origin, so a box shows the part of it that falls
there. On screen the box is drawn at the shading's strength, as in print. Pinned from both sides by
`a_printed_track_header_shows_the_hatch_of_a_hatched_shading_and_a_plain_one_prints_as_it_did`
and `a_track_header_shows_the_hatch_of_a_hatched_shading_and_none_for_a_plain_one`.

**`distribution.rs` + `distribution.ts` are the shared statistics core and must stay in
agreement** (percentile = R type 7 / NumPy / Excel; Tukey whiskers land on a real sample,
never the fence; a percentile whisker rule reports no outliers; histogram DROPS out-of-range
rather than clamping; empty depth bins are omitted). They are **source-agnostic on purpose**
— they take a bare value slice — because binning core plugs over an interval and summarising
N Monte Carlo realizations at one depth are the same operation. Array logs DO reuse them
unchanged (see below); if that ever needs its own code path the abstraction has been broken.
The Rust side carries the unit tests that pin the numbers.

Array logs (2026-07-30) — `array_logs` is now a real store: one row per
`(well_id, set_name, curve_name, depth)` holding a whole VECTOR of values at that depth
(Monte Carlo realizations, NMR T2 distributions, waveforms). The never-written stub
`(well_id, depth, nmr_t2_distribution FLOAT[])` is dropped by `db::migrate_array_logs_store`
(no backup taken — no code path ever wrote a row to it). **`samples` is a BLOB of explicit
little-endian f32, not a DuckDB list**: it is 4 bytes per value with no text round-trip, and
rule 3 already requires arrays to reach the frontend as bytes cast to a `Float32Array`, so
the stored bytes ARE the wire format. **This table DOES carry a PRIMARY KEY, unlike
`computed_curves` — not an inconsistency**: that ART index costs one entry per SAMPLE, here
one row holds a thousand samples, so it is ~1000x cheaper per value while the protection
matters far more (a duplicate depth row would silently double a realization count and bias
every percentile). Write discipline is still DELETE-then-insert per (well, set, curve).

`montecarlo.rs` gains `persist_realizations` (requires `persist`; off by default) writing
`MC_<KEY>_REAL` alongside the existing `MC_<KEY>_LOW/_P50/_HIGH/_BASE` curves, capped by
`realization_cap` (default 256, clamped 8..1024 — the full 1024 at ~2000 samples is ~8 MB per
curve per well, i.e. 3 GB across a field). **Realization ORDER is preserved and NaNs are
kept**: index `r` must mean the same realization at every depth or a spaghetti trace is not a
trace (the sorted percentile buffer must never be what gets stored). The `>= 8 finite` floor
matches the percentile curves', so stored depths and the persisted curves never disagree
about where an answer exists — pinned by
`persist_realizations_stores_a_matrix_that_reproduces_the_percentile_curves`. Matrices go to
`array_logs`, NOT the versioned archive that holds the curves: the archive exists to make
re-runs non-destructive, and versioning data this size would balloon the file.

`TrackKind::ArrayLog` + `Track.arrays: Vec<ArrayStyle>` (both `#[serde(default)]`) give three
displays over ONE stored matrix — `band` (adjustable low/high percentiles + optional P50
line), `spaghetti`, `heatmap` — which is the whole point: **the percentiles are a display
setting, not a reason to re-run the study**. Drawn in `logViewPanel.drawArrayTracks` (2D
overlay; the GPU renderer allocates the column and skips it, exactly as for point and
well-diagram tracks) and `composite.rs draw_array_series` for print — **keep the two in
agreement**. Rules: values CLAMP at the track edge (continuous data, unlike a point sample
which is skipped); a depth where nothing converged is a GAP that splits the band rather than
being spanned; a failed realization BREAKS its own spaghetti trace rather than being bridged;
heat-map density is opacity of the series colour normalised to that depth's own peak (no
second palette to keep in sync), and out-of-range values are dropped by `histogram`, never
clamped. Spaghetti traces come from `distribution::even_indices`, spread evenly rather than
the first N — the first N of an LHS design is a biased corner of the sampled space.

Image tracks (2026-07-31) — `well_images` + `image_sets` are a real store for
depth-registered PICTURES: petrographic thin sections, core photographs, SEM plates, FMI
snapshots. Deliberately its own table rather than an `aux_data` item — an aux row carries one
number or string, and putting megabytes in `value_text` would drop a blob into every
point-data scan. It follows the universal delivery-set rule (`db::ACTIVE_IMAGE_SET`,
correlated on `i.dataset`, so ONE delivery of each dataset is live); **this table carries a
PRIMARY KEY, and that is the `array_logs` argument again, not a `computed_curves`
inconsistency** — one index entry per PICTURE is free, and a duplicate row would print the
same plate twice.

`depth_base IS NULL` means a POINT sample and it is a petrophysical statement, not a missing
field: a thin section is cut from one plug and has no thickness, so it is ANCHORED at its
depth rather than stretched over a guessed interval. A core photograph delivered with a base
depth spans it for real. That distinction is what `ImageStyle.mode` selects (`anchor` /
`depth`). **Touching is not overlap** (2026-08-27): adjacent core-strip boxes share an edge
EXACTLY at every scale, so both renderers fire their collision handling only when a box
genuinely starts above the previous one's base — pinned by
`touching_is_not_overlap_so_adjacent_core_strips_all_print_in_place`. Where two plates DO
overlap at the current scale, **the screen SKIPS the deeper one, never nudges it** — a plate
moved to make room is a plate attributed to the wrong sand — leaving a depth tick, and zooming
in reveals it; the print, since DEC-090, slides it clear and draws a leader callout back to its
true depth, degrading to the same skip only when the page is full. Aspect ratio is NEVER
distorted: `fit` is
`contain` or `cover` (crop), and there is deliberately no stretch, because a squashed thin
section misstates grain shape, which is the one thing the plate is there to show.

**`data` is a normalized DISPLAY copy, not the delivered original** — a capped JPEG produced
by `images.rs` through ONE Pillow subprocess for the whole delivery (rule 7: subprocess,
never embedded); `source_path` + `src_width`/`src_height` keep the original traceable. Long
edge defaults to 2400 px at q85, adjustable in the wizard because it is the user's trade-off
between project size and zoom, not a constant to hide. Without Pillow the import still works
for anything the WebView decodes (stored verbatim) and only JPEG is `printable`; TIFF needs
Pillow and says so by name. Import is **probe → confirm → commit** like the core wizard:
`parse_depth_from_name` guesses a depth from each filename (a token qualifies only with a
decimal point or ≥3 integer digits, so the `01` of `BLSO-01` is never read as 1 m; an
adjacent increasing pair separated by one `-`/`_` becomes an interval) and every guess is
shown in an editable table before anything is stored.

`TrackKind::Image` + `Track.images: Vec<ImageStyle>` (both `#[serde(default)]`). Geometry
lives in **`composite.rs image_box` and `logViewPanel.imageBox`, which must stay in
agreement** — the print has to place a plate where the screen did. The viewer holds
METADATA only (`list_well_images` never selects the blob) and fetches pixels per plate as
they scroll into view, capped at `IMAGE_CACHE_MAX` bitmaps that are `close()`d on eviction
and on dispose. **PDF export embeds the JPEG bytes UNTOUCHED** via a `/DCTDecode` image
XObject — `assemble_pdf_with_images` builds object bodies as BYTES (a JPEG is not valid
UTF-8, and base64/hex would inflate a photographed core by a third); `assemble_pdf` still
delegates with an empty list and is pinned byte-identical by
`a_page_with_no_images_writes_the_same_pdf_it_always_did`. `report.rs` must collect images
too — it embeds the composite pages verbatim, so forgetting would reference plates it never
wrote. SVG export inlines a base64 data URI so a delivered file is self-contained. A plate
the PDF cannot embed prints a **named frame**, never a silent gap, so a deliverable can be
checked against the delivery list. Digitizing the plates (OpenCV) is a deliberately separate
later phase; nothing here decodes pixels in Rust.

Office deliverables (2026-07-31) — `office.rs` writes the study as a formatted multi-sheet
**Excel workbook** (Plot ribbon -> Deliverables -> Workbook...), the first consumer of a shared
Python-office spine. `office_support()` probes xlsxwriter/python-docx/python-pptx/openpyxl in ONE
subprocess so a dialog can say what is missing *before* a save dialog appears, and name the
interpreter to install into. **Rule 7 throughout**: the workbook is written by a subprocess, the
native PDF/SVG/LAS paths stay the default, and a missing package fails only this button -- which
is also why the real round-trip test is `#[ignore]`d, so the green gate can never depend on it.

**The runner is deliberately dumb.** Every petrophysical decision is made in Rust and arrives as
a `Sheet` of typed `Cell`s (`Num` / `Text` / `Blank`); the Python side only knows how to draw a
table. So the workbook and `report.rs`'s PDF are two renderings of ONE decision rather than two
implementations that can drift -- the Pay Summary sheet is deliberately the same rows, same
flags, same conventions as the printed table.

Two rules govern the numbers. **Numbers stay numbers**: a cell carries the value with a number
*format*, never a preformatted string, because a text column cannot be pivoted or re-averaged,
which is the only reason to want a workbook. **A blank is not a zero**: where `n_classified == 0`
the well was never interpreted over that zone and net/N-G/HPV are 0 for want of an answer, not
because the sand is wet -- the PDF prints "-", the workbook leaves the cell EMPTY, which is the
one value Excel's own AVERAGE/COUNT skip. `Cell::Blank` serializes as JSON `null` and the runner
SKIPS it; do not "helpfully" write 0 there. Gross is geometry and stays a number regardless.

The **Field Summary** sheet carries TWO N/G columns on purpose, because they answer different
questions and quoting one as the other is a reserves error: `N/G (field)` is sum(net)/sum(gross),
the volumetric ratio, while `Mean N/G` is the average of the per-well values, which is what the
Field Dashboard plots. PHIE and SWE are **net-weighted** (matching `dashboardPanel.ts`'s
`weightedMean`), zones are ordered **shallow to deep by mean top**, and wells that were never
interpreted are counted in their own column rather than dragging an average toward zero. The
export runs `stats_only` -- saving a spreadsheet must never write FLAG curves or version a log
set, the same reasoning the dashboard follows.

Word twin + the stdin encoding rule (2026-07-31) - `office.rs` also writes the **editable
.docx twin** of `report.rs`'s PDF (report pane -> **Save Word...**, and the Batch button's
format select for one file per well). It carries the cover, the pane's editable methodology
table, the zone parameters in the PDF's shape and the pay summary; **the composite log pages
stay in the PDF on purpose** - they are drawn at a true print scale, and a picture pasted into
a document stops being at that scale the moment anyone resizes it.

A document `Block` reuses the workbook's `Sheet`/`Column`/`Cell` model, so **one table
definition is rendered three ways** (PDF, workbook, Word) and cannot drift. The one deliberate
divergence: `Cell::Blank` prints as a DASH in the Word document (`Block::Table.blank_text`) but
stays an EMPTY cell in the workbook. Same decision, two correct renderings - Excel's arithmetic
skips a blank, a document has no arithmetic and a reader's eye needs the mark the PDF prints.
Like the workbook the Word export runs `stats_only`, so unlike the PDF path it writes nothing
back to the project (the pane skips `bumpDataVersion` for it).

**Every Python runner MUST read `sys.stdin.buffer`, never `sys.stdin`.** A piped child's TEXT
stdin decodes with the Windows ANSI codepage (cp1252 here) while `serde_json` emits raw UTF-8,
so any non-ASCII character arrives as mojibake - an en dash in a well name came out as three
junk characters, and a Greek rho came out as a byte pair plus a lone surrogate. `json.loads`
accepts BYTES and assumes UTF-8, which is what was actually sent. `ml.rs` and
`python_engine.rs` always did this correctly; `images.rs` did NOT - a plate whose path held any
non-ASCII character failed with a bare "No such file or directory" naming a filename nobody
had - and is fixed here. Pinned by `a_word_document_keeps_non_ascii_text_intact` (ignored,
needs python-docx). Same family as `parsers::read_text_file`: bytes must be interpreted, never
assumed.

Asset-team deck (2026-07-31) - `office.rs` also writes the **PowerPoint deck** (Plot ribbon ->
Deliverables -> **Deck...**, `deckDialog.ts`), completing the office set. Slides are built from
the pay-summary DATA with matplotlib figures, **deliberately not from composite pages**: a
composite is drawn at a true print scale, and python-pptx embeds PNG/EMF rather than vectors, so
a pasted log plot would be a picture that stops being at 1:200 the moment anyone resizes it.
That was Jauhar's explicit call when the choice was put to him.

Slides: title, scope-and-cutoffs, field roll-up by zone (the workbook's `field_sheet`, a FOURTH
rendering of the same table definition), net + HPV per zone, N/G / PHIE / SWE distributions, a
well ranking by HPV, and a closing slide **naming every well that produced nothing** - the
honest counterpart to every average before it. `DeckSpec.flag` picks ONE cutoff level (default
PAY) and the title slide says which; mixing PAY with SAND on one axis would be three questions
in one picture. 16:9, one subprocess for every figure and the deck.

Three rules the runner must keep. **Box statistics are computed by `distribution.rs` and passed
in matplotlib's `ax.bxp` vocabulary** - never `ax.boxplot(raw)`, which would apply matplotlib's
own percentile convention and make the deck disagree with the Field Dashboard for the same
wells; `BoxSpec.n` rides along because a box drawn from three wells is not the statement a box
from ninety is. **A `None` in a `Series` is a gap, not a zero** - the zone still gets its axis
label but no bar, the same statement the workbook's blank cell makes. **Long tables continue on
further slides** (`DECK_ROWS_PER_SLIDE`) and the well ranking is capped at `DECK_RANK_WELLS`
with the cap stated in the slide note - a deck is read from across a room, and a silent top-N
reads as "all of them". Like every other export here it runs `stats_only` and writes nothing
back.

Saved ML models (2026-07-31) - a fitted model is an ARTIFACT now, not a by-product.
`MlRequest` carried the training wells and the apply wells in ONE call, so the model died with
the subprocess: there was no way to train on the cored wells and apply THAT SAME model to the
rest of the field later, and "which model produced this PERM curve?" had no answer. A refit on
different data is a different model.

`ml_models` (schema in `db.rs`, picked up by `create_schema` on every open - no migration) holds
a joblib dump in `data`, plus the description every reader needs: task, algorithm, ORDERED
feature curves, target, params, metrics, the wells that actually contributed, n_train,
standardize, the scikit-learn version that wrote it, and a note. **PRIMARY KEY is the
`well_images` argument again** - one index entry per MODEL is free, and a duplicate would make a
cited model ambiguous. `list_ml_models` NEVER selects `data`; only `apply_ml_model` fetches it.
Names are unique and auto-suffix like a delivery set (`PERM_RF` -> `PERM_RF_1`): **retraining
makes a NEW model rather than replacing the one an existing curve was made with**, which is the
provenance the whole feature exists for.

Three contracts. **The scaler travels with the estimator** in the same dump - refitting a
StandardScaler on the apply wells would be a different transform, and the predictions would be
quietly wrong rather than obviously broken. **Feature ORDER is part of the contract**: the
artifact carries its own feature list, `apply_ml_model` drives the fetch from the MODEL's list so
a caller cannot restate or reorder it, and `ML_APPLY_RUNNER` re-checks inside the artifact and
REFUSES rather than predicting - a model fitted on [GR, RHOB] fed [RHOB, GR] returns confident
nonsense nothing downstream can catch (pinned by
`a_model_refuses_a_matrix_whose_columns_are_in_the_wrong_order`). **Saving never fails a run**:
the model is stored AFTER the curves are written, so a storage problem costs the artifact, not
the work, and says so in `MlResult.notes`.

Supervised only. Clustering and reduction are fitted on the very wells they are applied to by
construction, so "apply it later" would mean something different - and supervised classification
with a FACIES/litho target is already the train-on-cored-wells route. Applied curves record
`ml:apply:<model name>` with the model id in provenance. UI: "Save model as" (supervised only)
plus a **Saved models** list in `mlDialog.ts` with Apply to scope / Rename / Delete.

UI language (2026-07-19) — `src/i18n.ts` translates visible DOM text (+ title/placeholder/
aria-label/optgroup-label) to Bahasa Indonesia / Basa Sunda by exact-phrase dictionary
lookup, live via MutationObserver. English is the source language: keep writing UI strings
in English; add dictionary entries only for phrases that read naturally translated —
**technical terms (Thin Beds, Monte Carlo, Pickett, mnemonics) stay English by design**
(Jauhar's explicit request). `data-no-i18n` skips a subtree (used on the language select
itself). Never key dictionaries on user data strings (well/layout/curve names).

ML suite shipped (2026-07-19, Phase 10-4) — `ml.rs` + `src/ui/mlDialog.ts`
("ML Models…" in Petrophysics). scikit-learn subprocess, same protocol style as
python_engine.rs (JSON header line + raw f32; stderr last line = error; keep runner
messages ASCII). Algorithm ids in the TS catalog and ML_RUNNER must stay in sync.
Supervised (regression/classification) fits on pooled labelled samples from train wells;
unsupervised (clustering/reduction) fits on the POOLED apply wells — field-wide by
construction. Cluster ids are reordered by ascending mean of the FIRST feature curve
(same convention as facies.rs — put GR first). Rust masks incomplete rows and scatters
predictions back NaN-padded; outputs = base name + suffix (`_PROB`, `1..n`). Autoencoders
intentionally not wired (needs PyTorch).

P1/P2 field-review series shipped (2026-07-19/20, from Jauhar's ROADMAP §4 click-through):
**P1-a** right-click/reload lockdown + double-click-to-edit + workflow builder as a pane;
**P1-b** crash safe-mode + autosave + unsaved-change indicators; **P1-c** log sets
(versioned outputs RAW/EDIT/FINAL, provenance, catalog search, input-set selection on
module runs); **P2-a** tops/petrography/XRD/perforation CSV-TXT imports; **P2-b**
Petrel-style interactive tops editor (`topsEditor.ts`; Svelte 5 is now available for new
UI); **P2-c** well-pin semantics rework + multi-select with inverse; **P2-d** log-view
layout interaction (collapsible headers, curve move/copy, borders, scoped readout,
right-click curve editing); **P2-e** Histogram v2 and **P2-f** Crossplot v2 (per-plot
properties dialogs, box plot/cumulative/percentiles, marginal histograms, regression
options, log-safe colormaps, opt-in overlays).

Chartbook overlay library shipped (2026-07-20) — `src/ui/chartOverlays.ts` (GENERATED —
do not hand-edit; regenerate with `tools/chartdig`, see its README) holds **19 vector-
digitized Schlumberger-2013 chart defs**: CNL Por-11/12, APS Por-13/14 (APLC+FPLC),
adnVISION675 Por-16, EcoScope Por-18 BPHI + Por-19 TNPH, PEF Lith-3/4, sonic-neutron
Por-20 TA+FO, density-sonic Por-22 TA+FO (+7 mineral points), Pe-K / Pe-Th/K Lith-1,
Th-K clay Lith-2, Umaa-ρmaa MID Lith-6. Crossplot option `chartOverlay` (replaces the old
`dnOverlay`; normalize migrates fresh→por11 / salt→por12); `matchOverlayAxes` gates
drawing to matching axis pairs (either orientation) + log-state; the Properties dialog
groups the chart select by applicability to the current axes.

Senior audit banked (2026-07-20) — `AUDIT-2026-07-20.md`: 35 confirmed findings
(5 review dimensions, each finding adversarially verified), triaged P0–P3 in **ROADMAP
§4b** — that section is the active correctness/perf backlog. Six fixes already landed:
pay-summary PERM semantics (missing PERM now FAILS an active cutoff — numbers changed),
LAS declared-NULL honored + multi-word well names, case-insensitive computed-curve
lookup, true depth-scale print ratios, tops-editor overwrite undo.

**`REVIEW.md` is the user's pending click-through checklist — keep it current when
shipping features.** Full roadmap and deferred items: `ROADMAP.md` (**§4b = senior-audit
backlog, priority-ordered P0–P3**; Phase 9 remaining: lazy catalog loading / decimation
cache / UI responsiveness + 2000-well stress fixture — write-path perf and the **per-well
parameter override table** (`wellParamsDialog.ts`, 2026-07-30) both done; Phase 10 done:
facies + block track + GMM + full ML suite — supervised facies = ML classification with a
FACIES/litho target; remaining ML deferral: autoencoders). Shipped 2026-07-30: multi-well
context overlays on crossplot/histogram/Pickett (T-SHELL-16, shared machinery in
`plotCommon.ts`), Pickett v2 completion, and the **MID plot module** (`lithology.rs` —
UMAA/RHOMAA feeding the Lith-6 overlay, with a real Por-11 crossplot-porosity lookup).
Open follow-ups: CSV import into the per-well parameter grid, and a per-well colour-stability
rule for the multi-well overlays.

Import sets shipped (2026-07-30, T-IMP-02) — the Geolog/IP curve-set model. `ingest.rs`
`LasImportOptions {set_name, attach}`: Import LAS opens a set dialog (`importSetDialog.ts`,
suggestion from the filenames' common token — `blso*_fprooh.las` → FPROOH); with attach ON
(default) a file whose well name matches exactly ONE existing well lands as a new named set
on that record (generic store only — `standard_curves` is never touched on attach); set
names auto-suffix per well (`FPROOH` → `FPROOH_1`, never overwrite). DLIS import asks for a
set too (RAW = legacy replace-and-count path, anything else suffixes). Wells pane ▸ twisty
expands well → sets → curves (`objectTree.ts`, lazy per-well catalog). **Resolution
contract: set RAW keeps ABSOLUTE priority in `fetch_generic_curve_aligned` — only a
name RAW answers neither by mnemonic nor by family falls through to attached sets. Do not weaken
this; it is what keeps every pre-set-era project byte-identical.** Among the attached sets the
choice is NOT by set name. This entry said it was until 2026-12-30, and that stopped being true
when a curve gained a pin and a final flag: `equations::resolve_generic_curve_decision` takes an
exact mnemonic before a family match, then a pinned curve, then one flagged final, then the most
recently modified, and the rule that decided is recorded with the run (`CurveResolutionRule`).
So where several delivered sets hold the same mnemonic and RAW holds none, an unqualified name
reads the copy modified last unless one is pinned or flagged final - a module has read a mud-log
copy of a resistivity curve that way. Name the input set, or pin the curve, where it matters.
Pinned by `a_raw_family_match_beats_an_exact_mnemonic_outside_the_working_set_until_raw_is_absent`
and `a_module_run_records_the_final_curve_identity_and_both_rejected_candidates_then_records_the_reflagged_choice`.
Example datasets:
`dataset for test/examples/` (generated by `tools/make_example_data.py`, parsed as fixtures
by `example_data_test.rs` on every gate run — includes the malformed `bad_*.las` pair).
Core/aux import v2 shipped (2026-07-30, T-IMP-07/-10/-11) — probe → confirm → commit.
`parsers::probe_core_table` (role guesses incl. WELL/WN with prefer-textual candidate
choice, per-column type sniff, units-row skip, percent + depth-unit detection) +
`ingest::import_core_table` (rows route per normalized well name, exactly-one-match rule,
unmatched/ambiguous reported never guessed, blank cells skipped, ft↔m conversion to the
project unit, per-well replace + dedup). `coreImportDialog.ts` confirms the mapping once
BY HEADER NAME and re-resolves per file (multi-select, `.txt`/tab/semicolon sniffed).
Aux imports route by a WELL column the same way. Jauhar's standing requirement: **BLSO is
an exemplar, not the spec — imports must accept any delimited text with mixed column
types**. Completed by `CoreMapping.extras` (2026-07-30): columns no core role claims are
carried into `aux_data` from the same wizard — `parse_core_table_mapped` returns them as
RAW TEXT + header names (`MappedCoreTable`), `import_core_table(..., extras_dataset)`
(default "CORE") writes them at the converted plug depths, typed PER CELL (numeric →
value_num, else value_text), blank cells skipped, riding the plugs' depth-dedup so they
stay aligned; replace-on-reimport per (well, dataset). **Extras are stored VERBATIM — no
percent/unit conversion; do not add one silently.** `extras` is `#[serde(default)]`, so
older IPC payloads still deserialize.

Delivery sets are UNIVERSAL (2026-07-30, T-IMP-08/-12) — **every non-curve store** follows
the set model: core plugs, SCAL Pc, deviation surveys and every point dataset (`aux_data`:
XRD, CEC, oil show, petrography, perforations, core extras), with a deliberately DIFFERENT
resolution rule from curves: curve sets are read together (RAW priority, others fill gaps),
but two such deliveries measure the SAME plugs or samples, so **exactly ONE core set, ONE
SCAL set, ONE survey and one set per (well, dataset) are active, and every reader follows
them**. `core_data.set_name` (PK well_id,set_name,depth) + `core_sets`;
`well_path.survey_name` + `well_surveys` (active/source/datum/imported_at);
`aux_data.set_name` + `aux_sets` (PK well_id,dataset,set_name); `scal_pc.set_name` +
`scal_sets`. On the PK-less tables (`aux_data`, `scal_pc`) `set_name` is the LAST column —
the Appender is positional and migrated DBs get it appended, so fresh and migrated schemas
must agree. **All such reads go through the shared SQL fragments `db::ACTIVE_CORE_SET` /
`ACTIVE_SURVEY` / `ACTIVE_AUX_SET` / `ACTIVE_SCAL_SET` (the aux one correlates on
`a.dataset`, so one query spans every dataset and still sees one delivery of each) — a
reader that forgets the filter silently unions two deliveries and doubles a φ-k cloud, a
mineral count or a Pc curve; keep new readers on the fragment.** Core EXTRAS are written under the core set's own name, so switching a
well's core switches its extras with it. `db::migrate_point_data_sets`
rebuilds pre-set-era projects (rows become RAW/active — byte-identical readings; core/well_path
are rebuilt for the PK, aux_data/scal_pc only ALTERed + back-filled + registered), idempotent,
backed up per RELEASE §3.2, wired into `project::open_and_migrate`. Imports take a name
(`import_core_table(..., set_name)`, `import_deviation_csv(..., survey_name)`,
`import_aux_file(..., set_name)`, `import_scal_files(..., set_name)` — the files selected
together are ONE delivery), resolved PER WELL via `resolve_core_set_name`/`resolve_survey_name`/
`resolve_aux_set_name`/`resolve_scal_set_name` (auto-suffix, never overwrite), and the new set
becomes active. **`set_active_survey` MUST
re-materialize TVD/TVDSS** (the Tauri command does) — stale stored TVD would keep feeding
height calculations the old geometry. `shift_core_depths` and `update_core_sample` act on the
ACTIVE set only. UI: `dataSetsDialog.ts` (Data → Tools ▾ → Data Sets…, four sections) + the
Wells-pane ▸ tree, which lists Core / SCAL / Surveys / Point data under each well with ● on
the live one and **double-click** to switch (single click is inert on purpose; delete stays
in the dialog).

## Open-path hardening (2026-07-30 — from the BLSO 2.5 GB field report)

Every file-backed open runs `db::tune_connection`: DuckDB's memory_limit is capped at
default/4 clamped to [1 GiB, 4 GiB] (the engine default is ~80% of RAM — it ate ~6 GB of an
8 GB field machine); `SANDIBUMI_DB_MEMORY` overrides verbatim. `db::engine_copy_to`
(ATTACH + COPY FROM DATABASE) is the ONE copy primitive — it writes live rows only, so every
copy is compacted; migration backups, **Save As** and **Compact Project** (Data → Tools ▾)
all go through it. `project::compact_project` rewrites the project at the same path:
engine copy → row-count verification over EVERY catalog table → connection swap under the
DbState mutex → original parked as `.pre-compact-<ts>.duckdb` (never deleted by us); any
failure renames the original back. User-visible one-time events (migration backups, memory
cap, compaction, a ≥10 s open) go through `db::boot_note` → the `boot_report` command →
status line + process history — **never eprintln alone; a built exe has no console, which is
how a 15-minute one-time migration looked like a hang.** DuckDB files never shrink on
DELETE (module re-runs bloated BLSO to ~4× its live size), so point users at Compact
Project when a long-lived project drags.

## An open project may take only so much scratch space (2026-12-31)

What a query cannot hold in the memory cap it writes to disk beside the project, and the
engine's own limit on that is **90 % of the FREE disk**. One grouped query over a whole field
archive wrote 41.5 GB, filled the drive and took the application down with it. An open project
now carries a cap, and a query that needs more is refused while the project stays open.

- **The cap is a quarter of the free space on the project's drive, at most 16 GiB**
  (`db::scratch_cap_bytes`, free space from `GetDiskFreeSpaceExW`). **No floor**: on a nearly
  full disk a small cap is the point, and a floor above what is free would be no cap. Where the
  free space cannot be asked, nothing is set and the engine's rule stands. `SANDIBUMI_DB_TEMP`
  overrides the cap verbatim (for example `32GiB`); a value the engine does not take as a size
  falls back to the computed cap, never to no cap. A folder on a share is asked with a trailing
  separator, which that call needs.
- **The engine counts ONE total for the project, not one per query.** A heavy query and a
  workflow's reads spilling at the same moment share it. And the cap is worked out ONCE, from
  the free space at the open: it is not followed as the drive fills later. Both are limits of
  this cap, stated so that nobody reads it as more than it is.
- **It is set at the END of `project::open_and_migrate`, not with the memory cap at the start.**
  The one-time upgrades of an older project rewrite whole tables. A project must never fail to
  open, and fall into the recovery ladder, for want of scratch space it was always allowed
  before. Do not move `cap_scratch_space` into `tune_connection`.
- **The refusal is worded once** (`db::scratch_refusal`, applied in `run_readonly_query`): what
  was refused, why the limit is there, and what to do - ask for less at a time, or raise the
  limit. The engine's own text names a setting and a PRAGMA the SQL panel cannot run. **It is
  recognised by the engine's own phrase for that refusal** ("failed to offload data block"),
  never by the setting's name: an error for a mistyped column echoes the user's SQL, and a
  query may well name the setting.
- **Its note begins "DuckDB scratch", and the status line hides it as it hides the memory
  note** (`main.ts`, `ribbon.ts`): both are recorded in the history at every open, and neither
  may sit over the project's name or over a note that says a project was backed up.
- **Save As and Compact Project are not what the cap bounds.** Measured on a 15 GB project,
  the copy took 238 MiB of scratch space. (That copy failed for another reason, the 4 GiB
  memory cap; see "A large table is copied in pieces" below.)
- **After the refusal the connection answers the next query.** That is the half that matters:
  a cap that left the project unusable would be the crash again with a politer message.
- **It is a backstop, not a way of working.** Reading samples of a field study one well at a
  time is still the rule; the cap is what happens when someone does not.

Pinned from both sides by
`a_query_that_needs_more_scratch_space_than_its_cap_is_refused_and_the_project_stays_usable`:
the same query runs once the cap is lifted, the connection answers after the refusal, a
project that is still being opened carries no cap, the open path sets it after its last
upgrade, and an error that merely names the setting is left as the engine wrote it.

## A copy that fails leaves nothing attached (2026-12-31)

`db::engine_copy_to` is the one copy primitive (Save As, Compact Project, migration backups).
It ran ATTACH, COPY and DETACH as one batch, and a batch stops at the statement that fails: a
copy that failed left its target attached under a fixed name, so every later copy on the same
connection was refused for a name already in use - one failed Save As ended Save As for the
session. The three are now separate statements and the target is detached whether the copy
succeeded or not; the copy's own error is still what the caller gets. `compact_project` also
removes its half-written copy when the copy fails; it used to leave a file the size of the
project on the drive that was short of room. Pinned from both sides by
`a_copy_that_fails_leaves_the_project_able_to_be_copied_again`.

## A large table is copied in pieces (2026-12-31)

The copy was ONE statement, `COPY FROM DATABASE`, which copies each table in a single insert.
**An insert into a table with a primary key keeps, in memory, an index of everything it has
inserted until it commits, and that memory is not the kind the engine can move to disk.**
Copying the imported-curve store of a field study (`curve_samples`, 134 million rows) needed
more than 9 GiB. Under the 4 GiB memory cap Save As, Compact Project and every migration
backup of that 15 GB project failed after four minutes with an out-of-memory error - and a
storage upgrade that backs the project up first aborts when its backup fails, so such a
project would not have opened in the next build that carried one. A table of the same size
with no key copied in 18 seconds.

`db::copy_into_attached` now copies the catalog by the engine's own copy (`(SCHEMA)`) and the
rows table by table; a table of more than `COPY_PIECE_ROWS` (eight million) is copied in pieces
of that many, each its own statement, so each commits. Measured on that project, through the application under its normal 4 GiB cap: Save As failed after 239 s before, and completes in 731 s now with a 13.5 GiB copy. The copy was then compared with the original: 47 tables with the same row counts (1,181,689,510 rows), every row of the three large tables hashing the same, the stored order the same at fifteen sampled places, both sequences at the same number.

- **The pieces are taken by row position, in order**, so the copy keeps the source's row
  order. The bound is the last row's position, not the row count: a piece that falls in a
  stretch of deleted rows copies nothing.
- **A table is copied after every table it refers to** (`tables_parents_first`). The engine's
  one-statement copy does not do this: with a row in an integrity-quarantine table it failed
  on the foreign key. The project's own child tables happen to sort after their parent by
  name; the order does not rely on that.
- **A sequence carries on from where the source's stands.** `curve_meta_modified_seq` decides
  which of two curves was modified last, so a copy that restarted it would pick the wrong
  curve with nothing to say so. The `(SCHEMA)` copy carries it, and the test checks the next
  number in both copies.
- **No transaction is put round the pieces.** One transaction is exactly what held the index
  in memory. The caller holds the connection for the whole copy instead (Save As and Compact
  hold the mutex; a migration backup runs before anything else can), so nothing writes to
  the project between two pieces. A new caller must do the same.
- **Do not go back to the one statement to save lines**, and do not raise the memory cap for
  the copy instead: it would work on a machine with the memory and fail on the field laptop
  the cap exists for.

Pinned from both sides by
`a_large_table_is_copied_in_pieces_and_the_copy_is_the_engines_own_to_the_last_row`: the copy
made in pieces is compared with the engine's own copy of the same project - tables, columns,
keys, indexes, views, every row in stored order, each sequence's next number - and more
statements ran than there are tables with rows.

## Reads are pooled; the write is not (2026-08-23, #129)

`reader_pool.rs`. The module runner's per-well `rayon` loop reads through `ReaderPool::read`, which
locks the connection mutex only long enough to MINT a handle and never for the read itself. Measured
on the real 100-well chain: **38.57 s → 27.72 s (1.39×)**, lock contention **357,347 ms → 116 ms**,
every row count and every real-data value unchanged (`docs/PERF-POOL-STAGE2-2026-08-23.md`).

- **The write path is NOT pooled and must not be.** Every write still takes `db.lock()` and reaches
  `ancestry::write_versioned_rows_batch_raw`. DuckDB single-writer is what protects the file, and a
  writer pool is recommended against BY NAME in `PERF-POOL-RISK-2026-08-23.md` §4 — no modelled
  return, and it splits the one transaction covering a chain step.
- **The generation stamp is the whole protection against a stale handle, and there is no second
  one.** `Connection::try_clone` produces a handle that outlives the connection it came from and
  keeps answering rows out of the OLD file. It was assumed Windows would refuse to rename a file
  with an open handle and give a loud backstop; that was MEASURED and is false. So every swap goes
  through `DbState::install`, which is the only place `invalidate` is called, and a source gate pins
  that there is exactly one such place.
- **Lock order: the pool's lock alone, or under the connection mutex. Never the reverse.**
  `install` holds the connection and calls `invalidate`, so a `read` holding the pool lock while
  reaching for the connection would deadlock the two. `read` releases the pool lock before it
  touches the connection, and takes the connection FIRST when it has to mint.
- **A read whose project was replaced mid-flight returns an ERROR, not an answer.** The job guards
  (`chain::any_active || jobs::any_active`) make that window nearly impossible, but they are a check
  followed by an action, so the stamp is re-checked on completion. A failed chain step saying so is
  the outcome to want; an interpretation computed from one project and written into another is not
  detectable downstream.
- **Do not raise `MAX_IDLE` expecting more speed.** 8 handles and 32 rayon threads measured ~3.3
  effective concurrent readers — the limit is memory bandwidth and DuckDB's own internals, not the
  handle count. The number to beat is 1.39× on the field fixture, PAIRED.

## A list never carries a run record (2026-12-30)

A run writes many curves and holds ONE record (`log_sets.params_json`, up to a megabyte after a
long workflow). `equations::list_computed_catalog` used to select that record for every curve and
put it in its `GROUP BY`: for one well of a field study, 12 records became 98 million characters,
the query took 68 s, the start-up asked for it twice, and every screen waited three minutes behind
it. Measured on the same query: 0.11 s without the record in the grouping, 69 s with it.

- **A list names the run (`set_id`) and says whether it holds a record (`has_ancestry`).** The
  record is read once, by its run, when it is asked for (`equations::log_set_ancestry`, the
  `get_log_set_ancestry` command behind the catalog's Ancestry button). Do not add the record, or
  any column of that size, back to a per-curve or per-sample query - least of all to a grouping.
- **Reduce to names before joining.** `list_curve_catalog` joined every computed sample to the
  unit tables and then took the distinct names: 2.9 s against 0.13 s with the names made distinct
  first, for the same lines.
- **The Curve Catalog is read when it is shown.** It is a tab of the Inspector, hidden while the
  Equation Editor is in front, and `InspectorPanel.refreshCatalog` returns at once while it is
  hidden. Every start-up used to read the hidden catalog three times (the panel's constructor and
  the first call of each of its two subscriptions, which fire on subscribing): the well's curve
  lists and its whole version history, for a tab nobody had opened. Choosing the tab, and
  `focusCatalog`, unhide it and THEN read it. **A panel that subscribes to the selected well or to
  the data version is called once per subscription as it is built**: anything costly it reads
  there is read at every start, shown or not.
- **The version list is sent without the parsed record.** `LogSetEntry.ancestry` stays for a
  caller in this process (a re-run reads it) and is not serialised; `has_ancestry` is.
- **The version list is sent with a short account of each version, not its stored text
  (2026-12-31).** A screen gets `params_brief`, `inputs_brief` and `degradations_brief`: the
  parameters stored beside the run record by name (a number or short text by its value, a list
  or a group by its size), each input curve once with the set and version it was read from,
  and the degradation events counted by module and kind. `params_json` and `degradations`
  stay on `LogSetEntry` for a caller in this process and are not serialised; the stored inputs
  had no reader in this process and are no longer held on the entry.
  One well's list was 8.9 million characters and is 0.19 million; a single workflow version
  held 6,023 events, and the tooltip that was the only reader showed about the first thousand
  characters of it all. **What does not fit is counted, never cut** (`join_brief`): half a
  parameter reads as a different parameter. The whole record is behind the Ancestry button.
  **The time to build the list did not change** (about 1.5 to 1.9 s for that well in a debug
  build): it goes into reading the curve names from the archive and parsing every version's
  record to say whether it is complete, not into sending. Do not put a stored text, an event
  list or any per-version column of that size back into what is sent.
- **How it was found, because the first attempt found nothing:** a command cannot be timed by
  wrapping `window.__TAURI_INTERNALS__.invoke` (it cannot be replaced). The commands travel as
  requests to `ipc.localhost`, so the WebView's own network events give each command's send and
  return times through the debug port. The command that holds the others is NOT the first to come
  back: the WebView sends six requests at a time, so time each suspect alone afterwards.

Pinned from both sides by
`the_computed_curve_list_carries_no_run_record_and_the_record_is_read_by_its_run`,
`the_version_list_sends_no_parsed_record_and_a_caller_in_process_still_reads_it`,
`the_version_list_sends_a_short_account_of_each_version_and_a_caller_in_process_reads_the_stored_text`
and `the_curve_catalog_is_read_when_it_is_shown_and_not_while_its_tab_is_hidden`.

## The build record — the contracts, and where the reasoning lives

Everything named below shipped and was field-verified. On 2026-08-07 the reasoning moved into
`docs/record_*.md` so it is read when it is needed rather than loaded on every session. **What
stayed here is the binding half.** Each line is an invariant a session must not break; the document
behind it is why. Read that document before touching the code it describes — the reasons are the
part that says which alternative is wrong, and most of these are wrong *silently*.

### `docs/record_calibration.md` — fitting a saturation model to the user's own data

RtC coefficients · the IMTS S-factor · fluid contacts and the two FWLs

- **A fit is the algebraic inverse of the module's own equation, never a re-derivation from the
  method note.** `qv_at` is shared by `sw_rtc` and its fit, `cec_theo_at` by `sw_imts` and its fit —
  so a change to the saturation equation breaks the fit visibly instead of leaving a calibration
  that quietly no longer inverts it.
- **What is being calibrated for is DECLARED, never inferred.** RtC refuses without a water zone;
  the S fit takes clay from the curves the RUN will use, not from the XRD table.
- **A term that is not jointly identifiable is held fixed and echoed, never fitted** — RSF beside
  (a, b, c), the literature CECs beside S.
- **The fit is never bounded; when a fitted coefficient exceeds `sw_rtc`'s manifest box, the BOX
  is what moves** (C0 −1.4458, then B_QV 1.4529 — both now on A_CAP's bracket). Each coefficient
  rides the scale of the input it multiplies, so a tighter per-coefficient box has no physics
  behind it — never add a fit-side or Apply-side gate against the manifest range instead.
- **Accepting a calibration is ONE transaction and one undo** (`db::set_zone_param_batch`), the
  held-fixed constants go in the same batch or not at all, and **a `None` DELETEs the row rather
  than writing zero** — a parameter silently pinned to 0 keeps computing.
- **A contact QC group is (type, compartment, marker SET).** Two compartments are not in pressure
  communication; pooled, the fit lands between them and flags both.

### `docs/record_core_depth.md` — putting core back on the log's depth scale

- **Like-for-like maximises r; a proxy maximises |r| and reports which sign won.** Core gamma
  against wireline GR must agree in sign; core porosity against GR co-varies *inversely*.
- **The whole correlogram is returned and nothing is applied automatically** — one sharp peak and a
  comb of near-equal peaks are the same number and completely different situations.
- **A candidate shift must keep 75% of the best-populated shift's pairs**, or sliding the core off
  the end of the log wins on a handful of plugs that correlate by chance.
- **A shift moves the plugs AND the measurements made on them, in one transaction**, and which
  deliveries ride along is RECORDED (`on_core_depths`), never guessed from a set name.
- **`core_data.depth_orig` is the record and nothing ever shifts it**; it stays the LAST column,
  because the Appender is positional.
- **The inverse is computed by the backend — a caller must never negate the deltas itself.** Two
  barrels that never overlapped can land on overlapping ranges once each moves by a different amount.
- **`core_registrations` is an event log**: an undo appends a reversal rather than erasing the row
  it reverses.

### `docs/record_petrography.md` — measuring a thin section

- **A plate is refused unless it DECLARES what the measurement needs** — impregnated for the pore
  rule, a matching stain for the mineral rule, a scale for anything dimensional. None of these can
  be read off the pixels: the evidence for "this is blue epoxy" is the blue about to be measured.
- **Scale is a field-of-view WIDTH, never µm/px.** The stored copy is resampled, so µm/px belongs to
  whichever copy it was measured on; "this picture is 2.5 mm across" is true of every copy. Every
  geometric setting is likewise a FRACTION of the picture, never a pixel coordinate.
- **The preview comes from the SAME code as the measurement** — the runner returns the overlay, so
  what the user tunes against is literally what gets measured.
- **A resolution threshold stays in PIXELS** (`min_pore_px`, `min_grain_px`, `MIN_PLATE_PX`): it
  states what the picture can resolve, and must mean the same thing on a plate carrying no scale.
- **An apparent answer and a corrected one get DIFFERENT item names** — `GRAIN_D50_APP` beside
  `GRAIN_D50_W`, `CLS_` (classifier) beside `MIN_` (stain rule). One name meaning either cannot be
  quoted in a report.
- **Both colour guards stay, and they cover for each other.** `scene_dominated` refuses a plate
  whose own median hue is pore-coloured; `band_missed` refuses an empty answer, but **only on a
  normalized run**, because without a reference there is no evidence the band works anywhere.
- **Tuning until a median looks right is how a segmentation that has stopped discriminating passes
  for a good one.** Judge a delivery on rank agreement, and only WITHIN one cored interval — a
  cross-interval coefficient mostly rewards telling porous rock from tight.
- **Plug QC uses each measurement ONCE, drops anything past the depth tolerance and never snaps
  it**; Pearson and Spearman answer different questions and both are reported.

### `docs/record_core_imaging.md` — reading a core photograph

- **Conditioning is non-destructive and BAKED.** `source_data` is written once (by a `COALESCE`
  inside the UPDATE), every later edit re-renders FROM it, and the result is baked into `data`
  because the PDF embeds those bytes untouched.
- **`CoreRecipe::colour_only` is written field by field, never with a struct spread** — a new field
  has to be classified as framing or as light deliberately, or a whole run silently inherits one
  box's crop.
- **The strip and the trace lay a box out from ONE statement of the lay-out**, so they cannot
  disagree about which row is shallowest or which way a row runs.
- **A trace is `CPHOTO_*` and will never be `VSH` or `LITH`.** The same dark band is mudstone in one
  core and oil stain in another; under a name every module reads as lithology, an uncalibrated curve
  is a wrong answer that computes and plots.
- **A saved trace is resampled onto the well's own depth frame by box AVERAGE**, and an output depth
  with no photograph inside it is NaN — `computed_curves` join by exact depth match, so a curve at
  the photograph's own sampling reads back all-MISSING.
- **The light is DECLARED, never detected**, and `CPHOTO_FLUOR` is condemned only on a whole-run
  P10 > 0.95 — deliberately not the per-plate scene test, because a UV frame is not mostly background.
- **`ImageStyle.fit: "stretch"` is only for a picture whose two axes are both imposed from outside**
  — a depth strip. A plate is never stretched.

### `docs/record_data_tools.md` — getting data in, and a log set with its own sampling

- **A window is a THICKNESS, never a sample count**; nothing invents a sample except Fill Gaps,
  which flags every one; an output is never the input's own mnemonic.
- **Every output name is resolved in ONE place** (`workflow::resolve_output_names`) and **a module
  returns its DECLARED key**, never a name it built itself.
- **A computed curve is never stored under a standard log's name, by any writer.** GR, RHOB and
  the other standard columns are read from the imported log first, so a computed copy under that
  name is never read and makes the well's LAS export refuse. The refusal is worded once
  (`schema_vocab::shadowed_by_standard`) and sits where a current-store log set is created
  (`ancestry::create_complete_log_set` and `create_complete_log_sets_batch`), before a version is
  allocated, so an equation, an ML run, a net flag and any later writer are covered; a saved
  equation is also refused at save. It is deliberately NOT in `CurveAncestry::validate`: that runs
  on every read of stored history and on Reframe's own-frame write, where a re-framed GR is
  correctly still GR. Pinned from both sides by
  `a_computed_curve_cannot_be_stored_under_a_standard_logs_name`.
- **An equation run may name an input log set, and its result is written on the depths it read.**
  `run_equation` takes `input_set` (the editor's Input log set row). An imported set is read on its
  own depths, so a helper curve can reach rock the standard logs stop short of. Both engines read
  through `equations::fetch_equation_frame`; with no set named it is `fetch_curve_frame`, the call
  an equation has always made, and NOT `fetch_curve_frame_from_set` with an empty name, which is a
  different read. Pinned from both sides by
  `an_equation_run_on_an_imported_set_reads_and_writes_on_that_sets_depths`.
- **A run on an imported log set records the curve of that set it read.** The reader takes a
  curve the named imported set holds from that set by exact mnemonic, whatever else carries the
  name; `ancestry::try_resolve_ancestry_input` now decides it the same way and FIRST, before the
  run's own earlier step, because that is the reader's order. It used to fall through to the
  general choice and name RAW's curve for a value read from the delivery. The arm applies only
  where the reader uses the imported frame: no computed log set of that name on the well, and the
  set holds the mnemonic itself, never a relative of the same family. Pinned from both sides by
  `a_run_on_an_imported_set_records_the_curve_of_that_set_it_read`.
- **Reframe writes to the ARCHIVE only.** The ordinary write path DELETEs a curve's rows first, so a
  re-frame through it would blank the readable interpretation and report success doing it.
- **Changing a frame is Reframe's job and cannot be a module.** A module returns a vector aligned to
  its input frame, so it cannot change the sample count at all — `frame::block` upscales by replacing
  values at the well's own depths, which is why it needs `draw_style: "step"`. `resample`,
  `regularize` and `align` live in `reframe.rs` for that reason, not as Frame modules.
- **A shared step is not a shared frame.** `TargetSpec.align` puts every well of a run on ONE top,
  base and step; without it each well anchors on its own first depth, so wells re-framed at the same
  step land on depths that never coincide — and every read here is an exact depth match. Depths a
  well has no data for come back MISSING, the same rule a borrowed `match_well` frame follows.
- **Regularize takes the source's OWN median spacing when no step is given** — the operation is "make
  this uniform", not "make this coarser". Combined with `align` across wells it REFUSES instead,
  because electing one well's spacing would silently make that well the standard for the field.
- **A set-qualified imported curve plots and exports on that set's own stored depths.** Viewport
  filtering comes before disposable display decimation, whose structural endpoints retain the true
  whole-well extent, and neither screen nor SVG/PDF writes/resamples. Curve Catalog statistics scan
  finite values, Wells/Set expansion uses metadata inventory, and a normal LAS delivery is one
  decoded parse plus one atomic columnar transaction. The full contract is in the record below.
- **A percent column is percent because the FILE says so** — units row first, then the column
  header, the same two sources in the same order the depth unit has always used. A median above
  1.5 does mean percent; the converse does not hold, and tight rock quoted in percent used to land
  a hundred times too high. **The definitional bound outranks the declaration**: porosity and
  saturation are bounded at 1.0, so a column carrying 22 is not a fraction however loudly its units
  row says `V/V`. 1.0 is a definition, not a chosen cutoff — do not add one.
- **LONG / WIDE / BLOCK is declared, never sniffed.** A depth is the number that carries a UNIT, and
  a label line is rejoined with the file's own DELIMITER — joined with a space, `4640,0 ft` becomes
  a depth of zero.
- **A plug sits at one depth.** `array_logs`' primary key means a duplicate fails the whole curve's
  write, so duplicates are named before the import, grouped by the file's own well column.
- **An import never eats a delivery**: every set name auto-suffixes per well.
- **Normalize's reference pair has no default and the run refuses without one** — a pair from one
  basin is the wrong pair in another, and the output looks plausible either way.
- **A missing inclination is not a vertical station — the station is DROPPED and reported, never
  substituted.** Reading a blank INC as 0° asserted a vertical station and moved every TVD below it
  (173 m on a three-station survey); leaving the station out instead lets minimum curvature draw its
  arc between the neighbours that *were* measured, which reproduces a constant build exactly.
  Refusal survives only where there is nothing to draw between: no INC column at all, or not one
  station carrying a usable inclination. Dropped stations ride out on `CoreImportResult.warnings`
  and the import pane stays open showing them — a survey that quietly got shorter is its own
  silent failure.
- **A missing AZIMUTH never costs a station** (Jauhar, 2026-12-28, reversing the 2026-08-20 rule
  that dropped a deviated station without one). An inclination-only survey is a real delivery, and
  dropping left six wells of one field with no TVD at all. The station is kept, its azimuth is
  STORED AS MISSING (NaN - never 0, which would be a hole pointing north that nobody measured), and
  `deviation::minimum_curvature` reads a missing azimuth as 0 deg in the dogleg term only. That
  convention is the reference suite's and was identified, not assumed: it reproduces its TVD on 11
  real surveys within 0.007 ft, while holding or interpolating a neighbouring azimuth misses by up
  to 0.39 ft. A deviated station kept this way is reported (`DeviationSurvey.no_azimuth`); a
  station declared exactly vertical is not, because `sin(inc) = 0` multiplies its azimuth out of
  the answer, and no verticality tolerance is invented. Anything that ever draws a plan view from
  `well_path.azi` must treat NaN as unknown. Pinned by
  `a_station_with_no_azimuth_is_kept_for_tvd_and_its_azimuth_stays_missing`.

### `docs/record_fixes.md` — findings that moved numbers

- **A constant chosen as a physical SIZE goes through `units::metres_in`** (`metresInStored` on the
  frontend), never straight into the stored depth column. A contrast window, a merge cluster, a
  correlation window, a flag threshold — each is an amount of ROCK, and left bare it measures 3.28×
  less of it on a foot project with nothing to say so. The conversion is EXACT; a round foot number
  would be choosing a new parameter rather than restating the one that was chosen, which only
  `same_depth_tolerance` may do because six inches is a real anchor.
- **A partial failure is a WARNING, counted at the evaluator and never inferred from the output** —
  counting missing output samples would flag every equation ever run over a washout.
- **A run that reports failure must not also version an interpretation.** `answered` is the one
  helper deciding the Processing item state, whether a log-set version is allocated, whether
  anything is written, and what the result says.
- **A batch never writes two wells to one file**, and the well name is resolved BEFORE the render so
  success and failure name the same thing.
- **A geothermal gradient is well-scoped and a per-zone override is refused by name**; a pressure
  gradient is deliberately not, because a pressure step at a top is a real compartment.
- **A requested permeability cutoff is always active.** Lacking a measured PERM is not an exemption
  — the resulting zero is flagged as absence of evidence, wherever the number is read.
- **PHIE is floored at `modules::PHIE_FLOOR` (0.001) at the curve and at every pay path** — never at
  zero, which would make "shale has no effective porosity" and "the arithmetic went negative"
  indistinguishable, and never on the declared-unlimited `PHIE_DEN`/`PHIE_DN`.
- **`PITTMAN_TABLE1` holds the published table in full and the shipped rows carry no coefficients of
  their own.** The family is non-monotone below ~11% porosity and that is the paper's own
  arithmetic, not something to correct.
- **Missing clay evidence is not zero clay.** In `sw_imts` a gap in ONE mineral curve reads as zero
  of that mineral, but a sample where BOTH VKAOL and VILL are missing is refused outright — Qv = 0
  collapses the excess-conductivity term, so it would otherwise ship an Archie answer under an IMTS
  method flag. Measured zeros still reduce to Archie, and the two cases are pinned against each
  other; the S-factor calibration has always drawn the same line.
- **A survey states no geometry past its last station.** `deviation::sample_at` returns NaN below
  the surveyed range rather than freezing TVD, because a zero vertical increment over real hole is
  not a trajectory; above the FIRST station it continues vertically from that station, which is
  `minimum_curvature`'s own anchor assumption and the only reading where TVD never exceeds MD.
- **A curve's absence and a curve's hole are different states, and a fallback written for one is
  wrong for the other.** `sw_height`'s measured-depth fallback fires only when the well carries no
  TVD curve at all; a gap in one it does carry withholds the sample, because switching depth
  reference mid-well is not a fallback. Same rule as `sw_rtc`'s `has_cbw`.
- **An edit of a standard log is written to both stores, or to neither.** The log view and an
  equation read a standard log from the standard column; a module run reads its imported copy
  (`overlay_resolved_native_standard_inputs`). An edit that rewrote the column alone showed on
  screen and was ignored by every run. Both writers of an edited standard value - `curve_edit`'s
  standard arm, which the undo also goes through, and `db::update_standard_sample` - ask
  `equations::imported_copy_of_standard_log` BEFORE they write and then write both in one
  transaction. Where the copy is not sampled at the well's standard depths the edit is refused
  by name with nothing changed: made to the column alone it would be the half-applied edit this
  ends. A well with no imported copy is edited as before, because a run then reads the column.
  **A new writer of `standard_curves` after import must do the same.** Pinned from both sides by
  `an_edited_standard_log_is_what_a_module_run_reads`.
- **A read path never writes, and the generic-store back-fill belongs to the OPEN.**
  `ancestry::try_resolve_ancestry_input` used to run `db::migrate_standard_curves_to_generic_store`
  - the whole project's back-fill - lazily whenever a curve was missing, then retry. One shared
  connection ran it once and it was invisible; N reader connections meant N rayon threads each
  running the whole write and colliding on `curve_meta`'s primary key, which is what broke #129's
  connection pool. It was also unreachable in production: `project::open_and_migrate` is the route
  every open takes and runs the back-fill before any well can be read, and a LAS import (the ONE
  production writer of `standard_curves`) marks its own wells done inside the import transaction.
  A fixture that wants a readable legacy project asks for one by name -
  `db::insert_standard_curves_as_opened_project` - and a fixture that also writes its own
  `curve_meta`/`curve_samples` rows is an IMPORTED project, so it must NOT be back-filled or the
  repair invents a competing identity for a curve that already has one.

- **A top with nothing below it starts no zone.** `zones_from_tops` used to give a marker at the
  base of the logs ("Bottom Logs", "TD") a zone whose base was its own top, and a run records
  every zone of the well - so that one zone refused every module run on the well, in fifty wells
  of one field study, with a message that named neither the well nor the zone. The marker still
  ends the zone above it. A zone of no thickness that reaches a run some other way is refused BY
  NAME, with the fix (`ancestry.rs`), and a chain says which well. Do not relax the refusal into
  skipping the zone: what a run records as "every zone of the well" is a data-integrity statement.
- **A chain knows a step's outputs by the names the run WRITES** - the rename and the run's
  prefix (`workflow::prefixed_output`), as every other reader of a step's outputs takes them.
  Known without the prefix, a later step that read the prefixed curve found no producer for it
  and the chain refused, and the chain's own record named a curve that was never written.
  Pinned, with the zone refusal, by
  `a_prefixed_step_feeds_the_next_step_and_a_zone_of_no_thickness_is_refused_by_name`.
- **A version holds a curve once, across the steps of a run.** A workflow writes every step into
  ONE version. A later step that writes a curve an earlier step of the same run wrote used to ADD
  its rows to the archive beside the earlier step's, while the current store showed the curve
  once. Two steps of one module share that module's check-flag name, so ten shale-volume steps
  left the flag ten times per depth: 23.7 million extra rows on one field study, and 150 versions
  that could never be restored, because a restore refuses two rows at one depth. The later write
  now replaces the earlier one of the SAME version (`ancestry::drop_own_earlier_copy`, called by
  each of the three writers that append to an existing version). It is the one place the write
  path removes archive rows: it names the run's own set ids and must never name another's.
  **A version written before this still holds its copies and a restore still refuses it** - do
  not relax that refusal to let it through; running the workflow again makes a version that
  restores. **The check flag keeps the module's name, so of several steps of one module the
  stored flag is the last step's**; giving each step its own flag is a naming decision, not a
  fix. **Count the archive of a field study one well at a time**: a single grouped query over all
  of it needed more scratch space than the disk had and took the application down. Pinned from
  both sides by
  `a_later_step_of_one_run_replaces_the_curve_an_earlier_step_wrote_and_other_versions_keep_theirs`.
- **A clamp names a limit that is the sample's own value.** `limit` writes its two limits into
  the event's text, and a run's events are grouped by text. Where a limit is computed per sample -
  the porosity ceiling in the shale-reduced and smooth modes, sonic PHIE under that sample's
  limited PHIT, the Archie irreducible bound carried into effective space - every clamped sample
  was an event of its own: 789 events for 806 clamped samples in one density-porosity step of one
  well, and 6,023 events in one workflow version. Those three sites call `limit_named`, which
  puts a name where the number was, so the samples share one event and its count says how many.
  **The value returned is `limit`'s to the last bit**, and a limit that is a parameter or a
  fixed number is still printed in the words it always had - so an older record and a new one
  read the same there. (A limit that is COMPUTED per sample is named even where it comes out the
  same at every depth, as it does for the ceiling where there is no shale: the name says which
  limit it is, and the parameter is in the run's record.) **A new clamp whose limit is computed per sample calls
  `limit_named`; do not print the number.** What the event no longer holds is each sample's own
  limit, which the run's parameters and curves give back. A version written before this keeps
  its events as they were written. Pinned from both sides by
  `a_clamp_names_a_limit_that_is_the_samples_own_value_and_still_prints_a_constant_one`.
- **The Wyllie compaction correction acts zone by zone (2026-12-31).** With `OPT_CP` on,
  `phi_son` divides by `Cp = DT_SH/100` only where the shale transit time is above 100 us/ft. At
  or under 100 the division would raise porosity, so that sample takes no correction: it is
  computed exactly as with the option off, and the run's record counts it under its own branch
  name. Until this ruling (DEC-099, superseding DEC-012) one such zone refused the whole well: on
  one field study 41 of 49 wells had no corrected sonic porosity, each for one compacted zone,
  while their shallow uncompacted zones are where the correction belongs. It is the rule both
  cited vendors state. **Do not put the refusal back, and do not apply the division under 100**:
  the test fails either way. RHG80 and FIELD_OBSERVED never take the correction. Pinned from
  both sides by
  `the_wyllie_compaction_correction_acts_only_where_the_shale_is_slower_than_100_and_never_raises_porosity`.
- **An ML run reads and writes the log sets the pane names (2026-12-31).** The ML pane's
  Input section names an input log set and an output log set. Data QC, Compare algorithms,
  Apply and Distribute each sent them; **Run Model did not**, so a fit read the current values
  whatever the picker showed and wrote to the default set. On a field run that meant a
  survey-derived TVDSS where the delivered one was chosen, the well's own depths where the
  delivery's were meant (259 against 278 thousand rows), and checks on the Data QC tab that
  described data the model was not fitted on. Nothing on screen said so. Pinned from both sides
  by `run_model_sends_the_input_and_output_log_set_the_pane_shows`.
- **Who trained a model is ONE list, `ml::fitted_wells` (2026-12-31).** The wells selected for
  training, less those that gave no usable row, less those a whole-well blind split held back.
  The role stamped on each curve (`ml_well_role`), the count beside it, the wells and the row
  count a saved model names, and the training inputs a curve's ancestry cites all read it. They
  used to read the SELECTION: thirteen blind wells were each recorded as "trained and applied -
  this well's own rock is part of what the model learned from", the sentence a report prints
  beside the curve; and a selected well that carried none of the curves was cited as a training
  input, which refused the write of EVERY well, after the fit, under a message naming a curve
  and no well. The runner itself was always right - it never refits on the blind wells - so the
  scores did not move; the record did. A blind well's role now begins "held blind", and the
  curve's record names the blind wells. **A new record of who trained a model reads this list,
  never `train_well_ids`.** Pinned from both sides by
  `a_well_held_blind_is_recorded_as_held_blind_and_only_fitted_wells_are_cited_as_training`.
- **A named input set is said to be what it was (2026-12-31).** `ml_set_note` used to tell every
  user of an imported set that it "does not need choosing here" and that the rows were "the ones
  you wanted either way". That stopped being true when a run on an imported set began reading
  the set's own depths and its own copy of a curve. An imported set is now said to have been
  read as one, and only a well with neither a log set nor an imported set of the name is
  reported as read from the current store. Pinned by
  `an_input_set_that_is_a_delivery_is_said_to_be_read_as_one_and_a_well_with_neither_is_named`.
- **The picture of a blind score is sent to the screen and stored nowhere (2027-01-01).** A
  regression run with a blind share returns `MlResult.blind_plot`: predicted against measured for
  a sample of the blind rows, the error histogram, and each blind well's own R2, RMSE and mean
  error. Until then a run had a blind score and no picture of it; the crossplot existed only
  under Compare algorithms, where its points are cross-validation predictions. Four rules.
  **It is taken out of the runner's metrics where they are parsed** (`MlRun.blind_plot`, in the
  one function every fit goes through), because the metrics are stored with the saved model and
  in the record of every curve the run writes, and two thousand points in each is the run-record
  growth this project has paid for before. Do not read it back into the metrics. **The crossplot
  is a sample and says so; the histogram and the per-well scores are every blind row**, so they
  agree with the run's own RMSE and mean error. **A row beyond the histogram's axis (the 99.5th
  percentile of the absolute error) is counted and stated, never drawn into the last bar.** **A
  well whose measured values do not vary has no R2: a dash, never zero.** The mean error
  (`bias_blind`, predicted minus measured) is a score and IS kept. A run fitted in coverage
  segments sends no picture. Pinned from both sides by
  `the_blind_picture_agrees_with_the_blind_score_and_is_stored_nowhere` (needs scikit-learn),
  `the_blind_picture_names_its_rows_by_well_and_sends_no_runner_index` and
  `a_run_with_a_blind_share_draws_its_picture_once_and_lists_the_blind_wells_worst_first`.
- **A fit that gave up AND answers worse than the mean writes nothing (2027-01-02).** A supervised
  run whose optimiser stopped at its iteration limit, and which scores below the trivial answer,
  writes no curve and saves no model; every well of the run is refused with the reason, and the
  scores stay in the result so the attempt can be read (`ml::unconverged_write_refusal`,
  `metrics["not_written"]`). It used to write its curve to every well under a job that read as
  clean: on a field run, a density curve at R2 -4.86 in 48 wells. **Both halves are needed, and each
  alone is a wrong rule.** A fit short of its limit that still scores well is a usable model with
  a caveat already said; a fit that FINISHED and scores badly is a finding the user is owed a look
  at. The score is the most honest one the run has: blind rows, else cross-validation, else the
  fitted rows. Trivial is the target's mean for a regression (R2 below zero) and the commonest
  class for a classifier. The rule is asked BEFORE the model is saved and before any well is
  written. A clustering has no score and is not refused. Pinned from both sides by
  `a_fit_that_did_not_converge_and_answers_worse_than_the_mean_writes_nothing`.
- **A support-vector fit has two bounds, and its target is standardised (2027-01-02).** It reads at
  most `SVM_DEFAULT_MAX_ROWS` (6,000) rows, a seeded draw the result states ("fitted on 6000 of
  191586 rows"), and may take `SVM_DEFAULT_MAX_ITER` (100,000) inner iterations. The 500 of
  2026-08-08 is superseded: it bounded the time by stopping every real fit short, so the default
  was a model nobody could use. The row cap bounds the time now (the cost grows with about the
  square of the rows), and the iteration bound is set above what a capped fit takes; it is still
  finite, and that is still pinned. Measured on a 48-well density test: 6,000 rows converged in
  about 26,000 iterations and 13 s and scored level with gradient boosting on blind wells.
  **For a classifier the share is drawn from EACH class and a class keeps at least five rows**: a
  facies with forty rows in two hundred thousand would otherwise miss the draw and never be
  answered. **The wrapper that draws the rows exists only while fitting** (`row_capped`,
  `unwrap_row_cap`): a saved model is plain scikit-learn, because a class defined in a runner
  script cannot be found by the runner that applies the model. Do not cap the rows with
  scikit-learn's bagging wrapper: with a class missing from its draw it fails in `predict_proba`.
  **SVR fits a standardised target** (`TransformedTargetRegressor`): C and epsilon are amounts of
  the target, so unscaled they mean one thing for a density in g/cc and another for a permeability
  in mD; epsilon is now in standard deviations of the target and the pane says so. Both defaults
  are shown in the pane and emitted to the runner from the one constant. Pinned from both sides by
  `a_support_vector_fit_is_bounded_by_default_and_both_sides_agree`,
  `a_support_vector_fit_reads_a_drawn_share_of_a_large_table_and_its_target_is_scaled` and
  `a_capped_classifier_keeps_a_rare_class_in_its_drawn_share` (the last two need scikit-learn).
- **A cluster table is told the run's curve order (2027-01-02).** Cluster ids are numbered by the
  ascending mean of the run's FIRST input. Each row of the table holds its curves as a JSON object,
  and an object's keys arrive in alphabetical order, so the table alone cannot say which curve was
  first: a run on GRN, DT_CLEAN, RHOB_CLEAN was captioned "numbered by ascending DT_CLEAN" over ids
  that ran from low gamma ray to high, and its columns were in alphabetical order. The run sends
  `metrics["cluster_curves"]`, the curves in its own order, and the caption and the columns read
  that; a result that does not carry it names no curve. **The order of a set of named things is
  never read off the keys of a JSON object** - `serde_json` sorts them. The curve itself was
  always right: on a 48-well run every complete row was labelled, none where an input was
  missing, and an independent k-means agreed (adjusted Rand index 0.98). Pinned from both sides by
  `a_cluster_table_names_the_curve_its_ids_are_numbered_by_and_lists_curves_in_the_runs_order`.
- **A classifier's target must hold two classes on the rows the run can use (2027-01-02).** With
  one class there is nothing to tell apart. Three estimators fitted it anyway, answered that class
  at every depth and scored 100 % on fitted, cross-validated and blind rows alike - a constant
  curve in 48 wells under a perfect score - and two failed inside scikit-learn under its own
  words. The run and the comparison now refuse it first, in one wording
  (`one_class_refusal`, in the text both runners share). **The usual cause is an input, not the
  target**, and the refusal says so: a row is used only where EVERY input has a value, so an input
  that is blank exactly where the other class lies removes that class from the table. It was
  found predicting a coal flag from a sonic and a density that had coal taken out of them.
  **A target that is not whole numbers is refused the same way** (`whole_number_refusal`): a
  classifier takes its target as class numbers, so run as a discrete log a density of 2.35 becomes
  class 2 and the whole log a two-class problem that fits, scores well and means nothing. It
  happens when Predicting is left on Discrete and the Target curve is changed to a continuous
  log, and the refusal names that control. Both are pinned from both sides by
  `a_classification_whose_target_holds_one_class_is_refused_by_name`.
  **A class curve's few values between two classes are left out, not refused and not cut down**
  (`drop_fractional_class_rows`). A flag that passed through a depth re-frame carries them at its
  edges: a coal flag read 0.3334 at 283 of 462,853 depths on a field study, and the first version
  of the refusal above refused that flag. Such a row is evidence of neither class, so it is left
  out of the fit and the run says how many; cut down, as it was before, it joined the lower class
  without a word. **The line between the two cases is "most"**: where more than half the rows
  are not whole numbers nothing is dropped and the runner refuses the target as a continuous log.
  Dropping them there would leave a density's few whole values to be fitted as classes. The
  roster of who trained the model is recounted after the drop. Asked in all three places a
  classification assembles its rows (the run, the run fitted in coverage segments, the
  comparison). Pinned from both sides by
  `a_class_targets_few_fractional_rows_are_left_out_and_a_continuous_log_is_left_whole`.
- **An ML run that returns a whole-run error leaves its job FAILED (2027-01-02).** An ML run
  reports a failure inside its result and not as an `Err`, so the job wrapper saw a worker that
  returned normally: a run refused before any well was touched read "completed, clean, 0 of 48"
  in the Processing panel while the pane said Failed. `ml::job_result` marks the job failed with
  the run's own words; the first terminal state of a job wins, so the wrapper's completion after
  it changes nothing. **A new command that runs an ML result through `jobs::run_job` passes it
  through `ml::job_result`.** Pinned from both sides by
  `an_ml_run_that_returns_an_error_leaves_its_job_failed_and_a_clean_one_does_not`.
- **A classifier's accuracy is stated beside the constant answer (2027-01-02).** On an uneven
  target accuracy cannot be read alone. Found on a field run: a coal flag at 1.6 % of the rows,
  five classifiers at 0.96 to 0.97 on blind wells under the sentence "the fit travels to wells it
  has not seen", every one of them BELOW answering "no coal" at every depth (0.9728) and finding
  between 2 % and 23 % of the coal. The runner now states, for the fitted rows and for the blind
  rows, the score of answering the commonest class of the fitted rows at every depth
  (`accuracy_trivial_train` / `_blind`, `commonest_class`) and how many depths of each class the
  model found (`found_train` / `_blind`, hit and total). The pane puts them in one sentence under
  the scores (`classifierReading`); **where the model is not above the constant answer it says the
  accuracy says nothing there, and the sentence about the fit travelling is left out**, and the
  comparison table marks that blind accuracy. The scores themselves did not change and nothing is
  refused: a classifier that finds a fifth of a rare class may still be what the user wants to
  look at. The no-write rule for a fit that gave up judges a blind accuracy against this number.
  Pinned from both sides by
  `a_classifiers_accuracy_is_stated_beside_the_constant_answer_and_what_each_class_found` (needs
  scikit-learn) and
  `a_classifiers_accuracy_is_read_against_the_constant_answer_and_says_when_it_is_not_above_it`.
- **The training inputs an ML curve cites are read once per run (2027-01-02).** Every curve an
  ML run writes records where each training well's inputs came from. That list is the same for
  every well of the run and was resolved again for each well written. With imported curves it
  did not show; with ONE computed curve among the inputs, on a project whose computed store
  holds a hundred million rows, a lookup takes about three seconds, and a 48-well run with 36
  training wells spent 105 s on every well it wrote (84 minutes for what had taken two). They
  are resolved before the loop now, one short lock per lookup, and each well resolves only its
  own inputs (`training_resolved`, `complete_curve_run_spec_resolved`). **The list a curve cites
  did not change**: a well's own inputs followed by the training inputs is, item for item, what
  the one-call form gave. The single lookup is still about three seconds for a computed curve;
  that is one per well written, and is not cured here. Pinned from both sides by
  `the_training_inputs_of_an_ml_run_are_read_once_and_each_well_cites_the_same_list`.
- **The ML pane offers a curve written after it opened (2027-01-02).** Its curve list was read
  once, when the pane was built, so a curve made for the purpose (a formation code to add as an
  input) was not offered until the pane was closed and reopened. It now listens for new data and
  ADDS the new names to every picker; nothing is rebuilt, so no choice already made is lost.
- **A saved model writes what its fit wrote (2027-01-02).** Checked on a field study: a Random
  Forest coal classifier, saved and applied to the 48 wells its own run wrote, gave the same class
  and the same probability at every one of 464,115 depths; so did a k-nearest and a capped
  Support Vector classifier on three wells. Three things the apply path did NOT do as the fit
  does, each now the fit's own code. **A model fitted on log10 of its target wrote the logarithm
  under the plain curve name**, where the fit writes the back-transform there and the logarithm
  under `_LOG10`: a density read 0.385 against 2.427, and a permeability would read 2 where the
  rock is 100 mD, in the wells with no core to check against. The transform is read from the
  MODEL (`model_target_transform`), as its feature order and input transforms are, and the fit
  and the saved model convert and name through the same two functions (`with_back_transform`,
  `out_name_for`); a transform this build cannot convert back is refused with nothing written.
  **The set the inputs were read from is the set the record names**: where the caller named none
  and the model remembered its own, the values came from the model's set and the record said
  "none" and resolved each input by the general rule. **The unit of each curve is declared**, as
  the fit declares it; an applied curve had none and no plot would read it. Pinned from both
  sides by
  `a_saved_model_fitted_on_a_transformed_target_writes_the_back_transform_under_the_plain_name`
  and, with the real runner,
  `a_saved_model_writes_in_an_unseen_well_what_its_fit_would_have_written` (needs scikit-learn).
- **A predicted class is declared a class, with no dimension (2027-01-02).** Counted on a field
  study: 576 classification runs and 96 clustering runs, and no `curve_class` row from any of
  them. So a re-frame averaged predicted class codes and a smoothing was not refused; and because
  a class run declared no unit either, the plot's read refused the predicted class and its
  probability ("no declared source unit"), so neither could be crossplotted. Every ML write now
  says what it wrote through ONE function, `ml::declare_written`: the class output is declared a
  class, the class and its score are declared `-` (the mark a module's class output carries; it
  says "no dimension by design", which a blank does not), and **an output that is a quantity
  loses a class declaration an earlier run left on its name** (`db::clear_class_curves`), or a
  porosity written under a name once used for a facies would be re-framed by its commonest value.
  **A new ML write path calls `declare_written`; the test counts three.** What it does not do:
  a curve written before this keeps its state until its run is made again, and a reduction's
  components still declare no unit. Pinned from both sides by
  `a_predicted_class_is_declared_a_class_with_no_dimension_and_a_quantity_under_its_name_is_not`.
- **A saved classifier's row reads its blind accuracy against the constant answer (2027-01-02).**
  The row a model is applied from showed a green "blind accuracy 0.97" for a classifier that
  scores below answering the commonest class at every depth (0.9706 against 0.9757) and found a
  fifth of the coal. The run's result already said so; the row did not. The tag now reads "not
  above the constant answer" and is graded weak (`blindTagReading`), and the blind record a model
  and each of its curves carry holds the constant answer's score (`constant_answer`). Pinned from
  both sides by `a_saved_classifiers_row_reads_its_blind_accuracy_against_the_constant_answer`
  and `a_classifiers_blind_record_carries_the_constant_answer_and_a_regression_carries_none`.

### `docs/record_parallel_lanes.md` — running a second agent beside Claude Code

Worktree lanes, proven 2026-08-08 on the seven remaining PRD v2 chapters (7,355 lines, one PR,
nothing touched outside the agreed list). Read it before pointing any second assistant at this repo.

- **A lane is a folder, a branch and ONE agent**, and the agent sees only that folder — a boundary
  the tool cannot cross beats one it is asked to respect. Never add the main tree as a second
  source folder, and never put two jobs on one branch.
- **Tracked files travel through git; untracked files must be copied per worktree.** The cross-tool
  corpus is the only exception and it is a `cp -r` into every DOCS lane. **A lane must never
  `git add` it** — committing is not cleanly reversible, and an agent seeing 36 uncommitted files
  will offer to tidy them.
- **Ownership is stated as two explicit PATH lists**, may-edit and may-not, plus *stay on this
  branch*: the folder boundary stops another directory, never another branch. `REVIEW.md` is the
  standing conflict magnet — while a lane is open, only that lane writes it.
- **A lane never edits the spine; it logs to `_SPINE_PENDING.md`** with the source's `file:line` and
  which direction was wrong. Across batch 2 the spine was stale 4 times and the chapter wrong 2 —
  and two agents amending one cross-cutting file merge cleanly into a contradiction.
- **A spine-touching lane does not push — that keystroke is Jauhar's.** Always
  `git push -u origin <branch>` in full: a worktree cut from `origin/master` tracks `origin/master`.
- **A lane implements a specification that already carries its citations; it never derives one.**
  Its correct output where it cannot source something is a NAMED GAP, and **every `CONTRACT.md`
  §2.2 C-1 (patent-claimed) call is a draft opinion** for the lawyer, never a basis for code.
- **One lane runs the app** (`strictPort` 1420), a docs lane costs nothing, a code lane costs its
  own `target/` — so prove `tools\check.ps1` passes in a fresh worktree (`SB-CORE-041`) before
  opening code lanes. **The real ceiling is the human**, not tokens: every lane returns a PR to read
  and a `REVIEW.md` entry to field-verify.

## A plot states its counts in a sample box (2027-01-01)

Jauhar, on an ML crossplot that said "1,500 of 86,625 blind samples drawn" in a sentence under
the plot: *"instead of sentence, use box style for samples showed in xplot or histogram"*,
pointing at the reference suite's plots; and *"put grid with different background color, also
adjustable scale"*. Its layout was read off that suite's own help, not remembered: two stacked
cells, rows shown over rows in all, with the rows past each axis limit written on the side they
fall off (four numbers round a crossplot's box, two beside a histogram's).

- **The box is `PlotCanvas.drawSampleBox`, and its numbers are `limitCounts`** (`plotCanvas.ts`).
  It is drawn in the TOP MARGIN above the right corner of the plot, never over the plot area, so
  it cannot cover a point; a plot that draws it takes `SAMPLE_BOX_TOP.xy` (two data axes) or
  `.x` (one) as its top margin. Crossplot, histogram, Pickett, the Buckles plot, the cutoff
  crossplot, SandiMin's reconstruction scatter, the two ML plots and the tool panes' plots of
  the next section draw it.
- **Three counting rules, and `shown + left + right + above + below = total` is what they keep.**
  A missing value is not a row: "not measured" is not "off the plot". A side is the side of the
  DRAWING: on a reversed axis a value above the upper limit falls off the left. A row past a
  corner is counted once, by its x - that one is a choice made here, not read off the reference.
- **In the three main plots the total is the analysis population**, the `n` of the summary line
  under the plot, so the two never disagree. That line stays: it also states the rows left out
  as non-finite, outside a decade axis or outside a validity range, which the box does not.
- **A plot that draws a sample of its rows says so in the box, not in a sentence.** The ML
  crossplot's upper cell is the drawn rows inside the limits and its lower cell every row, so
  there the sides do not add up to the total; the hover over the box says it in words.
- **The ML plots are the application's own plot canvas** (`mlPlots.ts`: `buildXyPlot`,
  `buildErrorHistPlot`), not drawings of their own, so they have what every plot has: Ctrl+wheel
  to zoom, drag to pan, double-click for the automatic scale, and typed limits over the same
  viewport. `.ml-plot` sets `--plot-bg` and `--plot-grid` for its canvas, because the card round
  an ML chart is already the plot ground and a plot area in the same colour has no edge.
  **The error histogram's window never leaves the binned range**: rows past it are counted, not
  binned, and an axis pulled further out would show empty room where there are rows.
- **A plot built here listens on the window** (a pan ends wherever the mouse is let go), so a
  host holding one is cleared through `disposeMlPlots`, never by emptying it alone.

Pinned from both sides by
`a_plots_sample_box_counts_each_row_once_inside_the_limits_or_past_the_side_it_falls_off`.

## The tool panes' plots are the shared plot canvas (2027-01-01)

The calibration scatter (`fitScatter.ts`: Plug QC, the RtC fit, the S-factor fit), the flow-unit
pane's two plots, the saturation-height pane's three and the capillary-pressure pane's two each
drew on a context of their own, with their own axis and pixel arithmetic: no tick numbers, no
sample box, no zoom, and the whole canvas painted in the plot ground. They are now drawn by
`PlotCanvas`, so each has the gridded plot area, the sample box and an adjustable scale.

- **One call wires a plot: `attachPlot(canvas, draw, opts)`** (`plotCanvas.ts`). `draw` is given
  the zoomed window (null = the plot's own opening window) and returns the `PlotCanvas` it drew,
  or null where there is nothing to draw. The helper holds the window, Ctrl+wheel, the drag, the
  double-click and the redraw on a size change, and makes the first draw at once. A new plot in
  a tool pane is a draw function and this call, never a context of its own; `openingLimits` and
  `plotAxis` state the opening window.
- **Where a drag already means something, the plot does not pan** (`pan: false`): on the two
  saturation-height plots a drag nudges the free-water level, and on the scan a click picks a
  level. The wheel and the double-click stay. The shared pan gives the cursor back only after a
  pan, because it hears every mouse-up in the window and a pane may have set a cursor of its own.
- **A click or a hover is placed by the plot's own mapping** (`plot.toData`, `plot.toPx`), never
  by restating its margins: the scan's click used to repeat the drawing's left margin as a
  number, and would have picked the wrong level under any zoom.
- **A sample past an axis limit is counted, never moved to the edge.** The saturation-height
  plot pinned a saturation above one to its top edge; it now opens on 0 to 1 and the box says
  how many samples are above. A sample with no place on a decade axis (no height, no porosity)
  is counted off the low end, so a box's total is every sample the fit was given.
- **A decade axis showing less than two decades marks the 2 and the 5 of each decade too**
  (`PlotCanvas.ticks`). One number on an axis cannot be read; the calibration scatter had this
  rule of its own and the shared canvas, the main crossplot and Pickett included, now has it.
- **A window with no room round the data has the data's own smallest and largest value as its
  limits** (`openingLimits` with no padding), never a value worked back from a logarithm. On
  real core plugs the flow-unit histogram read 322 of 323 with 1 past the left end, while that
  plug was drawn in the first bar: 0.069 had come back as 0.06900000000000002.
- **A curve is not a set of samples and carries no box**: the scan of free-water levels, the
  Lorenz curve, the depth-registration overlay and correlogram, the saturation envelope, the
  Monte Carlo tornado. They are left as they were, except the scan, which sits under a
  converted plot and was moved with it.
- **Monte Carlo's histogram keeps its own drawing and settings and states its count in the
  same box**: realizations in the bars over realizations that gave a value. The bars span every
  value, so nothing is past either end.
- **The canvas classes say what a plot needs**: `.mc-xy` for a crossplot with its box (340 px),
  `.mc-strip` for a histogram strip with its box (240 px); `.mc-hist` alone is the old 200 px.

Checked with made-up numbers in the preview (every converted plot, a zoomed one included: the
box's five numbers add up to its total) and pinned by
`a_plots_sample_box_counts_each_row_once_inside_the_limits_or_past_the_side_it_falls_off`.

## A SandiMin run records the unit of each curve it writes (2027-01-01)

Until it did, no plot could read a SandiMin result: the plot's read refuses a computed curve
with no unit as a quantity it cannot name, a module run declares its outputs' units from its
manifest, and SandiMin is not a module run. Measured on a field study: 0 of the 43 SandiMin
curves of one well could be crossplotted, and the pane's own reconstruction scatter dropped
every tool without a word.

- **The rule is one function, `sandimin::output_units`, and it reads the run's own record**:
  which log each tool read, which curves were written. A run declares its units after its
  write; a failed declaration costs the labels, never the run.
- **A run states units for the curves it PRODUCED, and for no other.** A zone run whose model
  does not read a tool rewrites that tool's rebuilt log and residual to clear them inside the
  zone, so they are held under its name and listed in its record; the rule says nothing about
  them, and they keep the unit the run that produced them stated. The grain density likewise,
  where the run writes none. A name is read as the run's own output family before it is read
  as a volume (a prefix of `VOL` is not all fractions), and an unclipped saturation twin is
  matched by its whole name.
- **The last run to write a curve states its unit.** Zone runs that read one tool from logs in
  different units build a curve of mixed units, and no label can be right for it; the label is
  the last run's. Known, and not cured here.
- **A volume, a share of the solids, a porosity, a saturation, the clay volume and the moved
  hydrocarbon are `v/v`. The misfit, the quality, a tool's residual and the saturation-method
  code have no dimension (`-`).**
- **A rebuilt log is in the unit of the log the run READ for that tool**, and the grain density
  in the density log's unit: the run's own premise is that the endpoints are in those units.
  Never a constant - on a well whose density is in kg/m3 both say kg/m3. Where that log states
  no unit, none is recorded: not known is not guessed, and a plot still refuses that one curve.
- **An older project gets the same units once, when it is opened**
  (`sandimin::backfill_output_units`, marked in `project_meta`). Each curve takes its unit from
  the record of the run that holds its rows NOW; where that run only cleared the curve, from
  the newest earlier SandiMin run of the well that produced it. A restored SandiMin version
  counts (a restore carries the restored run's record; it is told from a restore of anything
  else by the module that record names). A curve that already has a unit row is left alone,
  and a curve no SandiMin run holds is never labelled, whatever its name looks like. It adds
  rows and rewrites nothing, so it takes no backup, and a failure is a note, not a failed
  open. **One transaction, every unit and the mark or nothing**, and an imported log's unit is
  looked up once, not once for every run that read it. Measured on a field study of 116
  million computed rows (2,251 SandiMin runs; 2,044 curves on 49 wells given a unit): 32.5 s
  with a commit for each row and a lookup for each tool of each run, 17 s after, in a debug
  build, once. What is left is the one read of the current store, which has no index.
- **What it does not cure: a rebuilt log whose input's unit token the unit registry does not
  know.** The token is copied as the log states it, and the plot's read types a computed curve
  by its unit alone, where it types the imported log by its family. `OHMM`, `OHM-M` and `US/F`
  have been registry spellings since DEC-100 (the next section), so a rebuilt resistivity or
  sonic log is plotted. A rebuilt U log (`B/C3`) and a rebuilt gamma ray whose log says `API`
  are still refused by the general plots, by name. Do not record a family's unit in place of
  the token to get round it - the import does not convert a token it does not know, so that
  would state a unit nobody checked.
- **The pane's reconstruction scatter does not go through the plot's typed read.** Its axes are
  each tool's own range and carry no unit. It reads the rebuilt log and the log the run read
  (from the run's input set where that is a delivered set) whole, on their own depths, and
  pairs them BY DEPTH (`pairByDepth`), never by position; a tool it cannot draw is named under
  the plot, not dropped.

Pinned from both sides by
`a_sandimin_run_records_the_unit_of_each_curve_it_writes_and_a_rebuilt_log_takes_the_unit_of_the_log_it_read`
(a constant unit fails it on the kg/m3 well; no declaration fails it on the first curve).

## A unit spelling joins the registry only where it names one quantity (2027-01-01)

`registry/unit-registry.json` reads `OHMM` and `OHM-M` as ohm.m and `US/F` as us/ft (DEC-100).
Every reader of the registry was mapped before the three were added; these are the rules the
map left.

- **The token table gives one quantity per spelling, whatever curve carries it.** So a spelling
  is admitted only where it can mean one thing. **`API` is not a spelling of gAPI**: it labels
  gamma-ray tools and old neutron tools alike, `NEUT` and `SNP` are in the neutron family, and
  SB-DIO-027 rejects an alias that maps two quantities to one symbol. It waits for a ruling.
  Matching is exact, as it is for `mv`: `ohmm` in lower case is still unknown.
- **A new spelling of a canonical unit scales nothing only while no conversion rule STARTS
  from that unit.** None starts from gAPI, ohm.m or us/ft. A rule added later that starts from
  one of them would convert every spelling of it at import: check the spellings in the change
  that adds the rule.
- **What a recognised spelling changes.** The plot read asks the unit before the family, so a
  computed curve in that unit is typed and drawn. The import stops reporting the unit as
  unconverted where it is the family's own (RT in OHMM, DT in US/F) and still reports it on a
  family of another quantity. A curve of a family with an audited default axis takes it.
- **What it does not change.** No stored sample, and not the stored unit text, which stays as
  the file wrote it. No module result: `workflow::resolved_module_input_unit` returns the stored
  text and never asks the registry, and the one module that reads an input's unit is `badhole`,
  for DRHO.
- **`B/C3` needs a quantity kind, and that is a change of its own.** A kind adds a variant to
  the generated enum: `plotting.rs` `quantity_name` will not compile without an arm for it, and
  the union in `src/ipc.ts` will say nothing. `lithology.rs` declares U and UMAA in `b/cm3`,
  and the chart overlay types UMAA by a quantity of its own; decide the three together.
- **The chart overlays do not read the registry.** `crossplotPanel.ts` `overlayUnitTransform`
  compares unit text by its own rule, so a sonic overlay on a DT in US/F is still not drawn.
- **The version string stays `curve-units-v2`.** The tool requires no bump and the three edits
  before this one made none; the source SHA-256 is what moves. The string is part of the
  conversion names a parameter's record carries.

Pinned from both sides by
`ohmm_ohm_m_and_us_f_are_typed_as_the_unit_they_spell_and_no_sample_is_scaled`: with a spelling
left out the curve stays refused, and mapped to any other unit a sample would be scaled.

## A pane keeps its notes off its face; its Help lists them (2027-01-01)

Jauhar, with three screenshots (a crossplot under a range line, a paragraph of instructions
and two statistics records; a Pickett pane the same; a paragraph under Flow Units): *"lot of
narration we dont need in the main ui, delete em or if that very2 important keep straight
forward or move it to help guide"*. It is the 2026-12-31 ruling below carried from the module
panes to every pane, and it is done the same way: nothing is deleted from the code, one
stylesheet rule keeps it off the face.

- **A note is `.pane-note`, and the stylesheet never shows one on a pane.** What explains a
  control or a plot is built where that thing is built, as before, and given the class (or
  made with `paneNote(text)`, `modal.ts`). **The pane's Help lists every note the pane holds**
  (`workspace.ts` `paneNotes`, read by Project ▸ Help and by "Help for this panel…"), after the
  pane's own help text, each once, in the pane's order. So a new explanation in a pane is a
  note, never a visible paragraph; and an explanation cut from a caption is kept as a note
  beside it, not dropped. The ML pane's "why" lines are notes by their class (`.ml-norm-why`).
- **The pane's Help links to its chapter of the guidebook** (`PANEL_GUIDE` in `workspace.ts`,
  41 pane kinds). The tool chapters had been written and bundled, and no pane could open one:
  only a module's Help card had the link. A pane kind added later gets an entry there when
  its chapter is written; the test fails on a link to a chapter that does not exist. "Coming
  soon" is said only where a pane has no help text, no note and no chapter.
- **A record line follows the Sources switch.** The statistics record under a plot
  (`.plot-record`), the axis-range note above it and the line of counts under it say what was
  plotted; a plot is not read by them. They are built exactly as before - four signed
  requirements are pinned on them - and shown only where Sources is on
  (`recordsShown()`, `plotCanvas.ts`; a plot is drawn again when the switch is flipped). The
  sample box is not a record line and is always drawn.
- **What stays on a pane's face:** its controls, its results, a refusal, a warning about the
  state it is in, an empty-state line, and ONE short plain line where a field is required or a
  value would otherwise be misread. A plot's caption is a title of a few words: what is
  plotted against what. How to use the plot (drag, click, wheel) is a note.
- **A module pane's face, measured, not read from the code** (2027-01-01, all 52 panes opened
  one by one in the running application with Sources off, every visible text listed): no
  source note and no condition card on any pane. What was still wordy was shortened. **An
  output's label in the Output curves box is a few words** (`shortOutputLabel`): 129 labels ran
  to a sentence and some ended in a role tag ("POR unlimited effective"); the description, the
  unit, the kind of flag and the role are the label's tooltip. **The sentence under RUN ON is
  shown only where no well is in scope**, where it says what to do; otherwise it is the
  tooltip of the scope button. **The precondition flag's row is shown only where a run writes
  that flag**: a `display` rule had overridden its `hidden` attribute, so every pane showed an
  empty read-only field. The sweep is `g2_sweep` / `g4_tools` in spirit: build each pane, walk
  its visible text nodes, list what is not a label, a value or a button. A keyword search
  finds the notes one already knows about; listing everything visible finds the rest.
- **A dialog has no Help of its own, so its description is one plain line**: what pressing OK
  does, or the one thing that prevents a mistake (a name is suffixed and nothing overwritten;
  a blank cell is not a zero; one import is one lab fluid system). A value stays where it is
  needed to fill a field.
- **Not swept here:** the Layout properties dialog's notes, the core-imaging and petrography
  panes' state lines that mix advice with a result, and the start sheet's tip. The inventory
  that found the rest is by class (`eq-note`, `modal-hint`, `mc-chain-note`, `sm-hint`,
  `form-hint`, `modal-doc`) plus every text over 110 characters set on an element; run it
  again before saying a pane is clean.

Pinned from both sides by
`a_pane_keeps_its_notes_and_record_lines_off_its_face_and_its_help_lists_the_notes`: the notes
and the records are still built, the Help reads them, and the sample box is not behind the
switch.

## The guidebook's text follows the application; its pictures are from August (2027-01-01)

Jauhar: *"update all help guide based on today basis sandibumi"*. The 98 hand-written chapters
(`docs/guide/chapters/`) were last written in late August 2026. Their TEXT was checked against
the source on 2027-01-01 and 68 were corrected; the generated facts of each chapter come from
the module manifests and were never stale.

- **What was corrected is interface statements only**: where a thing is opened, what a pane,
  a button or a field is called, what a pane shows on its face, how a thing is done. The
  common ones: a query is run in the SQL Query pane, not the Database Inspector; a tool is a
  pane, not a dialog; a source note shows with Sources on; an explanation is in the pane's
  Help; a plot carries the sample box and shows its record lines with Sources on; a run button
  reads `Run <the title up to its dash>`.
- **No number, equation, reference or picture was changed by that pass.** A chapter's result
  lines ("3 clean", "612 of 1185 samples") were captured live in August and were NOT run again.
  Three chapters quote a refusal the pane now words differently because it stops a blank
  required field first (`perm_transform`, `perm_wyllie_rose`, `thin_bed_ts`; `perm_coates`
  was brought up to date with its retaken picture),
  and `tool_pickett` quotes counts its picture does not show. They are known and open.
- **114 of the 174 pictures (`docs/guide/img/`) are on today's interface; the other 60 still
  show August's.** (The 174th is the Formation Code chapter's, new with the module on
  2027-01-02.) Retaken: the pane and result pictures of 44 module chapters (Prep,
  Condition, VSH, porosity, the three saturation equations, permeability, rock typing, facies,
  TOC, kerogen and brittleness), five refused-run pictures, the first-hour chapter's ten, and
  ten pictures of eight tool chapters (histogram, crossplot, Vega chart, field map, log view,
  composite, flow units, equation editor). Not yet: Thin Beds, gas-in-place, the calibration
  chapters, the two module crossplot pictures, and the other 37 tool chapters, seven of which
  need plate or core photographs that are not in the example folder. An old picture shows source notes and paragraphs on the panes, record lines under
  the plots and no sample box; its chapter's text is right.
- **A picture is retaken through the pane, by `tools/guide-capture`, and is kept only where the
  run gives its chapter's own outcome line and quoted numbers.** The README there holds the
  recipes and the rules. A picture drawn from a run that disagrees with its chapter is not an
  update, it is a second statement.
- **The chapters were not measured on one project state, and a chapter's numbers come back
  exactly only on its own.** Four were found so far, each by setting it up and getting the
  chapter's figures to the last digit: the gamma-ray VSH reads the hole-corrected gamma ray;
  the four porosity chapters quote a run with no exclusion flags (1185 samples, three wells
  degraded), while Fill Gaps quotes porosity with them (573); permeability, rock typing and
  facies were measured with the density-neutron VSH standing; Archie, Indonesia and Simandoux
  were measured on SONIC porosity as the standing PHIE and PHIT, computed with its exclusion
  flags while the density-neutron VSH stood, with the gamma-ray VSH restored for the runs
  themselves. So a retake sets each state up in order, and a number that does not come back
  is a state not yet found, before it is a number to change. **Try a candidate state in SQL
  before running it**: Archie with a = 1 and m = n = 2 is one line, and computing it against
  every stored porosity curve at once found the state that three-minute runs had not. **One
  matching number does not settle a state**: the first sonic candidate gave the chapter's
  wet-sand median exactly and still had the wrong effective porosity. **An outcome line that
  matches is the weakest check**: the Porosity Ceiling run ends "3 clean" on density porosity
  and caps no sample, and on the sonic porosity its chapter was measured on it caps the 12 the
  chapter quotes; it was first retaken on the wrong one and passed on its outcome line. A
  picture is accepted on the chapter's own count or median, run through the chapter's own
  query where it gives one. The state of Thin Beds and gas-in-place is still not found, and
  they are not retaken.
- **Where a chapter's text and its old picture disagreed, the text is what the reader is told
  to do and the new picture follows it** (Pre-Calculation in degC, the synthetic log with its
  mask, the splice onto the hole-corrected curve, Fill Gaps on PHIE, SSPW on the converted
  neutron). One is not settled that way: the MID plot chapter says dolomite 2.85 and its
  picture 2.87, which is a parameter, so that chapter keeps its old pictures until it is
  decided.
- **The first-hour chapter is pictured on a project of its own, built by its own steps**: a
  new project, the three example LAS files, the tops file, one run of VSH from Gamma Ray
  (`tools/guide-capture/first_hour/`). A reader of that chapter has only the shipped files,
  so its tops are the example file's (TOP_SAND_A, TOP_SAND_B, TOP_SHALE_2) and its numbers
  were read back from that project. Two had come from a later state and were corrected: the
  run clamps 46, 44 and 39 samples on a fresh project, where the text said 83 (the count on
  the hole-corrected gamma ray, which a fresh project does not have); and the import leaves
  one unit unconverted (SP in MV), where the text named three, since OHMM and US/F became
  recognised spellings. The LAS export report in the text was right to the digit. **The job
  list belongs to the running application, not to the project**: a picture that should show
  an empty Processing panel is taken after a restart. **The window writes its workspace back
  as it unloads**, so a first-launch workspace needs writing switched off before the
  remembered entries are removed (`first_hour/0_fresh.js`).
- **The example project's tops are MENTARI, LESTARI and PURNAMA**, at the depths the tops
  chapter quotes, and no file in the repository holds them (`tops_multiwell.csv` carries other
  names). `tools/guide-capture/project.mjs` sets them, with the core deliveries and the neutron
  log's declared matrix basis.
- **A guide picture must not show a path of the machine it was taken on.** Two pictures
  (`guide-equation.png`, `guide-workspace.png`) showed the Windows account name inside the
  Python interpreter's path, in a note the Equation Editor no longer has. The line is painted
  over in both. Every picture was then searched for the same drawn text at the same size and
  none other holds it; a path drawn at another size, or another kind of machine detail, was
  not searched for. The earlier pictures remain in the repository's history. Look at a new
  capture for a path, an account name or a project location before it is committed.
- **The book has one name for a thing the pane does not print**: "the custody line" is the
  pane's Run source / reference field (with Actor kind and Session operator beside it). It is
  left as the book's word; change it everywhere or nowhere.

## The guidebook's examples are moving to field wells A to D (2027-01-02)

Jauhar, asked whether the book may show the wells of a field study: *"its ok, duplicate exactly
but rename well as A B C and so on"*, and of the runs, *"Name output set for this process as
GUIDE"*. It lifts the no-client-data rule for the book's pictures and numbers only, and only
under these rules.

- **The example is four wells of one field, named A to D, in a project of their own.** It is cut
  out of the field study's project outside the repository: the four wells' imported logs, tops,
  zones, zone parameters, core and point data, surveys, saved SandiMin sets and plans. Nothing
  in the repository can rebuild it, and no file of it is in the repository. Its imported logs
  are in the log set LQC; every run a chapter makes writes to the log set GUIDE.
- **What is made neutral:** the well names, the field name (SANDI for all four), the well
  positions (moved by one constant, so distances are kept), every stored file path, the page
  header's project line and logos. **What is kept:** depths, every sample, every parameter, and
  the formation names (Jauhar, 2027-01-02: *"keep formation names"*).
- **The cut is checked, not assumed.** Every imported curve and every hard-data table of the
  four wells hashes the same in the cut project as in its source, and rerunning the study's
  SandiMin plans and its 26-step workflow there gave every curve that holds a value back to the
  last bit. Every text column of the cut project is searched for the study's well, field and
  operator names before a picture is taken from it. A chapter is retaken only on a project that
  passes both.
- **A chapter on these wells is run through the pane, as every guide picture is**, and shows
  the practice of a real study: the gamma ray read is the normalized one, the input log set is
  named, and a formation's parameters are its own (Zones pane), with the pane's values as the
  whole-well fallback. Where the study's own pick looks doubtful against the data, the chapter
  says what to check; it does not change the pick.
- **A chapter's numbers are read back from that project by the query the chapter itself
  gives**, and its recipe (`tools/guide-capture/recipes/field/`) states them beside the outcome
  line. The chapters still on the three example wells are unchanged until each is redone; the
  book is mixed while that lasts, and a chapter says which wells it is on.
- **The first-hour chapter stays on the shipped example files.** A reader has to be able to
  follow it with what ships, and the field wells' data does not ship.

- **A field the pane ships blank takes a fallback with a stated source, never a book value
  typed from memory.** Two sources have been used: the value every formation of the field
  holds (the matrix points), and a statistic of the four wells stated with its rule (the median
  of the samples where VSH is 0.95 or more, a percentile of the whole log). **After the run
  the chapter's outputs are compared by hash with the study's own curves**: the same hash says
  the formations' values decided every result and the fallback reached none, and the chapter
  may say so.
- **A sensitivity is measured, not rerun with another value.** A value typed in the pane
  changes nothing where a formation has its own, so the example wells' "move the parameter and
  read the median again" is replaced by what the field wells can measure: core plugs, the
  study's other forms of the same step (the gas combination, the compaction correction, the
  other sonic transform), a flag counted by formation. A general statement of the equation's
  arithmetic may stay; a number that was measured on the example wells may not.
- **A field picture starts at a named top** (`goto_top` in the recipe): choosing the top in the
  Tops pane scrolls the log there. A wheel scroll did not land on the same depth twice.

- **No computed curve of the field project is called PHIE, PHIT, SWE or SWT, and no recipe
  reads an input by one of those names.** Well A's delivered log set holds curves under all
  four, from an earlier interpretation, over its top 2104 samples. A run that names that log
  set as its input reads the delivery's curve wherever the delivery holds the name. The first
  saturation runs did exactly that: they read the old PHIE, wrote 2104 samples, and ended
  "degraded", not failed. So every chapter names its limited outputs after its method
  (`PHIE_DEN_LIM`, `SWE_INDO_LIM`) and reads its inputs by those names, and the Archie chapter
  tells the reader why. **Before a recipe takes an input by a name, list the names the
  delivered sets hold.** It was caught only because every output is compared by hash with the
  study's curve of the same step; a run's outcome line would never have shown it.
- **A spoiled project is cut again, not repaired.** Computed history is append-only: a wrong
  run or a probe run cannot be taken out of a project. The cut and the study's reruns are
  repeated, and a copy of the project file is kept after the rebuild and before each batch.
- **Every picture's log view is looked at, not a sample of them.** One strip holding the top
  of the log view of every picture of a batch is made and read. Two pictures merged with the
  porosity batch showed an empty log view: a top that is already chosen is un-chosen by a
  click, so every second chapter of a run list stayed at the top of the log, and only two of
  the ten pictures had been opened. The driver now releases a chosen top before choosing it.
- **A saturation is graded on tests.** The point data set DST holds each tested interval and
  what it produced; the chapters give the saturation over each interval, weighted by effective
  porosity, for every method side by side. A test in a masked formation has no result and the
  chapter says so. No cutoff is stated: the reader sees the numbers against the test.

- **A porosity-permeability line is fitted on the LOG porosity at the plug depths, on the
  plugs of the rock it is run on.** The four wells hold 299 plugs of two rocks. The line
  through all of them on plug porosity (R2 0.83) reads 8.6 and 27 times high and at 0.16 of the
  core when run on the log porosity; the line through the 95 sandstone plugs on the log
  porosity (R2 0.82) reads 0.86 to 1.42. In the weathered basement core permeability does not
  follow the log porosity at all (R2 0.01 on 170 plugs), so no line is fitted there and the
  chapter says so. Do not fit one to have a number.
- **A class census is read with the porosity-floor samples counted.** 7959 of the 8475 samples
  in the best flow-unit class are shale at the porosity floor; the chapter shows it and does
  not hide it behind a mask the study did not use.
- **A variant the chapter quotes is run first and the chapter's own run last**, under the same
  output names, so the run that stands in the project is the one the pictures show. Nothing
  here has the study's parameters, so a typed value does decide these results and a variant
  can be run.
- **The irreducible saturation of the permeability shelf is measured**: the median of the 19
  capillary-pressure plugs at their last pressure step.
- **Not redone, and why:** `rt_cutoff` needs a cutoff ladder and a definition of the sand
  population, which are Jauhar's to state (the delivered sets hold no sand flag). The
  crossplot picture of `perm_transform` is not retaken and the chapter no longer shows it.

- **A thickness typed in a field well's pane is in feet.** The example wells' 1 m window is
  3 ft here, its 1.5 m gap 5 ft, its 2 m interval 6 ft: demonstration sizes of a signal
  operation, restated in the wells' unit, not parameters of the rock.
- **The Condition modules share one output name** (`GR_C`), so a chapter's numbers are read
  straight after its own run, before the next chapter replaces the curve.
- **Not redone yet:** the crossplot pictures of `electrofacies` and `perm_transform`; those
  chapters do not show them.

- **A tool chapter's picture is taken on the well that holds what the picture shows.** Well A
  has no neutron log under the standard name below 4261 ft, so its cored sand shows no
  crossover; the log view, the histogram, the crossplot and the Vega chart are on well D, which
  holds neutron, density and core together. The Pickett plot is on well A's Lower TAF, the one
  zone with tested water (two tests) and tested gas (three) side by side, on the mineral
  solver's porosity; the formation is masked for the deterministic porosity, so no other
  porosity exists there. **A chapter says which well and why**, and a picture is never taken
  on a well only because the chapter before it used that well.
- **A line typed on a field plot is stated with its arithmetic, and no Set button is pressed.**
  The Pickett chapter types the formation's own exponent (from its saved parameter set) and
  the product that puts a line of that slope through one tested water sand. It says what the
  other water test gives and what the saved model's own water resistivity is, and that the
  three are not one quantity. A chapter must not leave a parameter in the project that the
  study did not put there.
- **A tool script may scroll a log view to a measured depth** (`MD` in `logview.js`): it
  sets the selected interval for a moment, as choosing a top does, and chooses none. It is for
  a picture whose subject lies between two tops.
- **The correlation picture is of a pane that was set, closed and opened again.** Typing its
  scale one field at a time leaves "state not saved" in the status line, although the state
  is saved by the time both fields hold a value; the reopened pane comes back with the curve,
  the scale and the datum and a clean status line. The fault is the application's and is
  reported, not hidden: do not write the status line from a script.
- **Not redone yet, tool chapters:** `tool_field_map` (wells A and B hold no position in the
  project, so the map shows three wells of five), `tool_reframe` (on the field project its
  sampling check fails for every well of a delivered set and finds no curve in a computed
  set; reported, and the chapter waits for the fix) and the other 16 tool chapters.
- **The ML chapter shows a model that does not travel, and that is its example.** Sonic
  from gamma ray, neutron and density out of the delivered set, Random Forest, whole wells
  held blind: R2 0.98 on the four fitted wells, 0.38 in cross-validation, -0.75 on the blind
  well E (11.9 us/ft too slow). The chapter reads the pane's own verdict and its table of the
  two sides; it does not go on adding inputs until the score is good, because which input
  carries the difference is the interpreter's question. A statement about a predicted
  curve's smoothness is measured on the stored curves (the sample-to-sample variation of
  prediction against log, per well), never repeated from the earlier text: on well E the
  prediction is 4.8 times ROUGHER than the log.
- **`tool_intake` stays on the shipped example files until Jauhar says otherwise**, for the
  reason the first-hour chapter does: it teaches importing a file, and a reader can only
  follow it with a file that ships. Asked 2027-01-03.
- **What is left after 69 chapters, and why each waits** (2027-01-03): his picks (`ssc`,
  `sw_rtc`, `sw_imts`, `midplot`, `sw_height`, `thin_bed_ts`, `toc_passey`, `kerogen`, `gip`,
  `rt_cutoff`, `tool_fluid_contacts`, `tool_shf_fit`); his net cutoffs (`tool_pay_summary`,
  `tool_field_dashboard`, `tool_cutoff_sensitivity`, `tool_results_qc`, `tool_report`,
  `tool_monte_carlo`); positions for wells A and B (`tool_field_map`); a fix
  (`tool_reframe`); plate and core-photograph deliveries the field project does not hold
  (seven picture chapters); and two that stay on the shipped files (`first_hour`,
  `tool_intake`).
- **The chain of the Workflow Builder chapter is three module chapters of this book, and that
  is what grades it.** Same values, mask, input set and output names as `vsh_gr`, `phi_den`
  and `sw_indo`; the eight curves those chapters left in each of wells A to D were
  fingerprinted (`bit_xor(hash(depth, value))` and the row count) before the chain and after,
  and all 32 are unchanged. A chain chapter that writes new names has nothing to be compared
  with. **It runs on four wells**: well E holds no `RHOB_ED`, and a chain that reads a curve
  one well lacks is refused whole, before any step (0 of 15, nothing written). The chapter
  shows that refusal as its first pitfall.
- **A result that disagrees is the chapter.** On the field wells the GMM facies and the
  rock-type classes agree on 43.0 % of samples and the facies explain 15.0 % of the core
  permeability spread. The chapter says so and says what the facies are then good for; it
  was not rerun with other curves until a better number came out.
- **Monte Carlo waits with the pay-summary group.** It needs the net cutoffs, and a spread
  typed on a chain parameter moves nothing in a formation that holds its own value.
- **Register Core Depth and the Tops Editor are done on a COPY of the project**, because
  their chapters apply a shift or move a top and every later chapter reads the zones and the
  core depths. A proposal changes nothing and is made on the project itself; anything that is
  APPLIED is applied on a copy (`guide_copy_*.duckdb` beside the project), and the chapter
  says so. Against the density porosity the core of well A registers at -0.10 ft (r 0.92; 61
  core porosities, 27 paired), well C at -0.50 ft (r 0.81) and well E at -0.35 ft (r 0.67);
  well D has 13 plugs and a weak match. The staged error is +3.00 ft on well A, proposed back
  as -3.10. **The pane does not follow the selected well** (reported): close it and open it
  again on each well.
- **Well B pairs no plug, and the reason is the pane's, not the data's.** This file said for
  one batch that well B "has no log over its core". That was an inference and it was wrong:
  the density porosity has 201 values over the cored interval. Register Core Depth reads the
  log through `fetch_curve_frame`, the well's STANDARD frame, which stops at 4661 ft in well
  B; the core lies at 4672.6 to 4795 ft. A reason for an empty result is read from the code
  or from a query before it is written down, never from the result being empty.
- **The autocorrelation of tops is graded against the study's own picks, and the chapter
  prints the whole table.** Three of well A's tops carried to the other four wells: seven of
  eleven proposals within 10 ft of the study's pick, three wrong by 51 to 293 ft at r 0.87
  to 0.92. Two facts the chapter had to state to be honest: the search starts from the pick a
  well already holds (`tops.rs`, the initial guess), so a run on wells that hold tops REFINES
  them; and a top is matched by name, so well E's Upper Talang Akar is not well A's Upper TAF
  and that one row was searched unaided (228 ft off at r 0.96). The two hand-editing
  sentences of that chapter (a drag, a tops file) still quote the shipped example wells and
  say so.
- **The equation example names its input set, as a module chapter does.** Left at the
  current values it is written on the standard frame (55,866 rows on the five wells); with
  LQC named it reads that set's gamma ray and writes on that set's depths (68,035 rows). The
  chapter quotes the second, and its pitfall is measured: a minimum-to-maximum index puts the
  median of every well between 0.07 and 0.15, because one high interval sets the top.
- **A flagged Thomeer entry pressure is the floor of the search, not the first lab step.**
  The chapter said it "sits at the first measured pressure point". It sits at three tenths
  of that step (`thomeer.rs`, the lower search bound), converted to mercury-air: 1.53 psi for
  air-brine, 2.65 for oil-brine. Read the flag's meaning from the code before describing it.
- **The Diagnostics chapter says what the report does not mask.** A well name of one or two
  characters is deliberately left alone, so the wells A to E are not masked; the chapter
  says so, and says how large the per-curve part is on a well with a long history (49.4
  million characters for well A). The picture is the report built without that part.
- **A fifth well, E, joined the project on 2027-01-03** (Jauhar, relayed: it was "not yet
  included for guidebook"). It holds what the first four lack in one well: a tested gas sand
  with core, capillary-pressure points, six saved SandiMin parameter sets of its own, and a
  full deterministic run. Five rules. **It was added to the project, never cut again**: the
  chapters already redone keep their numbers, and computed history cannot be taken out of a
  project to make room for a recut. **The addition is checked as the cut was**: 278 imported
  curves (5,179,972 samples) hash the same as the source and the hard-data tables hold the
  same rows, checked before anything was renamed; after its steps were rerun, 152 of 152
  computed curves hash the same. **Its steps are rerun in the order its own history holds**:
  the gamma-ray alias and the temperature equation, SandiMin with the reconstruction curves,
  then the two mask equations (they read SandiMin's outputs, so run before it they are a
  different mask), then the deterministic chain with the input names its own run record holds.
  The saved workflow document names edited curves this well does not carry; a chain started
  from the document is refused by name. **Its SandiMin model is a worked proposal, not the
  study's final picks**: the well had no delivered parameter set, and four questions about it
  are open with Jauhar. A chapter that shows it says so, and shows the measured effect of a
  choice where the proposal measured one. **A picture taken before it joined shows four wells
  in the Wells pane and is not retaken for that.** Its formation names are spelled out (Upper
  Talang Akar where the other wells say Upper TAF); a chapter that compares formations across
  wells says which name it means.
- **A tool chapter keeps a finding its plot makes, and never picks an interval that hides
  it.** The Lorenz plot of well D's Upper TAF gives a 2.5 ft bed 28.5 % of the flow; the bed
  is coal by the study's own flag. The chapter shows that plot, says what the bed is, and
  gives the numbers again from below it. A cleaner interval would have been a worse chapter.
- **A picture of the Processing History starts below any line that names a well by its
  internal id.** Two SandiMin lines do (an application fault, reported); `history.js` scrolls
  the record to a named entry.
- **A Prep chapter is graded against the curve the study delivered for the same step.** The
  delivered set holds a temperature, a pressure, a conductivity, a corrected gamma ray, a
  corrected neutron and bad-hole, coal, crossover and tight flags. Each chapter states what
  its run gives beside that curve: equal (Pre-Calculation reproduces temperature and pressure
  to the last digit), different for a stated reason (a gradient on measured depth is 17 degC
  off in the deviated well), or simply different (the shipped bad-hole limits flag 48 % of
  five wells, the study's flag far less). A chapter never says which of two flags is right
  where the study made a choice the chapter cannot see.
- **A value the pane needs and the study does not state per well is the value its saved
  parameter sets hold**, said to be that: the filtrate resistivity of Pre-Calculation is the
  0.1 ohm.m at 62 degF of every saved set of wells A to D, a placeholder for oil-base mud.
- **An output of a Prep run is not named after a delivered curve.** The delivered set holds
  FTEMP, FPRESS, RMF, CT, CXO and BADHOLE; the chapters write FTEMP_GRAD, FTEMP_PC,
  FPRESS_PC, RMF_PC, CT_PC, CXO_PC and BH_FLAG. It is the rule of the porosity names again.
- **The run list's wells are matched by the start of the row, not by a letter anywhere in
  it** (`capture.mjs`): "D" matched the first row, because the field's name holds a D, and
  seven chapters were pictured on the wrong well before one sheet of the pictures showed it.
- **No well is left pinned and no tool pane is left open before a run list.** A pinned well
  narrows every module run to it (the outcome line read "1 clean" where five wells were
  meant), and a tool pane left in the log view's window sits in front of the log view in
  every picture. Restart the application, close the extra tabs, unpin, then run.
- **Depth Shift and Splice take their depth in METRES on every project**
  (`convert_depth(.., DepthUnit::Metres, ..)` in both modules; the pane prints "m"). On the
  field wells, whose depths are in feet, 2 typed as a shift is 6.56 ft and 5300 typed as a
  splice depth is below every well; both runs end clean. The chapters type 0.6096 and
  1615.44, keep the mistaken run as the warning, and give the check that catches it (the
  shifted curve against the log two feet up; each side of the splice against its curve).
  **This is the opposite of the Condition and Frame modules**, whose windows are in the
  project's depth unit: read the unit the pane prints beside a depth field before typing.
- **A normalization is compared with the delivered normalized curve before it is believed.**
  The module maps whole-well percentiles onto the pair; on wells that end in radioactive
  basement the high percentile is basement and the result is half the study's slope. The
  chapter shows that run and says how to give the module the right population. The pair
  (71 and 244 gAPI) is read off the project, never chosen in a chapter.
- **Two spellings of one formation are two formations.** The stored order holds Upper TAF
  (10) and Upper Talang Akar (11), because four wells abbreviate the name and the fifth
  spells it out. The Formation Code chapter says so and does not rename a top.
- **Nine module chapters wait for picks the project does not hold, and are not redone
  until Jauhar states them** (asked 2027-01-03): `ssc`, `sw_rtc` and `sw_imts` (the wet and dry
  clay points, the silt and irreducible terms, and the calibration constants of his own
  methods); `midplot` (the dolomite matrix density); `sw_height` (a free-water level, the
  hydrocarbon density, and a fitted height function); `thin_bed_ts` (the two Thomas-Stieber
  endpoints); `toc_passey`, `kerogen` and `gip` (baselines, maturity and gas-storage terms on
  wells that were not studied as source rock); `rt_cutoff` (the cutoff ladder). A value of
  that kind is never taken from a statistic to keep a chapter moving: the rule that a blank
  field takes a sourced fallback covers a value the study holds somewhere, not a pick the
  study never made.
- **A ceiling is applied to the porosity before it is limited.** The limited curves already
  stop at the study's 0.5; on them the chapter would cap nothing. On the unlimited density
  porosity it caps 51 samples, 49 of them coal by the study's flag, which is the lesson.
- **The fifth well is why the Brittleness chapter has a result.** Only well E carries a shear
  sonic; the elastic run ends one clean and four failed, and the chapter shows both. The
  mineral route is refused because the solver's clay volume is not declared as a clay
  volume (reported as an application gap), and the chapter quotes the refusal instead of
  running the route without clay.
- **A pane keeps what the run before it set.** The elastic run failed on every well while
  the clay input of the refused mineral run was still chosen; a recipe that follows a
  refused entry clears the fields that entry set (`"VCLAY": "(none)"`).
- **A chapter on the field wells adds no zone parameter.** The Zones chapter reads the
  precedence rule off the study's own rows (a well-wide M beside a formation's own M) and
  does not press Set.

Redone so far: `vsh_gr`, `vsh_dn`, `phi_den`, `phi_dn`, `phi_dnbk`, `phi_son`, `sspw`,
`sw_arch`, `sw_indo`, `sw_sim`, `perm_wyllie_rose`, `perm_coates`, `perm_transform`,
`rocktyping`, `lucia_rfn`, `pittman_rx`, `despike`, `smooth`, `clip`, `fill_gaps`, `flip`,
`block`, `bed_detect`, `electrofacies`, `gmm_facies`, and the tool chapters `tool_log_view`,
`tool_histogram`, `tool_crossplot`, `tool_vega`, `tool_pickett`, `tool_correlation`,
`tool_sandimin`, `tool_statistics`, `tool_zones`, `tool_data_sets`, `tool_inspector`,
`tool_versions`, `tool_db_inspector`, `tool_sql_query`, `tool_processing_history`, `tool_hfu`,
`tool_lorenz`, the whole Prep book (`ftemp_grad`, `precalc`, `badhole`, `gr_hole_corr`,
`rhob_hole_corr`, `nphi_env_corr`, `condflag`, `nphimat`, `gascorr`, `log_predict`,
`depth_shift`, `splice`, `formation_code`, and the pointer chapter `gr_normalize`),
`normalize`, `phimax`, `brittleness`, and the tool chapters `tool_thomeer_fit`,
`tool_equation_editor`, `tool_composite`, `tool_sessions_layouts`, `tool_diagnostics`,
`tool_workflow_builder`, `tool_facies_tie`, `tool_depth_reg`, `tool_tops_editor` and
`tool_ml`. The pointer chapter `multimin` holds no example and needs none.

## The diagnostic report counts the project's wells (2027-01-03)

The report's PROJECT SHAPE block printed the number of well names the redactor had MASKED as
the number of wells. A name of one or two characters is left unmasked on purpose (replacing
a single letter everywhere would shred the report), so a project whose wells are called A to
E reported `wells 0` - and "slow over how many wells?" is the first thing the report is for.
The count is now `SELECT COUNT(*) FROM wells`, and `Redactor::well_count` is gone. What did
NOT change: which names are masked. A short name still travels as it is, and the guidebook's
Diagnostics chapter now says so. Pinned from both sides by
`the_report_counts_the_projects_wells_and_a_name_too_short_to_mask_is_still_a_well`: with
the old count it reads 1 where the project holds 3, and a redactor that masked the short
names fails its second half.

## A pane shows fields, not notes (2026-12-31)

Jauhar, with five screenshots of module panes: *"i dont want any remarks 'shipped blabla2' or like
those image, check all modules and remove that"*. Measured before the change, across the 52
module panes: 66 condition cards and 80 "Shipped values elsewhere" notes on the panes' faces,
27 texts carrying a decision or requirement code. A pane is where values are set and a run is
started; a standing note under every field buried the fields.

- **One switch, OFF unless the user turns it on: Sources** (a button in every module pane's
  header; `paramSources.ts` `sourcesShown` / `setSourcesShown` / `applySourcesShown`, kept in
  `localStorage`, applied at start by `main.ts`). It is one switch for the whole application,
  so the same notes in the cutoff, Monte Carlo, ML and export dialogs follow it.
- **Off, a pane does not show:** what other products ship for a parameter (`.param-sources`),
  where a default comes from and how it was converted (`.module-custody-note`), a declared
  condition that needs nothing from the user (evaluable, inactive, still checking), and the id
  and source line of any condition. A field label's tooltip is the field's plain description.
- **Off or on, a pane DOES show a condition the selected wells cannot meet** (a required input
  missing in some well, a check that failed), as its statement and what is wrong. That is a
  warning, not a note, and it is the one card a user must act on before a run.
- **Nothing was removed, and that is the point of doing it with a switch.** The notes are built
  exactly as before and ONE stylesheet rule keeps them off the pane
  (`:root:not([data-show-sources])`). Four signed requirements are pinned on those notes existing
  (`a_missing_required_well_input_is_marked_beside_its_sourced_condition_before_the_run`,
  `source_bearing_picking_guidance_is_rendered_beside_the_parameter_without_becoming_its_value`,
  `a_converted_clay_default_shows_its_artefact_unit_named_conversion_and_canonical_value`,
  `a_disputed_parameter_stays_empty_beside_every_source_and_failed_evidence_loading_stays_visible`)
  and their tests pass unchanged. Taking the notes out of the code instead would retire those
  requirements, which is a decision about the requirement ledger and not a styling change.
- **A new kind of note joins the rule or it is back on every pane.** Give it a class and add the
  class to that one rule; do not write the note into a tooltip or a label to get round it.
- **Text a pane always shows carries no decision or requirement code and no remark about another
  product**: an output's description, an option's label, a condition's statement. Thirteen such
  texts were reworded (`DEC-060 ENVCORR one-hot group`, `parity only`, `Geolog MODIFIED`, the
  clay provenance flag's description). The code belongs in the comment above the line and in
  the record of the run. An option label still has to tell two methods apart: the two rounded
  Larionov forms say what they reach at a gamma-ray index of 1, which is the difference.
- **A module's help text follows the same rule** (`ModuleSpec.doc`). It is the tooltip of the
  module in every ribbon menu, and the Help card falls back to it, so it is on screen without
  anyone asking for a source. Thirteen modules' texts were reworded: requirement, decision and
  finding numbers out of nine, a pointer to a file under `docs/` or to a source file out of four,
  and "the dossier" out of one. **What stays is the attribution**: the published paper a method
  comes from and the products a default was checked against (the provenance rule - an
  attribution is not stripped while what it describes ships). The numbers stay in the comment
  above the line. Pinned from both sides by
  `a_modules_help_text_carries_no_internal_code_and_keeps_its_published_source`. **Not swept:**
  the text of a refusal, and a parameter's `default_source`, which is a source note and is
  already behind the Sources switch.

Pinned from both sides by
`a_pane_keeps_source_notes_off_its_face_until_sources_is_on_and_a_condition_the_wells_cannot_meet_stays`:
a rule that hid every card would hide the warning too, and fails it.

## Formation Code: one number per formation for the whole project (2027-01-02)

`formation.rs`, module `formation_code` (Petrophysics, Data Prep). It writes FORMATION, a class
curve: at each depth, the number of the formation (zone) the depth lies in. A prediction takes it
as an ordinary input curve, the log view draws it as blocks, a crossplot colours by it. It exists
because a model that predicts a log from depth uses depth for two things, compaction and which
formation a sample is in, and the second reading fails in a well on an uplifted block. Measured
on a 48-well field study, through the ML pane, with FORMATION as a fourth input and the same 12
whole wells blind: XGBoost blind RMSE of a density prediction 0.0665 to 0.0598 g/cc (R2 0.899 to
0.919), KNN 0.0731 to 0.0652, and the one blind well on an uplifted block 0.072 to 0.056.

- **The order is read from the wells' own sequences, never from depths.** A formation comes before
  another when it is the shallower of the two in most of the wells that hold both
  (`precedence_order`). Ordered by average depth, which is the shorter rule, the deep formation
  of an uplifted well is filed among the shallow ones: the very error the curve removes. Only
  two names that no well holds together are placed by average depth, because for them there is
  no sequence to read. A circle of disagreement still gives an order. Names are compared without
  case or spacing (`norm`).
- **A code, once given, does not change.** The order is stored with the project (`documents`,
  type `formation_order`) on the first run. A name the list lacks is ADDED AT THE END, whatever
  depth it lies at. Worked out afresh on every run, adding one well could move a tie between two
  formations never seen together, and every curve already written in other wells, and every
  model fitted on one, would mean something else with nothing to say so. `OPT_ORDER = REBUILD` is
  the user's own decision to start again; after it every FORMATION curve and every model that
  read one has to be made again, and the module's text says so.
- **The order is made once per run, under the write lock, and a well's read never writes.**
  `workflow::run_workflow_module_into` calls `formation::ensure_order` in the block that already
  reads project-level facts once; the per-well read (`resolve_param_arrays_with_default_usage`, on
  a pooled reader) only reads the stored list and hands the module `__FORMATION_CODE`, beside the
  zone ordinal `__ZONE_INDEX`. The zone ordinal is a well's own count from its first zone and is
  NOT a formation number: the same sand is 1 in one well and 0 in the next.
- **A depth in no zone has no code, never 0**, and so does a depth in a zone the order does not
  hold. A well with no zone over its logs is refused by name with the control that builds zones
  (Zones pane, From Tops); nothing is written for it.
- **FORMATION is a class** (`modules::class_outputs`): a re-frame takes the mode, never a mean.
- **One ordered column, not one column per formation.** Measured on the field study, outside
  the application: for XGBoost and KNN the ordered code does as well as or better than one
  column per formation (blind RMSE 0.0605 against 0.0610; 0.0652 against 0.0657). A
  straight-line model gains more from separate columns (0.074 against 0.098), and does not get
  them here: that is a known limit, stated, not an oversight.
- **What it does not do:** it does not follow the tops afterwards (move a top, rebuild the zones,
  run it again). The stored list is readable in the SQL Query pane (`select json from documents
  where doc_type = 'formation_order'`).
- **A formation curve's numbers are shown with their names (2027-01-02).** The log view's track
  header lists the formations the well holds, each beside the colour of its blocks; the cursor
  readout reads "1 · LESTARI"; a crossplot coloured by the curve names its classes. All three ask
  ONE command, `get_class_labels` (`formation::class_labels`), and share the pure pieces in
  `src/ui/classLabels.ts`. Five rules. **A formation curve is known by what wrote it, never by
  its name**: the run declares each class curve it writes with its module (`curve_class.source`)
  under the name actually written, so a prefixed FORMATION is one and a curve somebody called
  FORMATION is not. Every other class curve (a facies, a flag, a predicted class) gets no names:
  a number under the wrong list is worse than a number. **A name is spelled as the zones most
  often spell it**; the stored order holds one compared form in capitals. **The key lists only
  the classes the well holds**, read from the first load, which is the whole well. **The names
  say when they may not fit**: a rebuild that moves a code re-declares every formation curve
  written so far as written before it (`ensure_order`, `BEFORE_REBUILD`), and a well's next run
  declares its curve afresh. So the mark is set where the codes change, needs no clock, and
  covers a curve a workflow wrote as well as one a single run wrote; comparing the rebuild's
  time with the well's last Formation Code log set was tried first and missed a workflow's
  curve, whose log set carries the workflow's name. A rebuild that only adds names at the end
  marks nothing. A marked curve is still a class curve. The log view says so above the key,
  and the crossplot falls back to numbers, because a legend has no room to say it. **The key is laid in columns
  filled downwards** (`.class-key`), so it keeps the order of the rock and twelve names cost
  three header lines in a wide track. Colours repeat past twelve formations
  (`FACIES_PALETTE`), which is why the key is names. Pinned from both sides by
  `a_formation_curve_is_named_by_what_wrote_it_and_says_when_the_order_was_rebuilt_since` and
  `a_class_with_a_name_is_shown_by_its_name_and_a_class_without_one_by_its_number`.
- **The printed header of a formation track lists its formations too (2027-01-02).** Jauhar:
  "go ahead with the printed key". `composite.rs class_keys` makes the key once per print, beside
  the converted scales, because the header band is measured with it. Seven rules. **The key is
  drawn by the lines every other header entry is drawn in** (a key row is a `HeaderRow`; the
  lines are `HeaderLine::Name` with no scale line), so the rule that the colour marks of a
  layout are one size reaches it with no code of its own. **Only the classes the PRINTED
  INTERVAL holds are listed**, by the blocks' own rounding, where the screen lists the whole
  well: a page of four formations has a key of four. **A track gets a key only where it lists
  no value entry**; a class curve beside value curves keeps the header those curves always
  printed. **Names that may not fit are not printed**: a curve the order was rebuilt under
  prints its blocks and the words "class blocks", as the crossplot falls back to numbers - a
  deliverable has no room for a caveat. **A facies track, a flag, and a curve read from a named
  imported set print as they did.** **A key of more than four names is laid in columns where
  its track holds them** (`class_key_shape`: as many as fit with every name whole at the
  standard size, no more than needed, filled downwards), because the band is ONE height for the
  layout and a list of twelve in one column took 41 mm off every track of every page; in two
  columns it takes 23 mm and the same well printed on 3 pages where it had taken 4. A short
  key stays one list read downwards, and a narrow track stays one column and fits its names as
  any header does. **Past what its columns hold, the last line counts the classes left out.**
  A layout with no key prints the bytes it always printed: the key is an argument that is
  empty everywhere else. Pinned from both sides by
  `a_printed_class_track_lists_the_named_classes_its_interval_holds_and_any_other_prints_as_it_did`.

Pinned from both sides by
`a_formation_is_ordered_by_the_wells_own_sequences_and_not_by_its_depth`,
`a_formation_code_once_given_does_not_change_until_the_order_is_rebuilt`,
`a_depth_in_no_formation_has_no_code_and_is_never_the_first_formation` and, through the runner,
`a_formation_has_one_number_in_every_well_and_a_well_with_no_zone_is_refused_by_name`.

## Refusing a click that needs a well (2026-07-31)

`src/ui/needWell.ts` `requireWell(action)` is the ONE refusal for an action that works on the
selected well, and it opens a named dialog rather than writing to the status bar.

**A status-bar line is the wrong place to refuse a click.** The user picked "Import SCAL…" and
expected a file dialog; what they got was nothing, with the reason in a corner of the window nobody
was looking at. "Nothing happened" is indistinguishable from a broken button, and the usual next
move is to click it again — which does nothing again. It is the same family as every other
refusal in this app (an undeclared stain, an unimpregnated plate, a plug with no partner inside the
depth tolerance): each is refused BY NAME with the fix stated. This was the one place still quiet.

The status line still receives the message, because it belongs in the record of what was attempted;
it simply cannot be the only place it appears. One helper rather than nine copies — the
`followCore.ts` argument: same decision, and nine copies is nine places for the wording to drift.
Callers: Export LAS, Import DLIS, Import SCAL, Import deviation, Import Aux, Import pictures, Data
Sets, Shift Core, Well header.

### And the words it refuses in (2026-08-22)

`requireWell` was the shape; this is the shape written down, because the app was refusing by name
in **two different voices**. The petrography tools named the pane to go and fix it; the import
checks read like a schema validator arguing with its own author - *"CONTINUOUS_REGULAR requires a
finite non-zero declared STEP"* is true and tells a petrophysicist nothing they can act on.

**The house pattern, taken from this app's own best three messages** (`petrography.rs` 2058 / 2115 /
2137), is: **what was refused, naming the thing - why the app cannot simply guess - what to do,
naming the control by the label printed on it.** The fix comes last and names a real destination
(`Plate Details`, `Reference plate`, `Sampling style`, `Regular-step tolerance`, `Import Images`) -
never "check your settings".

Three rules that are not obvious from the pattern alone:

- **A skip line in a list is a different genre from a refusal that stops the run.** `epoxy_check`
  renders as `"PLATE-07: not impregnated - ..."`, once per plate, and a pore-area run can skip 134
  of them. Those stay short and PARALLEL with each other, and the fix is stated **once**, by the
  run-level refusal. Repeating the instruction 134 times buries the plate names, which are the part
  the reader needs.
- **A pass-through keeps the inner error.** `"{} cannot be a reference plate: {}"` forwards the
  runner's own message; appending a generic instruction to it would bury the specific one.
- **Where a test pins a refusal it pins the NAMING phrase, never the prose.** `at least two
  minerals`, `sampling style has not been verified`, `quantity-kind mismatch`, `cannot be a
  reference plate`, `no reference plate covers` - those say WHICH condition fired, which is the half
  worth pinning; the sentence after them is copy and may be improved without touching a test. Keep
  it that way when adding a refusal.

Pinned by `source_hygiene_tests::a_refusal_that_stops_a_run_says_what_to_do_about_it`, which holds
the audited list of 24 named refusals and fails if one stops naming a fix, and by
`one_refusal_is_worded_once_and_called_twice_rather_than_copied` - the four copies of *"no pictures
in ... for this well"* were one wording waiting to drift, and are now one function called twice per
file. Rust refusal text stays ASCII (` - `, never an em dash), matching the exemplars.

## The Organic design system (2026-08-01 — the standing UI mindset)

Jauhar delivered a high-fidelity redesign handoff and made it the STANDING design scenario:
every UI change from here works inside it. The authority is **`docs/design_organic/`**
(README.md = the spec, organic-tokens.css = the token sheet — read values from it, never
eyeball; the .dc.html mockups carry options 1a–1g and client skins 2a–2b). Increment 1
(the foundation) and increment 2 (1b Field Dashboard: Caprasimo header + scope tag,
segmented Flag/Metric pills — the `.seg`/`.seg-opt` component is now the app's segmented
control, KPI cards reading the EXISTING aggregation helpers, uninterpreted zones greyed
in the grid with gross kept and judged cells dashed — the workbook's blank-is-not-zero
rule) shipped 2026-08-01, and increment 3 (1d module pane: initial chip + Caprasimo
title + in-pane Help off spec.doc, `wellScope` restyled as the RUN ON segmented pill —
shared, so every batch dialog inherited it, args in a responsive 2-col grid with units
RIGHT of numeric inputs, sage zone-precedence callout, "Run <short>" footer) shipped the
same day. Increments 4–5 (2026-08-01) closed the set: 1g start surfaces (boot overlay =
identity column; the blank canvas is `startSheet.ts` — New/Open ARE the ribbon tools by
id-click, recent rows route through the ribbon's switchProject guard via the
`sandibumi:open-recent-project` event), 1e import rail + provenance footer on
`importSetDialog`, 1f report buttons (Render primary, saves secondary) + page-on-rail
preview, 1c plot surfaces via the `--plot-bg`/`--plot-grid` tokens read by
`plotCanvas.readTheme` (warm neutral area, WHITE gridlines on light; dark overrides the
gridline; log-view tracks untouched), plus the harmonization sweep (`form-run-btn`,
`lp-btn`, guard dialogs → pills/16px). **Deliberate deviations, both FEATURES not
restyles, awaiting Jauhar's word: the 1d "Preview one well" ghost button, and 1e's
3-step mnemonic-mapping wizard (mnemonics map automatically in Rust).**

**The brand is NOT the accent** (Jauhar, 2026-08-01: "sandibumi logo and color should be
preserved anywhere"). `--brand: #c67139` is declared once at `:root` and must never appear
in a `[data-theme]` block — dark included, where it still clears 4.5:1. The wordmark had
been painted with `--accent`, so every client skin re-rolled it and SandiBumi read
Halliburton red on that theme: a skin recolours the APPLICATION, never the product's own
mark, and a client-facing screenshot showing the operator's red as our identity
misattributes the software. Three surfaces consume it — `.ribbon-brand`, `.boot-title`,
`.start-wordmark` — and all three are `data-no-i18n`, because the product name is no more
translatable than a well name. The logo mark carries its own baked cream tile (`#F3D5B9`
in the SVG) and that tile is what keeps the mark's colours intact on any ground; it is
ROUNDED rather than removed (5px at 18px, 18–20px at 72px) so it reads as a logo tile
instead of a bare square on a non-cream skin.

**The split that governs everything: chrome goes Organic, data stays dense.** The ribbon,
dialogs, buttons, tags and panel frames take the warm rounded look; log tracks, grids,
trees and tables keep their professional density — engineers on small screens are the
audience, so never add air to data UI (dock gap 7px, dock inset 8–10px are deliberate).

What the foundation established, and the rules that keep it coherent:

- **Tokens**: default `:root` is now the Organic theme — cream ground `#f5ead8`, WHITE
  panel cards, terracotta `#c67139` + sage `#7a8a5e`. Mapping from the handoff ramps:
  `--border`/`--border-strong` = neutral-200/300, `--text-dim` = **neutral-700**,
  `--accent-dim` = accent-700, the `-soft` pair = the 100 tints. Dark theme and the five
  client skins keep their own colour blocks untouched. `--text-dim` was neutral-600 until
  2026-08-22 and that was the handoff's own mapping — it measured 4.29:1 on a white panel
  and 3.55:1 on the cream, and it was the odd one out, since every other theme in the app
  already sets its secondary text between 5.07 and 6.33. Same ramp, one step down.
- **Shape is theme-INDEPENDENT** (client skins recolor, never reshape): pills
  (`--r-pill`) for buttons, ribbon tabs, segments and chips; 12px (`--r-lg`) panel cards;
  16px (`--r-xl`) dialogs; `--r-sm`/`--r-md` for dense inline controls unchanged.
- **Spacing comes from ONE scale: 2, 4, 6, 8, 12, 16, 20, 24, 32** (`--s-1` to `--s-6` name the
  first six). Until 2026-12-30 the scale was declared and used seven times against 963 raw pixel
  values, 31 different ones, and it showed: the Equation Editor's twelve fields sat 3, 6, 8, 10,
  13, 17 and 18 px apart. Three rules. **A container sets the gap between its children and a
  child adds no margin of its own to it** - stacked margins are how one form grew seven gaps.
  **A button, a field and a dropdown are one height, 26 px** (4 + 4 around a stated 16 px line
  and a 1 px border), so controls in a row line up without a nudge; the dense log-view toolbar
  keeps its own smaller controls. **A surface is moved onto the scale whole and MEASURED before
  and after** in the running preview (gaps between consecutive children, control heights), never
  by eye and never by a blanket search-and-replace: the ribbon's heights and the dock gap are
  load-bearing, and data UI must not gain air. The count of declarations still off the scale is
  pinned by `a_spacing_value_comes_from_the_one_scale_and_the_count_still_off_it_only_goes_down`
  (11 on 2026-12-30, after every surface was moved; the eleven are indents and offsets that are
  measurements, named below); lower it in the change that fixes a surface, never raise it. A 1 px
  hairline nudge and a negative optical correction are not spacing and are not counted.
- **The ribbon on the scale (2026-12-30).** A tool is 48 px: a 20 px icon, 4, a stated 14 px
  label line, 4 + 4 and the border; a group caption has a stated 12 px line. Both lines are
  stated so the space around a tool is a whole number of pixels on every machine. **A lone tool
  in a group is centred above the caption exactly as a row of tools is** (`margin-block: auto`
  on a tool that is a direct child of the group): without it a lone tool sat 9 px and a row
  10.5 px from the top of the ribbon, so tools in neighbouring groups did not line up and the
  half pixel blurred their icons. **The window inset is ONE number, 8 px**, for the ribbon and
  the dock, left, right and bottom, so the ribbon card and the panel cards share their edges.
  `.ribbon-body` stays 82 px and the dock gap stays 7.
- **Panel headers on the scale (2026-12-30).** A header button is a fixed 20 px square with its
  glyph centred, never padding around a glyph: padded, the buttons took their glyphs' widths
  (22, 16.5 and 20 px in one row) and no two panels' buttons lined up. The Wells toolbar buttons
  are the height of the dropdown beside them (26 px; they were 21). **A size the docking library
  states in rem is restated in px in our theme**: the application's root size is 12 px, so the
  library's 0.25rem 0.5rem tab padding came out as 3 by 6 px, off the scale and tied to a font
  size nobody chose it for. The log-view toolbar keeps its own dense 20 px controls.
- **A button's face is a drawn icon, never a character (2026-12-30).** `src/ui/icons.ts` holds
  the drawings, in the ribbon icons' own style (20 by 20 box, 1.5 stroke, round ends,
  `currentColor`), written by hand for this project and taken from no icon set. A character is
  drawn by whichever font the machine falls back to, so the same button was an outline on one
  machine and a colour picture on the next - the waste basket, label, pin, crayon and torch were
  emoji. `setFace(el, "icon:gear")` or `"icon:gear Properties"` sets a face; a helper that takes
  a button's text takes the same string. **An icon-only button carries a `title` or an
  `aria-label`**: the drawing is hidden from a screen reader, so without one the button has no
  name. **`.has-ico` sets `display`, so it is paired with `[hidden]`** - the dock-back button is
  hidden most of the time. **A mark inside text stays a character**: the arrow in a menu path,
  the warning and tick of a result line, a pinned well's star, a tree's twisty, a sort arrow.
  Those are read as part of a sentence or a cell. Pinned by
  `every_icon_a_button_asks_for_is_one_that_is_drawn`, which also fails on any emoji in
  `src/ui`.
- **The theme the menu calls Default is the default** (`theme.ts` `DEFAULT_THEME`, 2026-12-30).
  It was "system" until then, so on a Windows set to dark the application opened dark and the
  Organic look it was designed in had to be looked for. Following the operating system is still
  a choice, and a machine where it was chosen keeps it; only a machine with nothing stored
  changes. `index.html` carries `data-theme="light"` on `<html>`, so the first paint is already
  this theme. Pinned from both sides by
  `a_machine_that_never_chose_a_theme_opens_in_the_one_called_default_and_a_chosen_theme_is_kept`.
- **Panels are white cards on the application ground, and that has to be stated (2026-12-30).**
  The docking library paints the dock itself with `--dv-group-view-background-color`, the
  variable that makes a card white, and never reads `--dv-background-color`. So the whole
  workspace was white behind the cards: white gaps between panels and a white square behind
  every rounded corner. `.dockview-theme-sandibumi .dv-dockview` now sets the ground,
  `--dv-separator-border` is transparent (the library's separator is a rule along one edge of
  the next card, a border the cards deliberately do not have), and **no panel paints its own
  body in the ground colour** - Processing and Performance did, and with a correct ground they
  had no edge and read as holes. Pinned by
  `panels_sit_on_the_application_ground_and_no_panel_body_is_painted_in_it`.
- **Module panes and SandiMin on the scale (2026-12-30), measured in the running application.**
  Three faults that were not spacing values. **A field in a module pane is as tall as its own
  content** (`align-self: start` on the row): a grid item stretches to its row and a control with
  `flex: 1` in a column then fills it, so a dropdown beside a field carrying three notes was drawn
  128 px tall. **A selector for text fields includes `input:not([type])`**: a field written
  without a type attribute matched neither `[type="text"]` nor `[type="number"]`, and SandiMin's
  mnemonic boxes were raw white browser controls in a pane of themed ones. **`.lp-btn` and `.btn`
  are one control and one height.** SandiMin's matrix fields stay dense (22 px, 2 by 4 px
  padding - at 6 px sideways a value such as 0.247 was cut off) and its run rows are forms
  (26 px). A real pane is measured through the sandbox application's debug port, because a module
  pane does not open in the browser preview.
- **The other tool panes on the scale (2026-12-30): 33 ribbon tools opened and measured in the
  running application, before and after.** Four rules it left. **A dense data row takes 2 px
  above and below and no stated line height**: the Wells tree, the history list and the zone,
  catalog, version and parameter tables. They were 3 px, which is off the scale; 4 px would add
  air to data, and a stated 16 px line would make a row taller than it was. A tree row is 18 px
  (it was 20). **The eleven values still off the scale are measurements, not spacing**: the
  indent of each level of the Wells tree (22, 34, 46, 58 px), a label column's width repeated as
  an indent (84, 92 px), room left for a button that sits over a card (30 px), a column gap of
  the ML pane (34 px) and one half-pixel tick alignment. Do not round them to the scale; do not
  add a twelfth. **A control written without a class is still a control**: the Workflow Builder
  and the Monte Carlo panes build buttons, and the Workflow Builder some fields, with no class,
  and those kept the browser's grey outset buttons and white inset boxes. One rule covers a
  plain button in `.sm-dialog`, `.mc-dialog` and `.workflow-dialog`; `.workflow-mini` and
  `.mc-mini` have a face of their own, stated BEFORE `.workflow-mini-active`, which has the same
  weight and must win. A new pane that builds a control without a class needs its root in that
  rule or a class on the control. Pinned by
  `a_plain_button_or_field_in_the_workflow_and_monte_carlo_panes_is_themed`. **A plain FIELD in
  a `.mc-dialog` pane is themed by a rule written inside `:where()`** (2027-01-02): the flow-unit
  pane had two white browser boxes, Lorenz two and the saturation-height fit three, measured
  in the running application. `:where()` gives the rule no weight, so SandiMin's dense matrix
  fields (its root is `.mc-dialog` too), the ML pane and Monte Carlo's rows keep their own
  look; a rule of ordinary weight there would restyle all three. **A pane's tabs share one
  content box and an inactive tab is not in the page**: measure a pane with its own tab in
  front, or the numbers are another pane's. **A result note is in the warning colour only
  where the run fell short of what was asked**; the flow-unit note that names which criterion
  ran is drawn dim. **A run button is
  as wide as its label, in a pane as in a dialog**: Monte Carlo's was `width: 100%`, sized for a
  520 px dialog, and in a pane it was an orange bar across the window. The rule is stated once,
  on `.form-run-btn` itself, as `width: fit-content` - and NOT as `align-self`, which would
  also move the button in a row: Statistics and Cutoff Sensitivity had the same 1,400 px bar
  because a button with no width is stretched by a column of fields. A run button is 26 px
  high like every other button (it was 26 in one pane and 28 in the next), and **a button's
  label stays on one line** (`.btn`, `.lp-btn`, `.form-run-btn`, a button in a run row): in a
  narrow pane a wrapped label made a button 42 or 62 px tall. Pinned from both sides by
  `a_run_button_is_as_wide_as_its_label_and_no_rule_stretches_one_across_its_pane`. **A pane
  that is a column of fields above a plot caps the FIELDS at the form width (620 px) and lets
  the plot fill** (Cutoff Sensitivity; the SHF Fit rule again): uncapped, a box holding the
  number 60 was 1,200 px wide. Numbers in that pane have one width. **A tick box under its
  label sits at the left**, where the label starts; a stretched tick box is drawn in the
  middle of its cell. **A heading in a pane
  takes the heading spacing a dialog has (12 px above, 4 px below), stated in the stylesheet**:
  an `h4` with no rule keeps the browser's 1.33 em, which is 15.96 px here and off the scale.
  The Zones pane and the Versions pane had such headings; `.zones-pane h4` and
  `h4.field-label` now cover them. **A gap set in code is set in px, never in em**: the root
  size is 12 px, so 0.75 em is 9 px. **A pane that loads its content after it opens is
  measured after the content is there**: Zones, Versions and the ML pane were first measured
  empty and reported as clean or as blank. After this, Zones (6,306 values), Versions (6,480),
  the ML pane and the Field Map's toolbar are all on the scale. The Field Map was measured
  with no wells on it, because the project it was opened on holds no well locations.
- **Type**: `--font-heading` on exactly four surfaces — brand wordmark, screen/dialog
  titles, KPI numerals, start-screen wordmark — never data cells, axis labels or track
  headers. Figtree is the body/UI face (`--font-body`, and first in `--font-canvas`).
  **Fonts are BUNDLED** in `public/fonts/` (`figtree-var.woff2` is the variable font,
  300–900, so the app's base weight 500 renders true) — never a runtime @import: field
  machines are offline, and the fallback would land on exactly the machines client work
  happens on.
  **The display FACE changed 2026-08-28** (Jauhar: *"change ALL this kind of font with
  more natural and professional font"*): Caprasimo is retired and its woff2 deleted, and
  `--font-heading` now resolves to Figtree — emphasis comes from **weight**
  (`--fw-heading` 700, `--fw-wordmark` 800) rather than from a face that only ever had
  one. The token stays separate even though both now name one family: it is the seam
  that keeps the application's voice one edit wide, and the four-surface list plus the
  ban on display type in data are unchanged. `docs/design_organic/README.md` records the
  ruling; the Caprasimo mentions still in that file and in the `.dc.html` mockups are the
  2026-08-01 handoff AS DELIVERED and are deliberately not rewritten — read the face from
  `organic-tokens.css`.
- **Interaction**: hover is a TINT from the accent ramp (`--accent-soft`), never grey;
  pressed is one ramp step darker (mix toward `--accent-dim`, so client skins get their
  step for free); focus is a 2px accent outline at offset 2, and since 2026-08-22 that one
  ring covers `select`/`input`/`textarea`/`a[href]` as well as buttons. Transitions stay
  paint-only — and an audit that drives the UI must inject `* { transition: none }` first,
  because `getComputedStyle` returns the INTERPOLATED value mid-transition, so reading a
  colour in the same tick as a theme switch returns the OUTGOING theme's.
- **On a surface FILLED with the accent, the label decides the direction** (2026-08-22).
  White on the light terracotta measures 3.61:1 and on the dark amber 2.70:1, and darkening
  the fill rescues neither — white needs `#8c491a`, which reads 2.54:1 against the dark
  ground and stops reading as a button. So **`--on-accent` states the label** (ink on light
  and dark, white on the five colour themes) and **`--accent-hover`/`--accent-active` move
  the fill AWAY from it** — lighter under an ink label, darker under a white one. The fill
  itself is never changed to fix contrast: the terracotta is the design. A lightened fill
  loses its edge against the cream (2.52:1, under the 3:1 non-text floor), so those states
  pin the boundary with an `--accent-dim` border. The accent used **as TEXT** on a panel is
  `--accent-text`, not `--accent` — on light that is accent-700, because the brand
  terracotta reads 3.61:1 on white. Every theme declares all four or a label silently
  inherits another theme's ground; pinned from both sides by
  `every_theme_declares_the_label_its_own_accent_fill_can_carry`.
- **Load-bearing details**: `.ribbon-body` is 82px, not 80 — the card's 1px borders
  would otherwise clip the tool captions. The unsaved-state dot goes panel-white on the
  ACTIVE ribbon tab (`--warn` red on the terracotta pill is invisible, and that dot is
  the only warning visible without opening the Project tab). Dock cards clip with
  `overflow: hidden`; every floating menu is `position: fixed` and escapes — keep new
  menus that way. The dock gap lives in `workspace.ts` (dockview theme `gap: 7`), not CSS.

### What names a control, and what a dialog owes a screen reader (2026-08-22)

- **`formRow` associates its own label, and that is why it must stay the way rows are built.** The
  row is a two-column grid, so the label is a SIBLING of its control - neighbours in the layout,
  unconnected in the accessibility tree. Measured on the running app before the fix: a select built
  this way resolved to **no accessible name at all**. `formRow` now links them (`labelableIn` finds
  the control, generating an id only when it has none), so **333 call sites across 51 files** were
  fixed in one place. A new dialog that hand-rolls its own label/control pair opts out of that and
  gets the old bug back - use `formRow`.
- **`button` is deliberately excluded from `LABELABLE`.** A button already carries its own name
  from its text, and pointing a label at one makes the label text CLICK it - so "Core file" beside
  a Browse button would open a file dialog.
- **Never add `aria-modal` to these dialogs.** They are non-blocking by design (the scrim is
  pointer-transparent, and the user keeps working in the panels behind them). `aria-modal="true"`
  asserts the rest of the application is inert, which would hide the whole workspace from a screen
  reader while every other user carried on. `role="dialog"` plus `aria-labelledby` on the title is
  the correct pair, and is what `modal.ts` sets.
- **A dialog takes focus on open and gives it back on close.** `openModal` focuses the DIALOG (not
  its first field, so the title is read first) and restores focus to whatever opened it. A caller
  that wants a particular field focused still wins, because it runs after.
- **The ribbon tab strip is a real tablist**: `role="tab"` + `aria-selected` + `aria-controls` in
  `index.html`, and `attachTabs` keeps `aria-selected` in step with the `active` class - which is
  otherwise the ONLY place that information exists. There is deliberately **no roving tabindex or
  arrow-key navigation**: that would remove five working tab stops, and it is an authoring-practice
  nicety rather than a WCAG AA requirement.
- **`.ribbon-body` scrolls the active panel to follow FOCUS, not just the chevrons.** Measured with
  a real Tab keypress at a 640px viewport: focus landed on a tool whose right edge was 9px outside
  the window and the panel did not move, so a keyboard user was operating a button they could not
  see. `scrollLeft` is assigned directly - `scrollIntoView` would also scroll ancestors and jog the
  whole workspace.
- **`#status-bar` is `role="status"`, not `contentinfo`.** It is where `setStatus` writes, including
  every refusal that also opens a dialog, and a polite live region is what makes those reach a
  screen reader at all. It is not a body child, so it was never exposed as `contentinfo` anyway.
- **Ask the accessibility tree, never grep.** Two "defects" found by grepping the source did not
  exist - the ribbon selects are wrapped in `<label>` (a valid implicit association) and `i18n.ts`
  has always set `document.documentElement.lang`. An audit that drives the UI must also inject
  `* { transition: none }` first, for the reason recorded under the design system above.

## The launch screen (2026-08-01)

`bootOverlay.ts` is a portrait launch card — artwork, mark, wordmark, edition and copyright — the
shape every subsurface application uses. **It never delays the launch** (Jauhar: *"dont make start
longer, its filler while waiting"*): it appears only after `SHOW_AFTER_MS` so a fast open cannot
flash it, and `finish()` removes it the instant the database is live. There is deliberately no
minimum display time, which is what turns a splash from a courtesy into an obstacle.

The version line reads from `package.json`, so a bump cannot leave the launch screen claiming an
older build; the YEAR is the edition, the way IP 2018 and Petrel 2024 are. The artwork is INLINE SVG
in the BRAND's own colours — a launch screen that waits on an asset is the one screen that must
never fail to appear, and a client skin must not re-roll the product's identity (the
brand-is-not-accent rule).

## The diagnostic report: sendable, or it does not exist (2026-08-22)

`docs/OBSERVABILITY-2026-08-22.md`. Project ribbon -> Monitor -> **Diagnostics...** builds ONE
plain-text file a user can send when they report "it was slow" or "the numbers look wrong".
`diagnostics.rs` collects, redacts and renders it; the pane (`diagnosticsPanel.ts`) shows it in
full before anything is saved.

**It is not telemetry and must not become one.** Nothing is transmitted, nothing is collected in
the background, there is no daemon and no phone-home. The user presses a button, reads what it
produced, and decides whether it goes anywhere. Do not add a scheduler, an uploader or an opt-out.

- **A name from the shipped vocabulary travels. A name the user invented is masked.** Module ids,
  curve mnemonics, job kinds and error text are OURS and are the diagnosis. Well names, field
  names, the project name and every file path are the client's and are replaced - `WELL-1`,
  `WELL-2`, consistent within ONE report, mapping never stored.
- **The mapping is built from the project's OWN well and field list, never from a pattern**, and
  applies LONGEST NAME FIRST - with `SANDI-1` and `SANDI-10` in one project, the short name first
  leaves `WELL-1` followed by a stray `0`. Redaction happens once, at RENDER: `record_op` stores a
  label verbatim because the Processing panel shows the same label and needs it intact.
- **Parameter VALUES travel; curve values never do.** Jauhar's call, asked as an explicit choice -
  without m, n, a, Rw and the cut-offs there is usually no way to say why a number looks wrong. The
  consequence is that the file carries the client's own calibration, so it SAYS SO above everything
  else, in the report and again in the pane above the Save button. Do not quietly widen what
  travels; these were two separate decisions and the report states which is which.
- **Pinned from BOTH sides** by
  `diagnostics::tests::a_report_carries_the_shape_of_the_problem_and_none_of_the_delivery` - a
  redactor that blanked the whole file would satisfy "nothing leaks" perfectly and be useless, so
  the module name, the duration and the counts are asserted to SURVIVE.
- **`jobs::run_job` is where an operation is timed**, because it is the one choke point every
  module run, chain, import, export and render passes through (25 `run_simple_job` sites all
  delegate to it). Time it there, never at a call site.
- **`diagnostics::boot_step` prints AND records from one `t.elapsed()`.** A second call would print
  one number and record another. The single exception is `init_db_resilient`, whose console line
  names the project PATH: it takes one measurement and uses it twice, so the path reaches the
  console and never the report.
- **A shipped panic CLOSES THE WINDOW; it does not poison a mutex.** `[profile.release]` sets
  `panic = "abort"`, so a built `sandibumi.exe` runs the panic hook and then terminates - measured
  with a probe compiled both ways, not inferred. With `windows_subsystem = "windows"` there is no
  console and no dialog either, so the user's whole report is *"it just closed"*. Mutex poisoning
  is real only under `cargo test` and `tauri dev`, which unwind. **Do not "harden" the 182
  `db.0.lock().unwrap()` sites** - that was SECURITY-REVIEW F2's recommendation, it is withdrawn
  there, and it would change no shipped build's behaviour at all.
- **Therefore a crash record must reach DISK inside the hook.** `record_internal_error` writes to
  `crash-log.txt` beside the recents and the trusted-code list - never into the project, which is
  both what travels between operators and what may be unopenable at that moment - and the NEXT
  launch's report reads it back, redacted and dated. An in-memory record is unreadable by
  construction: the process is gone a microsecond later. Capped at 40, newest kept, and a
  multi-line panic message is collapsed into ONE record so a stack cannot look like several
  crashes.
- **`civil_from_days` is Hinnant's algorithm and the report formats its own dates**, because no
  date crate is a dependency and the plain-text file is read days after the crash. Checked against
  Python's calendar over 100,000 days; pinned at 1900-03-01 and 2100-03-01, the century years that
  are NOT leap years - added because mutation testing showed the first three anchors left the
  century-correction term entirely uncovered.
- **An `unreachable!()` in an import path is a closed window, not a failed import.** Under abort
  there is no "fail this file and carry on". Prefer a parse error even where the arm is provably
  dead today (SECURITY-REVIEW F3, `parsers.rs`) - the cost is one line and it cannot be armed later
  by an unrelated edit.
- **The surface token is `--bg-panel`. There is no `--panel`.** Found by measuring this pane's
  contrast: `background: var(--panel)` is an invalid declaration CSS drops silently, and three
  pre-existing rules had been doing it - including `.module-contamination`, the caution card. A
  dropped background does not fail any gate and does not look broken; it looks like a design
  choice.

## A project file is not inert (2026-08-22)

`SECURITY-REVIEW-2026-08-22.md` finding F1. A `.duckdb` carries **saved equations** (the
`equations` table — the store `equations::save_equation` writes; no `documents` row with doc_type
`equation` has ever existed, and both the notice and the diagnostic report counted that empty
store until 2026-08-27, so a foreign project full of user-authored Python produced no notice at
all) and **saved ML models** (`ml_models.data`, a joblib pickle that executes on load, before
every check around it). Both are instructions rather than numbers, so a project that arrived from
somebody else is an attachment, not a data file. Both counts now come from ONE helper,
`project::code_counts` — a consumer that writes its own COUNT query is the regression returning.

Jauhar's call, put to him as a choice: **warn once, then let it run** - never gate, never refuse.
`project_code_notice` counts what is there, `showProjectCodeNotice` says it once after the
workspace is up, `trust_project_code` records it. A project holding only curves says nothing, and
`new_project` trusts what it creates so the user's own work never nags them.

- **The acknowledgement lives in `%APPDATA%\SandiBumi\trusted-code.json`, NEVER inside the
  project.** A marker in the file travels with it, so a project passed between two operators would
  carry a trace of every machine that had opened it - the client-identifier rule pointed at file
  metadata. Pinned from BOTH sides by
  `project::tests::a_project_from_elsewhere_is_announced_once_and_nothing_is_written_into_it`,
  which compares the project's bytes: stamping the acknowledgement inside would pass the behaviour
  half on its own.
- **`SANDIBUMI_CONFIG_DIR` is process-global**, so every test redirecting it takes the `CONFIG_DIR`
  guard in `project::tests` first. Without it two such tests race.
- **It is a notice, not a defence.** Someone who acknowledges and runs a hostile model still runs
  it. Do not describe it as protection, and do not add a signature scheme whose key ships in the
  binary - that looks like a guarantee and is not one.

What the same review confirmed safe, so it is not re-litigated: every Python runner reads
`sys.stdin.buffer`; no user text reaches a command line (every spawn is `args(["-c", CONST])` or a
constant written to a temp file); all 21 SQL-building `format!` sites are constants, type-enforced
`&'static str`, allowlist-checked or numeric; `run_readonly_query`'s subquery wrap is a security
boundary and DuckDB additionally refuses data-modifying CTEs (`A CTE needs a SELECT`, measured);
export stems sanitise to alphanumeric + `-_`. **Rule 7's subprocess boundary isolates FAILURE, not
PRIVILEGE** - a crash in dlisio or Pillow fails only the import, but those subprocesses run with
full user rights.

## Provenance discipline (2026-07-31)

The repo is intended to be **licensed**, and its author runs consulting studies under
confidentiality agreements. Three rules follow, and they are enforced by tests, not goodwill.

**No client identifier in the tree.** No operator, block, field, project number, study name,
well ID or delivery path in source, tests, test data or comments. The real deliveries the
`#[ignore]`d integration tests need are found through **`SANDIBUMI_FIELD_FIXTURES`**
(`field_fixtures.rs`: `<root>/las/*.las`, `<root>/core/*.csv`) — the tests take whatever the
folder holds and **skip with a printed reason** when it is unset, so a fresh clone stays green.
Test wells are `SANDI-*`, matching `dataset for test/examples/`. Delivery *shapes* are still
documented (that is why the parser rules exist) — describe the shape, never name the delivery.

**No client-fitted number ships as a default.** A regional calibration is somebody's analytical
work product AND is silently wrong in another basin — normalized GR always looks plausible, so
the user gets no warning. `gr_normalize` is pinned by
`gr_normalize_reference_defaults_are_generic_not_a_field_calibration`, which also rejects a
non-integer reference on the grounds that a two-decimal endpoint is a regression result.
Real calibrations live outside the repo as local presets.

**Never strip an attribution while its asset still ships.** The study citation in `lrlc.rs`, the
tooltips naming which vendor tables seeded a default, the comments recording why a parser rule
exists — all are the record, and deleting one while shipping what it describes is concealment,
not a fix. Attribution comes out only when the asset comes out. The register is
`docs/IP_PROVENANCE.md` (§2.7 is the client tier); the sweep that produced it is
`docs/provenance_sweep_prompt.md`; findings with `file:line` and the lawyer packet are in the
gitignored `docs/commercial/`. **`THIRD-PARTY-LICENSES.md` is generated** — re-run
`node tools/gen-third-party-licenses.mjs` after any dependency change, never hand-edit.

## Text-import encoding (2026-07-30)

**Every** text import goes through `parsers::read_text_file` — never `read_to_string` or
`BufReader<File>`, both of which reject a whole file on one stray byte. `decode_text` honours a
BOM first (UTF-8, UTF-16LE/BE — Excel's "Unicode text" export is UTF-16, and decoding it as
cp1252 would silently yield NUL-riddled nonsense instead of an error), then tries UTF-8, then
falls back to **cp1252**, which cannot fail. Found by a real Duri core table: 330 KB of pure
ASCII except two `0x95` bullets opening a lithology description, refused with "stream did not
contain valid UTF-8" — 3,045 plugs lost to two characters in a comment field. Bytes are
interpreted, never rejected; the worst case is a mangled character in a description, not a lost
delivery. Tests: `parsers::encoding_tests` (plus `probe_real_duri_core`, `#[ignore]`d, which
runs against the real file on this machine).

## Startup: the window exists before the database does (2026-07-30)

`run()` builds the Tauri app on an **empty in-memory placeholder** connection; `setup()` spawns
`open_startup_project` on a background thread (the recovery ladder — project → temp recovery file
→ memory-only — lives there now). It publishes an `OpenOutcome` into `DbInit`
(`Mutex<Option<_>>` + `Condvar`); the async `await_project_open` command waits on it via
`spawn_blocking`. **The outcome is STORED, not just signalled** — a fast open publishes before the
frontend asks, so a pure signal hangs every quick launch (test:
`fast_open_published_before_the_wait`). **`main.ts` must await that gate before building any panel
or issuing any other command** — until it resolves the live connection is the placeholder and
every query truthfully returns nothing; that ordering IS the contract, there is no per-command
"not ready" check. `src/bootOverlay.ts` covers the wait (400 ms delay so fast opens don't flash,
elapsed clock, polls `boot_report`, hint after 20 s) and hands its drained notes back to `main.ts`
to record once the history's database is open. Long-running commands are `async` +
`tauri::async_runtime::spawn_blocking`; a **sync** `#[tauri::command]` runs on the main event-loop
thread and freezes the window (and cannot call `spawn_blocking` at all — not a Tokio worker; use
`std::thread`, as `run_workflow_chain` does).

## DuckDB WAL resilience

`tauri dev` restarts `sandibumi.exe` on every Rust source change; an unclean kill
mid-write can corrupt `project.duckdb.wal` badly enough that DuckDB's own replay
hits an internal assertion and the app panics on startup. `db::init_db_resilient`
(used in `lib.rs::run()`) catches this, moves the WAL aside as a timestamped
`.corrupt-backup-<unix-ts>` file (never deleted), and reopens from the last
checkpoint. If the app still won't launch, check for `.corrupt-backup-*` files in
`src-tauri/` — recovery already ran and is not the problem; look elsewhere.
**Never test-launch `npm run tauri dev` in a way that force-kills the process before
it exits on its own** (e.g. a background shell timeout) — that recreates the exact
corruption this code defends against.

## dockview-core gotchas (cost whole sessions — do not rediscover)

- Theme must be passed as a `theme: {name, className, gap, dndTabIndicator}` OBJECT;
  a bare `className` option silently falls back to the dark "abyss" theme.
- Drive `dock.layout(w, h)` from your own ResizeObserver — built-in auto-resize misses
  the initial layout and every group stays 100×100.
- **`dock.layout` takes the container's CONTENT box, not `clientWidth` / `clientHeight`.**
  `#dock-root` carries the window inset as padding and a client size includes padding, so the
  dock was laid out 20 px wider and 8 px taller than its own box: at a 1440 px window the shell
  ended at 1430 and the rightmost card at 1450, 10 px past the window with no inset. Every
  layout goes through `Workspace.layoutDock`; pinned by
  `the_dock_is_laid_out_in_its_content_box_and_from_one_place`.
- `initialWidth` on addPanel is unreliable pre-layout; call `panel.api.setSize()` after.
- **A pane that fits its content to its size fits again when the size changes** (2026-12-31).
  A pane is first laid out at a size it does not keep. The Field Map fitted its view to the
  wells ONCE, the first time its canvas had any width, and never again: opened beside other
  panes, a field's wells sat bunched in a corner until Fit was pressed. It now fits on every
  resize while the view is still the map's own, and stops as soon as the user pans or zooms
  (`mapPanel.ts` `mapRefitsOnResize`); Fit hands the view back. A fit that is guarded by
  "has it been done once" is the fault to look for in any other pane that scales to its size.
  Pinned from both sides by `the_field_map_fits_its_pane_until_the_user_moves_the_view`.
- **A name on the Field Map is left out where it would cover another name or another well's
  marker** (2026-12-31, `mapPanel.ts` `namesThatFit`). The wells of one pad carried a pile of
  names nobody could read, and a name lying across another well's marker reads as that well's.
  Every well keeps its marker; the pane's info line says how many names are hidden and to zoom
  in, which parts the wells and brings the names back. Wells inside the polygon and of the
  active group are placed first, so a selection is the last to lose its names. A name goes to
  the left of its marker where the right would run off the pane. Pinned from both sides by
  `a_field_map_name_is_left_out_where_it_would_cover_another_and_the_rest_are_drawn`.
- **The Field Map names a zone once** (2027-01-02, `mapPanel.ts` `zoneLabel`). The project
  stores a well's UTM zone as the file wrote it, and the shipped example file writes
  "UTM 50S", so an info line that always put "UTM" in front read "UTM UTM 50S". "UTM" is
  added only where the zone does not already say it. The stored text is not touched: a
  label is not a reason to rewrite what a file delivered. Pinned from both sides by
  `the_field_map_names_a_zone_once_whether_or_not_the_file_wrote_utm`.
- Inactive tabs are DETACHED from the DOM (instances survive; querySelector only sees
  the active tab's content).
- Any CSS `display` rule overrides the `hidden` attribute — always pair with
  `[hidden] { display: none }` (this bit us twice: ribbon panels, ribbon menus).
- **A rounded `overflow: hidden` group does NOT round its TOP corners.** dockview
  puts a `transform` on `.dv-tabs-container` to scroll the tab strip, and a
  COMPOSITED descendant (transform or will-change) is not clipped by an ancestor's
  border-radius — measured: a plain child and a scrolling child clip correctly, a
  transformed one leaks. So the tab strip painted square corners over every panel
  card. Fix is `clip-path` on `.dv-tabs-and-actions-container`, which is not subject
  to it. Keep it SCOPED to the strip: clip-path also makes an element a containing
  block for fixed/absolute descendants, so on the group it would trap any future
  `position: fixed` child (the menu trap above, again). Bottom corners need nothing —
  a `<canvas>`, WebGPU included, clips normally.
- **dockview writes `outline: none` as an INLINE style on every `.dv-groupview`**
  (they are `tabindex="-1"` and it suppresses the browser focus ring), and inline
  beats any selector however specific — so the active-group edge needs
  `!important`. The tell when it silently stops working: `outline-offset` keeps
  applying while the shorthand does not, because only the shorthand is set inline.
  A `box-shadow` ring would avoid `!important` but cannot be used — `.dv-view`,
  the group's parent, is `overflow: auto` and clips anything drawn outside the
  border box. `height`/`width`/`overflow` are inline on the group too.
- `group.api.moveTo({position})` with no target group auto-creates a grid group and
  moves the panels in (the ⇱ dock-back button); the old group and its header-actions
  renderer are disposed — don't hold element refs across it.

## Browser verification trick

Vite serves raw TS modules, so in a browser at the dev URL you can
`await import('/src/ui/anything.ts')` and drive real components with synthetic data —
no Tauri backend needed. In vite-only preview every `invoke` error
("Cannot read properties of undefined (reading 'invoke')") is benign.

## Environment notes

### Setting up a NEW machine (clone → running app)

`CONTRIBUTING.md` §1–2 is the canonical checklist. Summary:

1. **Rust** stable-msvc via rustup; **Node.js LTS**; **VS Build Tools** C++ workload
   (WebView2 runtime is preinstalled on Win 11).
2. `npm install` in the repo root. DuckDB is the `bundled` Cargo feature (compiles from
   source — the first `cargo build` is long; no system DuckDB needed).
3. **Python 3.10+ with `numpy`** for the equation engine (subprocess — see rule 7);
   `pip install dlisio` for DLIS import, `scikit-learn` for the ML suite, and optionally
   `xgboost`: with it the Gradient Boosting entry fits XGBoost itself, without it scikit-learn's
   histogram gradient boosting stands in and the run says so (measured on one field test the two
   score the same to the third decimal, so it is a choice of estimator, not of accuracy). If discovery
   fails, set `SANDIBUMI_PYTHON` to the interpreter path.
4. Try plain `npm run tauri dev` first — the vcvars 14.29 pin below is a
   reference-machine-specific workaround, only needed if the default MSVC toolset is
   broken.
5. `tools/chartdig` (chart digitizer) needs `npm i pdfjs-dist@4.10.38` **in that folder**
   and the chartbook PDF (`chartbook.pdf`, Schlumberger Log Interpretation Charts 2013 —
   copyrighted, NOT in the repo; point the `CHARTBOOK_PDF` environment variable at
   your own copy). Only needed to digitize NEW charts — the
   extracted data is already committed in `src/ui/chartOverlays.ts`.
6. Claude auto-memory is machine-local — everything durable lives in this file,
   `docs/`, `ROADMAP.md`, `REVIEW.md`, `AUDIT-*.md`. Trust the repo over memory.

### Reference machine (ARUNIKA / D:\XX. SandiBumi)

Rust, Node.js, and the MSVC linker are all installed and working — **but new shells may not pick up PATH updates from installers**. If `cargo`/`node`/`npm` report "not found," don't assume they're missing; verify with the full paths below before reinstalling anything:

- `cargo`/`rustc`/`rustup`: `C:\Users\ARUNIKA\.cargo\bin\`
- `node`/`npm`: `C:\Program Files\nodejs\`

Prepend both to `PATH` at the start of a shell session, e.g. (Git Bash):
```sh
export PATH="/c/Program Files/nodejs:$USERPROFILE/.cargo/bin:$PATH"
```

## Dev commands

**IMPORTANT: MSVC toolset 14.50 on the reference machine is broken (missing clui.dll).**
There, any command that compiles Rust must go through vcvars pinned to 14.29 (on a healthy
machine, plain `npm run tauri dev` is fine):

```
cmd.exe /c "call \"C:\Program Files\Microsoft Visual Studio\18\Community\VC\Auxiliary\Build\vcvars64.bat\" -vcvars_ver=14.29 && set PATH=C:\Program Files\nodejs;%USERPROFILE%\.cargo\bin;%PATH% && cd /d \"D:\XX. SandiBumi\" && npm run tauri dev"
```

```sh
npm install                   # install frontend deps (already done)
npm run tauri dev             # full desktop app (use the pinned command above)
npx tsc --noEmit              # fast frontend type check
cd src-tauri && cargo check   # fast Rust-only compile check - RUN IT INSIDE VCVARS TOO (see below)
npm run tauri build           # production bundle (size-optimized [profile.release])
powershell -ExecutionPolicy Bypass -File tools\check.ps1   # THE GREEN GATE: npm build + cargo test (vcvars-pinned), non-zero on first failure
```

**`cargo check` outside vcvars is not free — it costs the NEXT gate run.** This line used to read
"no vcvars needed", which is true of the Rust type check and false of what it leaves behind.
`libduckdb-sys` declares `cargo:rerun-if-env-changed=VCINSTALLDIR` (and `VSCMD_ARG_TGT_ARCH`), so a
check run from a plain shell has them UNSET, the build script's fingerprint changes, and cargo
invalidates it. The check itself finishes in seconds on cached artifacts and looks perfectly clean
— the damage is invisible until the next `tools\check.ps1`, which then recompiles the whole bundled
DuckDB C++ tree and, measured 2026-09-02, dies part way through with `fatal error C1060: compiler is
out of heap space` as the parallel `cl.exe` workers exhaust the compiler heap. It reads like a flaky
gate or a broken toolset and is neither. Wrap `cargo check` in the same vcvars command as
`cargo test`; if it has already happened, re-run the gate with `CARGO_BUILD_JOBS=2` so the rebuild
fits in heap. The tell in the log is `Compiling libduckdb-sys` appearing at all — a warm tree never
touches it.

Verify every change: `npx tsc --noEmit` + `cargo check` + a browser functional test — and
before a commit that claims "verified", `tools\check.ps1` is the one-command version of the
full bar (`-SkipRust`/`-SkipFrontend` for the inner loop only; green means the FULL gate).

**Never run `cargo fmt` on this tree, and never leave format-on-save enabled for Rust here.**
Measured 2026-08-21: it would rewrite **77,865 diff lines across 70 of the 73 source files** —
this repository has never conformed to rustfmt's default style, so one reformat buries `git blame`
for the whole codebase. There is deliberately no `rustfmt.toml`; its absence is the state, not an
oversight. The audit proposed `cargo fmt` as a one-command fix for 92 mangled sites and it was
rejected on that measurement. `source_hygiene_tests.rs` replaced it: it gates the one class that
mattered — punctuation stranded by a dropped line-continuation, in code and inside the messages an
operator reads — and holds no opinion about any other formatting question.

Two hard runtime rules (both learned the painful way):
- **Never force-kill `npm run tauri dev`** (task-kill, shell timeout) — an unclean kill
  mid-write corrupts the project DuckDB WAL (see "DuckDB WAL resilience" below).
- After browser verification against the vite dev server, **stop the server so port 1420
  is free** for the user's own `npm run tauri dev`.

## Delegating work to subagents

Split by **task shape, not task size**. **The ladder itself — the four tiers, the
announce-on-dispatch-and-again-on-return rule, and the lower-effort-before-downgrading-the-model
dial — lives in the machine-level `~\.claude\CLAUDE.md`. Read it there; it is deliberately not
restated here.** This repo had its own copy of that table and the two had already drifted into
disagreement about which tier a domain-aware-but-independently-checkable task belongs to, with both
reading as authoritative. One table, one home.

What is specific to THIS repo, and is the part that decides a tier here:

- **The cost driver is the verify loop, not tokens.** `cargo check` runs through vcvars and takes
  minutes, so a cheap-model edit that fails to compile twice costs more wall-clock than one correct
  expensive-model pass. Weigh a tier against that, never against a per-token rate.
- **The gate is `npx tsc --noEmit` + `cargo check`**, or `tools\check.ps1` for the full bar. A
  delegated edit is not done until the gate passes, and never on the subagent's own say-so.
- **What counts as silent wrongness here** — the files where a wrong answer compiles, plots and
  ships into a client report with no gate to catch it: `equations.rs`, `multimin.rs`/`sandimin.rs`,
  `ssc.rs`, `lrlc.rs`, `satheight.rs`, `thomeer.rs`, `hfu.rs`, `montecarlo.rs`, `distribution.rs`,
  `petrography.rs`, the chart overlays, the theme var contract, and dockview layout.
- **Mechanical and gated here** — renames, a Tauri command wrapper, docs, test scaffolding,
  TS/dockview plumbing, i18n dictionary entries. The compiler is the verifier, so a wrong answer is
  caught rather than shipped.
- **Never delegated regardless of size**: physics defaults, which must trace to `docs/` or a cited
  source per collaboration rule 6, and anything touching the DuckDB write discipline — the
  deliberately PK-less `computed_curves` contract.

## Collaboration protocol (Jauhar ↔ Claude)

Jauhar is a petrophysicist (Mahakam Delta, Indonesia) and a beginner programmer — explain
in petrophysics terms, not programming jargon. The working rhythm, on every machine:

1. Work the backlog (`ROADMAP.md`, currently §4b audit items + queued increments) in
   **increments**. Each increment: implement → verify (tsc + cargo test + browser) →
   add a `REVIEW.md` checklist entry → **branch → commit → push → open a PR** → send a
   completion report that leads with outcomes and proposes the next increment.
2. Jauhar replies **"go ahead"** to accept the proposal; anything else redirects.
3. He field-verifies against real well data via `REVIEW.md`: **`[x]` = accepted** (clicked
   through, works as described) / `[ ]` = not yet checked. If something is wrong he says so
   directly rather than marking it — it then gets fixed and logged in `ROADMAP.md` §4. Check
   for new `[x]` marks at session start. (The single legacy `[o]` at `REVIEW.md:4317` is the
   original mark style, superseded by `[x]`; do not read `[x]` as "wrong".)
4. **Git/GitHub**: the repo is private; credentials are Jauhar's own. Claude NEVER runs
   `gh auth login` or handles tokens/passwords — he authenticates himself, then Claude
   may create repos/push using his session. Commit messages: plain descriptive, avoid
   embedded double quotes (PowerShell 5.1 quoting).
5. **Every change goes through a PR** (Jauhar, 2026-08-06: *"yes, all changes through PR
   from now"*). No exceptions for docs, a one-line fix or a typo — a rule with a size
   threshold is a rule someone has to judge every time, and the small change nobody
   branched for is the one that lands unreviewed. Never `git push` to `master`.
   **Claude opens the PR and stops there.** Merging is Jauhar's, because a PR he did not
   look at is a commit with extra steps; he says "merge" (as on 2026-08-05) and only then
   does `gh pr merge` run. Prefer `--rebase` on a single-commit PR so history stays linear,
   `--merge` where the branch has its own arc worth keeping. Branch names are
   `fix/` `feat/` `chore/` `docs/` + a short slug. **Check `master` has not moved before
   branching** — the whole point of the PR is that GitHub answers "did this land on top of
   something else?" before a conflict does.
6. Physics defaults come from documented sources (the reference suite `.info` exports, his studies,
   the chartbook) — cite the source in a comment; when a method spec conflicts with
   code, the specs in `docs/` win.

## Project layout

- `src-tauri/` — Rust backend: DuckDB access, parsers, IPC commands, petrophysics engine.
- `src/` — TypeScript frontend: WebGPU log canvas renderer, Tauri IPC calls.
- `src-tauri/icons/` — app icon set + brand assets: `logo.png` (master), `logo-mark.svg`/`logo-mark.png` (square monogram), `logo-full.svg`/`logo-full.png` (full lockup). Frontend favicon/ribbon assets in `public/`.
- `docs/` — method math + solver specs (SSC/SSPW, LRLC RtC/IMTS, workflow standards, the reference suite/IP multimin extraction), the seven `record_*.md` build records indexed under **The build record** above (what each increment settled and why — read the one covering the code you are changing), plus six reusable prompts, boundaries kept sharp (the table in `stewardship_prompt.md` is authoritative): `maintenance_scaling_prompt.md` (one increment — expand / debug / maintain), `engineering_review_prompt.md` (whole-app behaviour sweeps F1–F5), `qc_audit_prompt_template.md` (one tool end-to-end), `stewardship_prompt.md` (whole-repo structure + onboarding), `product_definition_prompt.md` (what the product IS — PRD, target architecture, v1.0 gate; licensed-product posture), `guidebook_prompt.md` (the two-tier help system — in-app Help cards with equation + publication, and the offline HTML guidebook). Portable knowledge lives here, not in machine-local memory. Separate family, not in that table: the one-shot vendor-intelligence prompts (`sandibumi_maturation_prompt.md`, `techlog_ingest_prompt.md`, `sonar_ingest_adopt_prompt.md`). **`docs/FUTURE_PLAN.md` (2026-07-31) is the cross-product strategic layer above `ROADMAP.md`** — competitive scan vs Geolog/Techlog/IP, the three positioning axes, credibility floor, OSDU, and the tier sequencing across SandiBumi *and* SegaraBumi (`D:\XX. SegaraBumi`, P6 gate closed, its own PRD/ARCHITECTURE/SEGARA-CONTRACT). **`docs/plan_image_analysis.md` (2026-07-31) is the phase plan for core depth registration + plate digitizing** (ROADMAP C2 item 8) — read it before touching `images.rs`, `shift_core_depths` or anything that pairs a core sample with a log depth; its §4 lists the four decisions still open, of which only D1 (does he receive core gamma?) blocks the first increment.
- `tools/chartdig/` — chartbook vector digitizer (generates `src/ui/chartOverlays.ts`).
- `Prompt/` — original phase-by-phase spec (`Claude_Implementation_Guide.pdf`). Listed in `.gitignore`, but the PDF was **committed before that rule was added and is still tracked** — a gitignore entry never untracks a file that is already in. It DOES exist on a fresh clone. Untracking it is an open decision (provenance sweep 2026-07-31, finding 3).

---

_Made in SandiBumi._ © 2026 SandiBumi. All rights reserved.
