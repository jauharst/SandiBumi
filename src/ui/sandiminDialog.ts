import { buildLogSetPicker } from "./logSetPicker";
import {
  deleteDocument,
  getTrackData,
  listDocuments,
  listWells,
  listZones,
  saveDocument,
  sandiminDryClay,
  sandiminFluidCalc,
  sandiminFluidResponses,
  sandiminFluidFromPrecalc,
  sandiminLibrary,
  sandiminSwModels,
  runSandimin,
  type SmComponent,
  type SmCoreFit,
  type SmFluidProps,
  type SmFluidResponseCalc,
  type SandiminRequest,
  type SandiminResult,
  type SwModel,
  type WellSummary,
  type ZoneEntry,
} from "../ipc";
import { appState, bumpDataVersion } from "../state";
import { recordProcess } from "../processLog";
import { buildWellScope } from "./wellScope";
import { formRow, paneNote } from "./modal";
import {
  attachResizeRedraw,
  attachZoomPan,
  canvasFont,
  faciesColor,
  fitCanvasBackingStore,
  limitCounts,
  PlotCanvas,
  SAMPLE_BOX_TOP,
  type Viewport,
  type ViewportRef,
  pairByDepth,
} from "./plotCanvas";
import { requestRunCustody } from "./runCustody";
import { metresInStored, storedDepthLabel } from "../depthUnitPref";
import {
  PARAMS_DOC_TYPE,
  PLAN_DOC_TYPE,
  parseParams,
  parsePlan,
  planRuns,
  requestFor,
  type SandiminParams,
  type ZonePlan,
} from "./sandiminParams";

/** Generalized Multimin dialog — commercial mineral-solver style.
 *
 *  - 28-component library (minerals, clays with CEC, zone-typed fluids: Sxo = flushed,
 *    Sw = unflushed) with editable endpoints and per-component max-volume bounds.
 *  - 16 input logs + user-defined inputs, each with a curve mnemonic and uncertainty σ
 *    (weight = 1/σ²). CT/CXO take a RESISTIVITY curve; the backend converts it to
 *    conductivity and builds the dual-water linear row Ct^(1/w) = Σ v·C^(1/w).
 *  - Constraints are automatic (program constraints): hard unity over
 *    minerals + unflushed fluids, POROSITY (ΣX = ΣU), BNDWAT (bound water tied to clay
 *    CEC), the mud rule (Sxo ≥ Sw for WBM, Sxo ≤ Sw for OBM), and hard box bounds per component.
 *
 *  - Wet→dry clay converter (xlsx workflow): wet-clay picks + dry density →
 *    dry endpoints + CEC equivalent so BNDWAT solves v_bw = φ_clay/(1−φ_clay)·v_dryclay.
 *  - Fluid autofill: zone-averaged FTEMP_F / RMF from the precalc module's curves.
 *
 *  Physics defaults are single-sourced in Rust (`sandimin_library`); this dialog edits
 *  a working copy. Spec: docs/multimin_ref_spec.md + docs/multimin_ip_spec.md. */

interface ToolRow {
  key: string;
  label: string;
  curve: string;
  sigma: number;
  on: boolean;
  cond?: boolean;
  custom?: boolean;
}

const BASE_TOOLS: ToolRow[] = [
  { key: "RHOB", label: "Formation Density", curve: "RHOB", sigma: 0.0264, on: true },
  { key: "NPHI", label: "Neutron", curve: "NPHI", sigma: 0.014, on: true },
  { key: "DT", label: "Sonic Transit Time", curve: "DT", sigma: 1.951, on: true },
  { key: "GR", label: "Total Gamma Ray", curve: "GR", sigma: 6, on: true },
  { key: "PEF", label: "Photoelectric (PEF)", curve: "PEF", sigma: 0.3, on: false },
  { key: "U", label: "Photoelectric (U)", curve: "U", sigma: 0.32, on: false },
  { key: "THOR", label: "Spectral Thorium", curve: "THOR", sigma: 0.5, on: false },
  { key: "POTA", label: "Spectral Potassium", curve: "POTA", sigma: 0.2, on: false },
  { key: "URAN", label: "Spectral Uranium", curve: "URAN", sigma: 1.0, on: false },
  { key: "VP", label: "Compressional Velocity", curve: "VP", sigma: 0.11, on: false },
  { key: "VS", label: "Shear Velocity", curve: "VS", sigma: 0.11, on: false },
  { key: "CT", label: "Unflushed Conductivity (from RT)", curve: "RES_DEEP", sigma: 0, on: true, cond: true },
  { key: "CXO", label: "Flushed Conductivity (from RXO)", curve: "RXO", sigma: 0, on: false, cond: true },
  { key: "EPT", label: "EM Propagation (TPL)", curve: "TPL", sigma: 0.6, on: false },
  { key: "EATT", label: "EM Attenuation", curve: "EATT", sigma: 50, on: false },
  { key: "SIGMA", label: "Thermal Neutron Sigma", curve: "SIGM", sigma: 1.1, on: false },
];

const DEFAULT_COMPONENTS = ["Quartz", "Illite", "Water Sxo", "Water Sw"];

/** Model presets (playbook #2c): named GROUPINGS of existing library components — no endpoint
 *  values of their own, so picking one never changes reviewed numbers. Each lists the components
 *  to include; endpoints stay whatever the library/overrides hold. */
const MODEL_PRESETS: { id: string; label: string; components: string[]; note: string }[] = [
  {
    id: "clastic",
    label: "Clastic (quartz–clay–water)",
    components: ["Quartz", "Illite", "Kaolinite", "Water Sxo", "Water Sw", "BoundWater"],
    note: "The delta bread-and-butter: quartz + illite/kaolinite with bound water. Tools: RHOB + NPHI + GR (add DT/CT as available).",
  },
  {
    id: "ssc",
    label: "SSC-style (sand–silt–clay)",
    components: ["Quartz", "Orthoclase", "Clay", "Water Sxo", "Water Sw", "BoundWater"],
    note: "Mirrors the SSC sand/silt/clay split: quartz (sand), feldspar (the silt-fraction marker), generic clay. Compare VOL_* against the SSC module's VSAND/VSILT/VCLAY.",
  },
  {
    id: "carbonate",
    label: "Carbonate (calcite–dolomite–anhydrite)",
    components: ["Calcite", "Dolomite", "Anhydrite", "Water Sxo", "Water Sw"],
    note: "Carbonate stringers: calcite + dolomite with anhydrite as the evaporite end. PEF/U strongly recommended among the tools.",
  },
  {
    id: "organic",
    label: "Organic / coal (feeds unconventional)",
    components: ["Quartz", "Illite", "Coal", "Kerogen", "Water Sxo", "Water Sw", "BoundWater"],
    note: "Organic-rich intervals: coal + kerogen against a quartz-illite background. VOL_KEROGEN feeds the unconventional TOC workflow.",
  },
];

const KIND_LABEL: Record<string, string> = { mineral: "Minerals", clay: "Clays", fluid: "Fluids" };

function numInput(value: number, width = 64, step = "any"): HTMLInputElement {
  const inp = document.createElement("input");
  inp.type = "number";
  inp.step = step;
  inp.value = String(value);
  inp.style.width = `${width}px`;
  return inp;
}

/** A shrinkable + scrollable setup group: a clickable head (with a live count badge) toggles
 *  the body open/closed; long lists cap their height and scroll. Used for the mineral kind
 *  groups and the log-input list so the setup tabs never grow into one endless column. */
function collapsibleGroup(
  title: string,
  opts: { open?: boolean; scroll?: boolean; grid?: boolean } = {},
): { root: HTMLElement; body: HTMLElement; count: HTMLElement } {
  const root = document.createElement("div");
  root.className = "sm-collapse";
  const head = document.createElement("button");
  head.type = "button";
  head.className = "sm-collapse-head";
  const chevron = document.createElement("span");
  chevron.className = "sm-collapse-chevron";
  chevron.textContent = "▾";
  const label = document.createElement("span");
  label.textContent = title;
  const count = document.createElement("span");
  count.className = "sm-collapse-count";
  head.append(chevron, label, count);
  const body = document.createElement("div");
  // grid → multi-column wrap grid (mineral/clay/fluid lists); scroll → capped height with scroll.
  const cls = ["sm-collapse-body"];
  if (opts.scroll) cls.push("sm-collapse-scroll");
  if (opts.grid) cls.push("sm-comp-grid");
  body.className = cls.join(" ");
  const setOpen = (o: boolean): void => {
    body.style.display = o ? "" : "none";
    root.classList.toggle("collapsed", !o);
  };
  setOpen(opts.open ?? true);
  head.addEventListener("click", () => setOpen(body.style.display === "none"));
  root.append(head, body);
  return { root, body, count };
}

/** Hosted as a dock pane (workspace component "multimin"), not a popup. */
export async function buildSandiminContent(
  setStatus: (text: string) => void,
): Promise<{ el: HTMLElement; dispose: () => void }> {
  const [wells, library, swModels] = await Promise.all([
    listWells({ kind: "all" }).catch(() => [] as WellSummary[]),
    sandiminLibrary().catch(() => [] as SmComponent[]),
    sandiminSwModels().catch(() => []),
  ]);
  if (library.length === 0 || swModels.length === 0) {
    setStatus("SandiMin library or saturation-equation catalog unavailable (backend not reachable)");
    const msg = document.createElement("div");
    msg.className = "logview-message";
    msg.textContent = "SandiMin library or saturation-equation catalog unavailable — backend not reachable.";
    return { el: msg, dispose: () => {} };
  }
  // Scope selector resolves the run's wells live (group / ★ pinned / selection / all); `wells`
  // is still fetched (unfiltered) for the result-table name lookup and the autofill fallback.
  const scope = await buildWellScope();
  let selectedWell = appState.selectedWell.get();

  // --- Working state --------------------------------------------------------
  const overrides = new Map<string, Map<string, number>>();
  const cecMap = new Map<string, number>();
  const wcpMap = new Map<string, number>();
  const maxMap = new Map<string, number>();
  const minMap = new Map<string, number>();
  for (const c of library) {
    overrides.set(c.name, new Map(Object.entries(c.endpoints)));
    cecMap.set(c.name, c.cec);
    wcpMap.set(c.name, c.wet_clay_porosity);
    maxMap.set(c.name, c.max_vol);
  }
  const included = new Set<string>(DEFAULT_COMPONENTS.filter((n) => overrides.has(n)));
  const tools: ToolRow[] = BASE_TOOLS.map((t) => ({ ...t }));

  const content = document.createElement("div");
  content.className = "mc-dialog sm-dialog";

  // Tabbed setup so the pane isn't one long scroll: Minerals (selection + endpoint matrix),
  // Log inputs, Fluid, Clay. The run controls + results sit in a persistent footer BELOW the
  // tabs, so you configure across tabs and run from anywhere without losing your place.
  const tabBar = document.createElement("div");
  tabBar.className = "sm-tabs";
  const tabBody = document.createElement("div");
  tabBody.className = "sm-tab-body";
  content.appendChild(tabBar);
  content.appendChild(tabBody);

  const panels = new Map<string, HTMLElement>();
  const tabBtns = new Map<string, HTMLButtonElement>();
  function addTab(id: string, label: string): HTMLElement {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "sm-tab";
    btn.textContent = label;
    btn.addEventListener("click", () => showTab(id));
    tabBar.appendChild(btn);
    tabBtns.set(id, btn);
    const panel = document.createElement("div");
    panel.className = "sm-tab-panel";
    tabBody.appendChild(panel);
    panels.set(id, panel);
    return panel;
  }
  function showTab(id: string): void {
    for (const [k, p] of panels) p.style.display = k === id ? "" : "none";
    for (const [k, b] of tabBtns) b.classList.toggle("active", k === id);
  }
  // Log inputs first (Jauhar field review): you pick the curves before the mineral model.
  const logsPanel = addTab("logs", "Log inputs");
  const mineralsPanel = addTab("minerals", "Minerals");
  const fluidPanel = addTab("fluid", "Fluid");
  const clayPanel = addTab("clay", "Clay");
  const constraintsPanel = addTab("constraints", "Constraints");
  const zonesPanel = addTab("zones", "Zones");

  // --- Components box (grouped) --------------------------------------------
  const compBox = document.createElement("div");
  // Plain container: the preset row sits at the top, then each mineral KIND becomes its own
  // shrinkable + scrollable group (sm-collapse) so the tab opens compact instead of one long list.
  const compChecks = new Map<string, HTMLInputElement>();
  const groupCounts: { kind: string; el: HTMLElement }[] = [];

  // Model presets: replace the included set with a named grouping (existing components only —
  // endpoints/overrides are untouched, so a preset never changes reviewed numbers).
  const presetRow = document.createElement("div");
  presetRow.className = "sm-tool-row";
  const presetLab = document.createElement("span");
  presetLab.textContent = "Preset";
  const presetSel = document.createElement("select");
  const presetNone = document.createElement("option");
  presetNone.value = "";
  presetNone.textContent = "— custom —";
  presetSel.appendChild(presetNone);
  for (const p of MODEL_PRESETS) {
    const o = document.createElement("option");
    o.value = p.id;
    o.textContent = p.label;
    o.title = p.note;
    presetSel.appendChild(o);
  }
  const presetNote = document.createElement("div");
  presetNote.className = "sm-hint";
  presetNote.style.display = "none";
  presetSel.addEventListener("change", () => {
    const p = MODEL_PRESETS.find((x) => x.id === presetSel.value);
    if (!p) {
      presetNote.style.display = "none";
      return;
    }
    included.clear();
    for (const name of p.components) {
      if (overrides.has(name)) included.add(name);
    }
    for (const [name, cb] of compChecks) cb.checked = included.has(name);
    presetNote.textContent = p.note;
    presetNote.style.display = "";
    renderTable();
  });
  presetRow.appendChild(presetLab);
  presetRow.appendChild(presetSel);
  compBox.appendChild(presetRow);
  compBox.appendChild(presetNote);
  for (const kind of ["mineral", "clay", "fluid"]) {
    const members = library.filter((c) => c.kind === kind);
    if (members.length === 0) continue;
    // Minerals open by default; clays/fluids start collapsed so the tab opens compact. Multi-column
    // grid so the lists wrap to pane width (scroll both ways) instead of one endless column.
    const grp = collapsibleGroup(KIND_LABEL[kind], { open: kind === "mineral", scroll: true, grid: true });
    for (const c of members) {
      const row = document.createElement("label");
      row.className = "sm-comp-row";
      const cb = document.createElement("input");
      cb.type = "checkbox";
      cb.checked = included.has(c.name);
      cb.addEventListener("change", () => {
        if (cb.checked) included.add(c.name);
        else included.delete(c.name);
        // A manual tweak leaves preset territory — reflect that in the selector.
        presetSel.value = "";
        presetNote.style.display = "none";
        renderTable();
      });
      compChecks.set(c.name, cb);
      row.appendChild(cb);
      const span = document.createElement("span");
      span.textContent = c.name;
      row.appendChild(span);
      if (c.kind === "fluid" && c.zone) {
        const badge = document.createElement("span");
        badge.className = "sm-badge";
        badge.textContent = c.zone === "X" ? "flushed" : "unflushed";
        row.appendChild(badge);
      }
      grp.body.appendChild(row);
    }
    groupCounts.push({ kind, el: grp.count });
    compBox.appendChild(grp.root);
  }
  mineralsPanel.appendChild(compBox);

  // Live "selected/total" badge on each group head, refreshed whenever the selection changes
  // (checkbox toggle, preset, dry-clay apply — all route through renderTable).
  function updateGroupCounts(): void {
    for (const g of groupCounts) {
      const total = library.filter((c) => c.kind === g.kind).length;
      const sel = library.filter((c) => c.kind === g.kind && included.has(c.name)).length;
      g.el.textContent = `${sel}/${total}`;
    }
  }

  // --- Tools box (shrinkable + scrollable) ----------------------------------
  const toolsCol = document.createElement("div");
  const toolsGroup = collapsibleGroup("Log inputs", { open: true, scroll: true });
  const toolsBox = document.createElement("div");
  toolsBox.className = "sm-tools";
  toolsGroup.body.appendChild(toolsBox);
  toolsCol.appendChild(toolsGroup.root);

  function updateToolsCount(): void {
    const active = tools.filter((t) => t.on).length;
    toolsGroup.count.textContent = `${active}/${tools.length} on`;
  }

  function renderToolRow(t: ToolRow): void {
    const row = document.createElement("div");
    row.className = "sm-tool-row";
    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.checked = t.on;
    cb.addEventListener("change", () => {
      t.on = cb.checked;
      updateFluidVisibility();
      updateToolsCount();
      renderTable();
    });
    row.appendChild(cb);
    const lab = document.createElement("span");
    lab.className = "sm-tool-key";
    lab.textContent = t.label;
    lab.title = `${t.label} — ${t.key}`;
    row.appendChild(lab);
    const curve = document.createElement("input");
    curve.className = "sm-tool-curve";
    curve.value = t.curve;
    curve.addEventListener("input", () => (t.curve = curve.value.trim()));
    row.appendChild(curve);
    const sig = document.createElement("input");
    sig.className = "sm-tool-sigma";
    sig.type = "number";
    sig.step = "any";
    if (t.cond && t.sigma <= 0) {
      sig.placeholder = "auto";
    } else {
      sig.value = String(t.sigma);
    }
    sig.title = t.cond ? "Uncertainty (blank = auto: 0.03·C^(1/w))" : "Uncertainty σ (weight = 1/σ²)";
    sig.addEventListener("input", () => (t.sigma = sig.value.trim() === "" ? 0 : Number(sig.value)));
    row.appendChild(sig);
    toolsBox.appendChild(row);
  }
  for (const t of tools) renderToolRow(t);
  updateToolsCount();

  const addCustom = document.createElement("button");
  addCustom.type = "button";
  addCustom.className = "sm-add-custom";
  addCustom.textContent = "+ Add user-defined input";
  addCustom.addEventListener("click", () => {
    const name = prompt("Name of the user-defined input log (e.g. TOC, MQUA):", "USR1");
    if (!name) return;
    const key = name.trim().toUpperCase().replace(/[^A-Z0-9]/g, "_");
    if (!key || tools.some((t) => t.key === key)) return;
    const t: ToolRow = { key, label: name.trim(), curve: key, sigma: 0.015, on: true, custom: true };
    tools.push(t);
    for (const m of overrides.values()) m.set(key, 0);
    renderToolRow(t);
    updateToolsCount();
    renderTable();
  });
  toolsCol.appendChild(addCustom);
  logsPanel.appendChild(toolsCol);

  // --- Fluid properties (needed for CT/CXO) ---------------------------------
  const fluidBox = document.createElement("div");
  fluidBox.className = "sm-fluid";
  const fluidHead = document.createElement("div");
  fluidHead.className = "sm-group-head";
  fluidHead.textContent = "Fluid properties (CT/CXO — resistivity → conductivity)";
  fluidBox.appendChild(fluidHead);

  // Sw equation: how the deep resistivity becomes water saturation. Linear dual-water (default) is
  // the in-inversion mixing law; Indonesia/Simandoux are post-solve shaly-sand forms.
  const swRow = document.createElement("div");
  swRow.className = "sm-tool-row";
  const swLab = document.createElement("span");
  swLab.textContent = "Sw equation";
  swLab.title = "How the deep resistivity (CT) is turned into water saturation";
  const swModelSel = document.createElement("select");
  for (const { id, label } of swModels) {
    const o = document.createElement("option");
    o.value = id;
    o.textContent = label;
    swModelSel.appendChild(o);
  }
  swRow.appendChild(swLab);
  swRow.appendChild(swModelSel);
  fluidBox.appendChild(swRow);
  // Wet-shale extras. Rsh: Indonesia/Simandoux/Juhász. Archie a: Indonesia/Simandoux. φ_sh (wet-clay
  // porosity): Juhász only. Each cell is shown/hidden per model in syncSwModel.
  const swExtra = document.createElement("div");
  swExtra.className = "sm-fluid-grid";
  const rshInp = numInput(4.0);
  const archieAInp = numInput(1.0);
  const indonesiaKSel = document.createElement("select");
  for (const [value, label] of [
    ["0", "0 — SIMPLE"],
    ["1", "1 — FULL (default)"],
    ["2", "2 — TAR_SAND / Woodhouse"],
  ]) {
    const option = document.createElement("option");
    option.value = value;
    option.textContent = label;
    indonesiaKSel.appendChild(option);
  }
  indonesiaKSel.value = "1";
  const simandouxCInp = numInput(1.0);
  simandouxCInp.min = "1";
  simandouxCInp.max = "2";
  const phitShInp = numInput(0.1);
  const wsBInp = numInput(0);
  const mkExtraCell = (lab: string, inp: HTMLInputElement | HTMLSelectElement): HTMLLabelElement => {
    const cell = document.createElement("label");
    cell.className = "sm-fluid-cell";
    const sp = document.createElement("span");
    sp.textContent = lab;
    cell.appendChild(sp);
    inp.style.width = "";
    cell.appendChild(inp);
    swExtra.appendChild(cell);
    return cell;
  };
  const rshCell = mkExtraCell("Rsh (ohmm)", rshInp);
  const archieACell = mkExtraCell("Archie a", archieAInp);
  const indonesiaKCell = mkExtraCell("Indonesia k preset", indonesiaKSel);
  const simandouxCCell = mkExtraCell("Modified-SLB C (1–2)", simandouxCInp);
  const phitShCell = mkExtraCell("Wet-clay φ (φ_sh)", phitShInp);
  const wsBCell = mkExtraCell("B override (0=auto)", wsBInp);
  fluidBox.appendChild(swExtra);
  const swNote = document.createElement("div");
  swNote.className = "sm-hint pane-note";
  fluidBox.appendChild(swNote);
  function syncSwModel(): void {
    const val = swModelSel.value;
    // Wet-shale inputs by model. Indonesia and both typed Simandoux equations read Rsh + Archie a;
    // Juhász reads Rsh + φ_sh. Only the modified-SLB equation reads C.
    const indonesia = val === "indonesia";
    const bardonPied = val === "simandoux_bardon_pied";
    const modifiedSlb = val === "simandoux_modified_slb";
    const shalySand = indonesia || bardonPied || modifiedSlb;
    const juhasz = val === "juhasz";
    const waxman = val === "waxman_smits";
    // Every model except linear dual-water shows a note.
    const post = val !== "linear_dw";
    rshCell.style.display = shalySand || juhasz ? "" : "none";
    archieACell.style.display = shalySand ? "" : "none";
    indonesiaKCell.style.display = indonesia ? "" : "none";
    simandouxCCell.style.display = modifiedSlb ? "" : "none";
    phitShCell.style.display = juhasz ? "" : "none";
    wsBCell.style.display = waxman ? "" : "none";
    swExtra.style.display = shalySand || juhasz || waxman ? "" : "none";
    swNote.style.display = post ? "" : "none";
    if (waxman) {
      swNote.textContent =
        "Post-solve, Waxman-Smits (1968): Sw solves Ct = φt^m·(Cw·Swt^n + B·Qv·Swt^(n−1)). Qv comes from " +
        "the solved clay volumes (Σ v_clay·CEC·ρ / φt, meq/mL) and B from the Juhász B(T,Rw) fit unless you " +
        "enter a core-measured B override (the fit overshoots above ~120 °C). Uses your m/n as m*/n*. Needs a " +
        "CT tool + a U-zone hydrocarbon component; clay CEC drives Qv. PHIE/PHIT stay exactly as solved.";
    } else if (val === "juhasz") {
      swNote.textContent =
        "Post-solve, normalized Waxman-Smits (Juhász): the excess clay conductivity is read from the shale " +
        "point — Cwsh = 1/(Rsh·φ_sh^m) weighted by the normalized Qv (Vsh·φ_sh/φt) — instead of a " +
        "temperature-form Cwb, so it uses your wet-shale parameters directly. Needs a CT tool + a U-zone " +
        "hydrocarbon component; set Rsh from a shale pick and φ_sh (wet-clay porosity). PHIE/PHIT stay as solved.";
    } else if (val === "dual_water_nonlinear") {
      swNote.textContent =
        "Solved inside the inversion: the dual-water equation Ct = φt^m·Swt^n/a·[Cw + (Swb/Swt)·(Cbw − Cw)] " +
        "is fitted together with the other logs, honouring m and n separately (not folded into w), so the " +
        "volumes and the rebuilt resistivity follow it. A water-only model runs. The water/hydrocarbon " +
        "split is the inversion's own, inside every Max; nothing is recomputed from the resistivity " +
        "afterwards. Needs a CT tool; the bound-water conductivity comes from formation temperature " +
        "unless you type one.";
    } else if (val === "archie_total") {
      swNote.textContent =
        "Solved inside the inversion: Ct = φt^m·Swt^n·Cw/a on total porosity, fitted together with the " +
        "other logs. Every water counts in Swt and all of it, bound water included, conducts as formation " +
        "water; there is no shale term, so on shaly sand it reads optimistically high (the baseline the " +
        "shaly-sand forms correct). A water-only model runs. The water/hydrocarbon split is the " +
        "inversion's own, inside every Max. Needs a CT tool. A special fluid read by CXO is refused.";
    } else if (indonesia) {
      swNote.textContent =
        "Post-solve indonesia: 1/√Rt = [Vsh^(1−k·Vsh/2)/√Rsh + √(φe^m/(a·Rw))]·Sw^(n/2). " +
        "The cited k presets are SIMPLE=0, FULL=1, and TAR_SAND/Woodhouse=2. Needs CT, effective porosity, " +
        "VSH, and a U-zone hydrocarbon component; set Rsh from a shale pick.";
    } else if (bardonPied) {
      swNote.textContent =
        "Post-solve simandoux_bardon_pied: 1/Rt = φe^m·Sw^n/(a·Rw) + Vsh·Sw/Rsh. " +
        "This is Geolog MODIFIED and IP's plain Simandoux, but the recorded method is the equation id. " +
        "Needs CT, effective porosity, VSH, and a U-zone hydrocarbon component.";
    } else if (modifiedSlb) {
      swNote.textContent =
        "Post-solve simandoux_modified_slb: 1/Rt = φe^m·Sw^n/[a·Rw·(1−Vsh)] + Vsh^C·Sw/Rsh. " +
        "This is Geolog SCHLUM and IP/Techlog Modified Simandoux; C is cited as 1–2 with default 1. " +
        "Needs CT, effective porosity, VSH, and a U-zone hydrocarbon component.";
    }
  }
  swModelSel.addEventListener("change", syncSwModel);
  syncSwModel();

  const fluidGrid = document.createElement("div");
  fluidGrid.className = "sm-fluid-grid";
  fluidBox.appendChild(fluidGrid);

  const rwInp = numInput(0.43);
  const rwTInp = numInput(77);
  const rmfInp = numInput(0.1);
  const rmfTInp = numInput(62);
  const ftInp = numInput(148);
  // Optional per-depth formation-temperature curve. Blank = use the fixed °F above; a name (e.g.
  // FTEMP_F from Prep) recomputes the T-dependent fluid quantities per sample.
  const ftempCurveInp = document.createElement("input");
  ftempCurveInp.type = "text";
  ftempCurveInp.placeholder = "fixed";
  ftempCurveInp.style.width = "96px";
  ftempCurveInp.title =
    "Per-depth formation temperature curve name — blank uses the fixed temperature. The curve is read in " +
    "its declared unit (degF or degC); a curve with another unit, or none, is refused. When set, " +
    "Cw/Cmf/Cbw, the auto CT/CXO σ, the clay bound-water tie and the Waxman-Smits B are recomputed at " +
    "each sample's temperature. A missing or below-freezing sample falls back to the fixed value.";
  const mInp = numInput(2, 52);
  const nInp = numInput(2, 52);
  const mudSel = document.createElement("select");
  for (const v of ["WATER", "OIL"]) {
    const o = document.createElement("option");
    o.value = v;
    o.textContent = v === "WATER" ? "Water-based mud" : "Oil-based mud";
    mudSel.appendChild(o);
  }
  mudSel.title =
    "Oil-based mud: no water filtrate invades, so the water in the flushed zone is the formation " +
    "water. Its conductivity, its salinity and the auto CXO σ then come from Rw, and Rmf and the " +
    "filtrate salinity are not used. Where there is no Rxo tool, give the CXO input the deep " +
    "resistivity curve. The mud rule on the Constraints tab also reverses.";
  // DEC-095. A measured salinity is a water analysis; the fallback back-calculates it from Rw with
  // the Bateman-Konen inverse, which assumes the dissolved solids are pure NaCl. In fresh-to-brackish
  // water - exactly where the diffuse-layer expansion bites - bicarbonate and sulphate make the two
  // disagree, so a measurement must be enterable and must win. Blank stays blank: it reaches the
  // backend as an ABSENT field, the archie_a idiom, not as a zero.
  const salWInp = numInput(0, 80);
  salWInp.value = "";
  salWInp.placeholder = "from Rw";
  salWInp.title =
    "Formation-water NaCl-equivalent salinity in ppm, from a water analysis. Blank derives it from " +
    "Rw through the Bateman-Konen inverse, which assumes pure NaCl.";
  const salMfInp = numInput(0, 80);
  salMfInp.value = "";
  salMfInp.placeholder = "from Rmf";
  salMfInp.title =
    "Mud-filtrate NaCl-equivalent salinity in ppm. Blank derives it from Rmf. Read only on " +
    "water-based mud - an oil mud's flushed zone takes the formation water's expansion factor.";
  // A typed bound-water conductivity. Blank stays blank and reaches the backend ABSENT, so the
  // theory value is computed exactly as before; a typed value wins over it.
  const cwbInp = numInput(0, 72);
  cwbInp.value = "";
  cwbInp.placeholder = "computed";
  cwbInp.title =
    "Clay-bound-water conductivity of the unflushed zone, in mho/m, when you have picked it on the " +
    "shale. Blank computes it from formation temperature, 0.0007 (T+8.5)(T+298) with T in degC, " +
    "which is the theory value for a clean sodium clay. A value picked on the shale is often well " +
    "below that, and the theory value then explains the same resistivity with less clay.";
  const cwbTInp = numInput(0, 64);
  cwbTInp.value = "";
  cwbTInp.placeholder = "formation";
  cwbTInp.title =
    "Temperature the typed Cwb belongs to, in degF. Blank means the formation temperature. At any " +
    "other depth temperature the typed value moves the way the theory value does.";
  const alphaMaxInp = numInput(5, 64);
  alphaMaxInp.min = "1";
  alphaMaxInp.title =
    "Ceiling on the dual-water diffuse-layer expansion α = sqrt(20455/salinity). The reference " +
    "spec's form has NO ceiling; 5.0 is SandiBumi's own and binds below 818 ppm. For scale, IP 2025 " +
    "caps the same quantity - bound water against the clay's own porosity - at the equivalent of 1.5, " +
    "which would bind below 9,091 ppm. The run says so whenever this ceiling holds α down.";

  const fluidFields: [string, HTMLElement][] = [
    ["Rw sample (ohmm)", rwInp],
    ["@ temp (°F)", rwTInp],
    ["Rmf sample (ohmm)", rmfInp],
    ["@ temp (°F)", rmfTInp],
    ["Formation temp (°F)", ftInp],
    ["FTEMP curve (opt)", ftempCurveInp],
    ["m", mInp],
    ["n", nInp],
    ["Mud", mudSel],
    ["Water salinity (ppm)", salWInp],
    ["Filtrate salinity (ppm)", salMfInp],
    ["α ceiling", alphaMaxInp],
    ["Cwb (mho/m)", cwbInp],
    ["Cwb temp (°F)", cwbTInp],
  ];
  for (const [lab, inp] of fluidFields) {
    const cell = document.createElement("label");
    cell.className = "sm-fluid-cell";
    const sp = document.createElement("span");
    sp.textContent = lab;
    cell.appendChild(sp);
    inp.style.width = "";
    cell.appendChild(inp);
    fluidGrid.appendChild(cell);
  }
  const fluidPreview = document.createElement("div");
  fluidPreview.className = "sm-fluid-preview";
  fluidBox.appendChild(fluidPreview);

  // --- Computed fluid responses ---------------------------------------------------------------
  // Off by default: a run then reads the typed fluid endpoints exactly as it always did. On, the
  // density, neutron and U endpoints of every fluid those logs read are computed at each depth.
  // None of the four inputs has a default - a pressure or a gravity the pane made up would compute
  // and plot like a real one - so they start blank and a blank one is refused by name.
  const respCb = document.createElement("input");
  respCb.type = "checkbox";
  const respToggle = document.createElement("label");
  respToggle.className = "sm-resp-toggle";
  respToggle.title =
    "Compute what the density, neutron and U logs read in water, oil and gas at each depth, from " +
    "formation temperature, pressure, water salinity, oil gravity and gas gravity. The typed " +
    "RHOB, NPHI and U endpoints of those fluids are then not used. Under oil-based mud the " +
    "flushed-zone water is the formation water; under water-based mud it is the filtrate.";
  respToggle.appendChild(respCb);
  respToggle.appendChild(document.createTextNode(" Compute fluid responses"));
  fluidBox.appendChild(respToggle);

  const blankNum = (width: number, placeholder: string, title: string): HTMLInputElement => {
    const inp = numInput(0, width);
    inp.value = "";
    inp.placeholder = placeholder;
    inp.title = title;
    return inp;
  };
  const pressInp = blankNum(72, "required", "Formation pressure in psi absolute. Used at every depth unless a pressure curve is named.");
  const pressCurveInp = document.createElement("input");
  pressCurveInp.type = "text";
  pressCurveInp.placeholder = "fixed";
  pressCurveInp.style.width = "96px";
  pressCurveInp.title =
    "Per-depth formation pressure curve name - blank uses the fixed pressure. The curve is read in " +
    "its declared unit (psi, kPa, MPa or bar); a curve with another unit, or none, is refused. A " +
    "depth with no value falls back to the fixed pressure.";
  const apiInp = blankNum(64, "if oil", "Stock-tank oil gravity in degrees API. Needed when the model has an oil in the flushed zone.");
  const gasSgInp = blankNum(64, "if oil/gas", "Gas gravity relative to air, at a 100 psig separator. Needed when the model has an oil or a gas in the flushed zone.");
  const respGrid = document.createElement("div");
  respGrid.className = "sm-fluid-grid";
  const respFields: [string, HTMLInputElement][] = [
    ["Formation pressure (psi)", pressInp],
    ["Pressure curve (opt)", pressCurveInp],
    ["Oil gravity (degAPI)", apiInp],
    ["Gas gravity (air = 1)", gasSgInp],
  ];
  for (const [lab, inp] of respFields) {
    const cell = document.createElement("label");
    cell.className = "sm-fluid-cell";
    const sp = document.createElement("span");
    sp.textContent = lab;
    cell.appendChild(sp);
    inp.style.width = "";
    cell.appendChild(inp);
    respGrid.appendChild(cell);
  }
  fluidBox.appendChild(respGrid);
  const respPreview = document.createElement("div");
  respPreview.className = "sm-fluid-preview";
  fluidBox.appendChild(respPreview);

  // --- Autofill FTEMP / RMF from the precalc module's curves (zone-averaged) ---
  const autofillRow = document.createElement("div");
  autofillRow.className = "sm-tool-row";
  const autoLab = document.createElement("span");
  autoLab.className = "sm-tool-key";
  autoLab.textContent = "Autofill from precalc";
  autoLab.title = "Reads the well's FTEMP_F and RMF curves (precalc module outputs), averaged over the chosen zone";
  autofillRow.appendChild(autoLab);
  const zoneSel = document.createElement("select");
  const wholeOpt = document.createElement("option");
  wholeOpt.value = "";
  wholeOpt.textContent = "(whole well)";
  zoneSel.appendChild(wholeOpt);
  // The zone a RUN is limited to (appended to the run section further down). Created here because
  // the zone list below fills both selects, and its first fill happens before the run section exists.
  const runZoneSel = document.createElement("select");
  const runWholeOpt = document.createElement("option");
  runWholeOpt.value = "";
  runWholeOpt.textContent = "Whole well";
  runZoneSel.appendChild(runWholeOpt);
  let zoneList: ZoneEntry[] = [];
  // The zone plan table is built further down; the first zone fill can arrive before it exists.
  let planReady = false;
  function refreshZones(): void {
    zoneList = [];
    while (zoneSel.options.length > 1) zoneSel.remove(1);
    zoneSel.value = "";
    while (runZoneSel.options.length > 1) runZoneSel.remove(1);
    runZoneSel.value = "";
    if (!selectedWell) return;
    const wid = selectedWell.well_id;
    listZones(wid)
      .then((zs) => {
        if (selectedWell?.well_id !== wid) return;
        zoneList = zs;
        for (const z of zs) {
          const o = document.createElement("option");
          o.value = z.zone_name;
          o.textContent = z.zone_name;
          zoneSel.appendChild(o);
          const r = document.createElement("option");
          r.value = z.zone_name;
          r.textContent = z.zone_name;
          runZoneSel.appendChild(r);
        }
        if (planReady) void renderPlan();
      })
      .catch(() => {});
  }
  // The pane is a persistent singleton — track the well selection like the
  // other panes do (fires immediately, doing the initial zone fill).
  const unsubWell = appState.selectedWell.subscribe((w) => {
    selectedWell = w;
    refreshZones();
  });
  autofillRow.appendChild(zoneSel);
  const autofillBtn = document.createElement("button");
  autofillBtn.type = "button";
  autofillBtn.textContent = "Read";
  autofillBtn.addEventListener("click", async () => {
    const scopeIds = new Set(scope.getWellIds());
    const well = selectedWell ?? wells.find((w) => scopeIds.has(w.well_id));
    if (!well) {
      setStatus("SandiMin autofill: select a well first");
      return;
    }
    const zone = zoneList.find((z) => z.zone_name === zoneSel.value);
    try {
      const pf = await sandiminFluidFromPrecalc(well.well_id, zone?.top_depth ?? null, zone?.bottom_depth ?? null);
      // Race guard (mirrors refreshZones): if the active well changed during the await, the form
      // now belongs to a different well — don't stamp this stale well's FTEMP/RMF onto it.
      if (selectedWell && selectedWell.well_id !== well.well_id) return;
      if (pf.ftemp_f === null && pf.rmf === null) {
        setStatus(`SandiMin autofill: no FTEMP_F/RMF samples on ${well.well_name} — run the precalc module first`);
        return;
      }
      if (pf.ftemp_f === null) {
        // An RMF curve resolved without FTEMP_F — a raw import, not a precalc
        // output, so its reference temperature is unknown. Apply nothing.
        setStatus(
          `SandiMin autofill: ${well.well_name} has an RMF curve but no FTEMP_F — ` +
            `not a precalc output, nothing applied (run the precalc module first)`,
        );
        return;
      }
      ftInp.value = pf.ftemp_f.toFixed(1);
      if (pf.rmf !== null) {
        rmfInp.value = pf.rmf.toFixed(4);
        // Precalc's RMF is already at formation temperature — retie the sample
        // temperature only when an RMF value actually came back with it.
        rmfTInp.value = pf.ftemp_f.toFixed(1);
      }
      refreshFluidPreview();
      refreshDryPreview();
      const where = zone ? zone.zone_name : "whole well";
      setStatus(
        `SandiMin autofill (${well.well_name}, ${where}): FTEMP ${pf.ftemp_f.toFixed(1)} °F, ` +
          `RMF ${pf.rmf?.toFixed(4) ?? "—"} ohmm (${pf.n_ftemp}/${pf.n_rmf} samples)`,
      );
    } catch (e) {
      setStatus(`SandiMin autofill failed: ${e}`);
    }
  });
  autofillRow.appendChild(autofillBtn);
  fluidBox.appendChild(autofillRow);
  // A hint keeps the Fluid tab from looking empty when no conductivity tool needs it.
  const fluidHint = document.createElement("div");
  fluidHint.className = "sm-hint";
  fluidHint.textContent = "No CT or CXO input is on, so these values are not used.";
  fluidPanel.appendChild(fluidHint);
  fluidPanel.appendChild(fluidBox);

  // --- Wet clay → dry clay converter (xlsx workflow) ---------------
  // Pick wet-clay readings in a shale interval, assume a dry-clay density, and
  // the backend derives the dry endpoints + the CEC that makes the BNDWAT
  // constraint solve bound water as v_bw = φ_clay/(1−φ_clay) · v_dryclay.
  const dryBox = document.createElement("div");
  dryBox.className = "sm-fluid";
  const dryHead = document.createElement("div");
  dryHead.className = "sm-group-head";
  dryHead.textContent = "Wet clay → dry clay (PHIT-basis endpoints)";
  dryBox.appendChild(dryHead);
  const dryGrid = document.createElement("div");
  dryGrid.className = "sm-fluid-grid";
  dryBox.appendChild(dryGrid);

  const wetRhobInp = numInput(2.18);
  const wetNphiInp = numInput(0.49);
  const wetGrInp = numInput(110);
  const wetDtInp = document.createElement("input");
  wetDtInp.type = "number";
  wetDtInp.step = "any";
  wetDtInp.style.width = "64px";
  wetDtInp.placeholder = "(none)";
  const dryRhoInp = numInput(2.7);
  const claySel = document.createElement("select");
  for (const c of library.filter((c) => c.kind === "clay")) {
    const o = document.createElement("option");
    o.value = c.name;
    o.textContent = c.name;
    if (c.name === "Illite") o.selected = true;
    claySel.appendChild(o);
  }
  const dryFields: [string, HTMLElement][] = [
    ["Wet RHOB (g/cc)", wetRhobInp],
    ["Wet NPHI (v/v)", wetNphiInp],
    ["Wet GR (API)", wetGrInp],
    ["Wet DT (µs/ft)", wetDtInp],
    ["Dry clay density (g/cc)", dryRhoInp],
    ["Apply to clay", claySel],
  ];
  for (const [lab, inp] of dryFields) {
    const cell = document.createElement("label");
    cell.className = "sm-fluid-cell";
    const sp = document.createElement("span");
    sp.textContent = lab;
    cell.appendChild(sp);
    inp.style.width = "";
    cell.appendChild(inp);
    dryGrid.appendChild(cell);
  }
  const dryPreview = document.createElement("div");
  dryPreview.className = "sm-fluid-preview";
  dryBox.appendChild(dryPreview);
  const dryApplyRow = document.createElement("div");
  dryApplyRow.className = "sm-tool-row";
  const dryApplyBtn = document.createElement("button");
  dryApplyBtn.type = "button";
  dryApplyBtn.textContent = "Apply to clay + include BoundWater";
  dryApplyRow.appendChild(dryApplyBtn);
  dryBox.appendChild(dryApplyRow);
  clayPanel.appendChild(dryBox);

  // --- Per-clay wet-clay porosity φ editor ---------------------------------
  // Only consulted when the Porosity Source (Constraints tab) is "Wet Clay Porosity": the BNDWAT
  // tie then solves v_bw = φ/(1−φ)·v_dryclay. Techlog WCLP defaults are pre-filled; smectite's
  // placeholder φ=1.0 is handled by the backend (falls back to CEC), so it's shown read-only-ish.
  const wcpBox = document.createElement("div");
  wcpBox.className = "sm-fluid-box";
  const wcpHead = document.createElement("div");
  wcpHead.className = "sm-group-head";
  wcpHead.textContent = "Wet-clay porosity φ (per clay)";
  wcpBox.appendChild(wcpHead);
  const wcpNote = document.createElement("div");
  wcpNote.className = "sm-hint pane-note";
  wcpNote.textContent =
    "Used only when Porosity Source = Wet Clay Porosity (Constraints tab). k = φ/(1−φ). " +
    "Dry-clay Apply also updates a clay's φ. Smectite's φ=1.0 is a placeholder — the solver falls back to its CEC there.";
  wcpBox.appendChild(wcpNote);
  const wcpGrid = document.createElement("div");
  wcpGrid.className = "sm-fluid-grid";
  const wcpInputs = new Map<string, HTMLInputElement>();
  for (const c of library.filter((x) => x.kind === "clay")) {
    const cell = document.createElement("label");
    cell.className = "sm-fluid-cell";
    const sp = document.createElement("span");
    sp.textContent = c.name;
    const inp = numInput(wcpMap.get(c.name) ?? 0, 56);
    inp.addEventListener("input", () => wcpMap.set(c.name, Number(inp.value)));
    wcpInputs.set(c.name, inp);
    cell.appendChild(sp);
    inp.style.width = "";
    cell.appendChild(inp);
    wcpGrid.appendChild(cell);
  }
  wcpBox.appendChild(wcpGrid);
  clayPanel.appendChild(wcpBox);

  // --- Wet clay/shale ---------------------------------------------------------------------
  // A clay ticked Wet is a shale as it sits in the ground: its endpoints include its bound water,
  // the model has no bound-water component for it, and the Indonesia equation is solved inside the
  // inversion with the shale's own resistivity. The resistivity has no default and starts blank.
  const wetMap = new Map<string, boolean>();
  const rshMap = new Map<string, string>();
  const bndMap = new Map<string, number>();
  const wetInputs = new Map<string, { cb: HTMLInputElement; rsh: HTMLInputElement; bnd: HTMLInputElement; sync: () => void }>();
  const wetBox = document.createElement("div");
  wetBox.className = "sm-fluid-box";
  const wetHead = document.createElement("div");
  wetHead.className = "sm-group-head";
  wetHead.textContent = "Wet clay/shale (per clay)";
  wetBox.appendChild(wetHead);
  const wetNote = document.createElement("div");
  wetNote.className = "sm-hint pane-note";
  wetNote.textContent =
    "Tick Wet when a clay's endpoints are those of the shale itself, bound water included. Its " +
    "porosity is the Wet-clay porosity above. Needs Sw equation = Indonesia, one wet clay/shale, and " +
    "no bound-water component. It works on water-bearing models too: no hydrocarbon is needed.";
  wetBox.appendChild(wetNote);
  const wetTable = document.createElement("table");
  wetTable.className = "sm-endpoints";
  wetTable.innerHTML =
    "<thead><tr><th>Clay</th><th>Wet</th><th>Shale resistivity (ohm.m)</th><th>Bound fraction</th></tr></thead>";
  const wetBody = document.createElement("tbody");
  for (const c of library.filter((x) => x.kind === "clay")) {
    bndMap.set(c.name, 1);
    const tr = document.createElement("tr");
    const nameTd = document.createElement("td");
    nameTd.className = "sm-comp-name";
    nameTd.textContent = c.name;
    const wetCb = document.createElement("input");
    wetCb.type = "checkbox";
    wetCb.setAttribute("aria-label", `Wet: ${c.name}`);
    const rshInp = numInput(0, 72);
    rshInp.value = "";
    rshInp.placeholder = "required";
    rshInp.title = "Resistivity of this shale in ohm.m - the shale term of the Indonesia equation. No value is assumed.";
    rshInp.setAttribute("aria-label", `Shale resistivity (ohm.m): ${c.name}`);
    const bndInp = numInput(1, 56);
    bndInp.min = "0";
    bndInp.max = "1";
    bndInp.title =
      "Fraction of this shale's porosity counted as bound water. The rest counts as effective porosity. 1 = all of it is bound.";
    bndInp.setAttribute("aria-label", `Bound fraction: ${c.name}`);
    const sync = (): void => {
      rshInp.disabled = bndInp.disabled = !wetCb.checked;
    };
    wetCb.addEventListener("change", () => {
      wetMap.set(c.name, wetCb.checked);
      sync();
    });
    rshInp.addEventListener("input", () => rshMap.set(c.name, rshInp.value.trim()));
    bndInp.addEventListener("input", () => bndMap.set(c.name, Number(bndInp.value)));
    wetInputs.set(c.name, { cb: wetCb, rsh: rshInp, bnd: bndInp, sync });
    sync();
    for (const el of [wetCb, rshInp, bndInp]) {
      const td = document.createElement("td");
      td.className = "sm-cell";
      td.appendChild(el);
      if (el === wetCb) tr.appendChild(nameTd);
      tr.appendChild(td);
    }
    wetBody.appendChild(tr);
  }
  wetTable.appendChild(wetBody);
  wetBox.appendChild(wetTable);
  clayPanel.appendChild(wetBox);

  function readWetClay() {
    return {
      rhob_wet: Number(wetRhobInp.value) || 0,
      nphi_wet: Number(wetNphiInp.value) || 0,
      gr_wet: Number(wetGrInp.value) || 0,
      dt_wet: wetDtInp.value.trim() === "" ? null : Number(wetDtInp.value),
      rho_dry: Number(dryRhoInp.value) || 0,
      fluid: readFluid(),
    };
  }

  let dryTimer: number | undefined;
  function refreshDryPreview(): void {
    window.clearTimeout(dryTimer);
    dryTimer = window.setTimeout(() => {
      sandiminDryClay(readWetClay())
        .then((dc) => {
          const dt = dc.dt_dry === null ? "—" : dc.dt_dry.toFixed(1);
          dryPreview.textContent =
            `φ_clay=${dc.phi_clay.toFixed(4)}  →  RHOB ${dc.rhob_dry.toFixed(3)}  NPHI ${dc.nphi_dry.toFixed(4)}` +
            `  GR ${dc.gr_dry.toFixed(1)}  DT ${dt}  |  v_bw = ${dc.cbw_ratio.toFixed(4)}·v_dryclay` +
            `  (CEC_eq ${dc.cec_equiv.toFixed(4)} meq/g at current fluid T/α)`;
        })
        .catch((e) => {
          dryPreview.textContent = String(e);
        });
    }, 250);
  }
  for (const [, inp] of dryFields) inp.addEventListener("input", refreshDryPreview);
  refreshDryPreview();

  dryApplyBtn.addEventListener("click", async () => {
    let dc;
    try {
      dc = await sandiminDryClay(readWetClay());
    } catch (e) {
      setStatus(`Dry-clay conversion: ${e}`);
      return;
    }
    const clay = claySel.value;
    const m = overrides.get(clay);
    if (!m) return;
    m.set("RHOB", Number(dc.rhob_dry.toFixed(3)));
    m.set("NPHI", Number(dc.nphi_dry.toFixed(4)));
    m.set("GR", Number(dc.gr_dry.toFixed(1)));
    if (dc.dt_dry !== null) m.set("DT", Number(dc.dt_dry.toFixed(1)));
    cecMap.set(clay, Number(dc.cec_equiv.toFixed(4)));
    // Keep the Wet-Clay-Porosity source consistent with the converter: it solved this same φ_clay.
    wcpMap.set(clay, Number(dc.phi_clay.toFixed(4)));
    const wcpInp = wcpInputs.get(clay);
    if (wcpInp) wcpInp.value = String(Number(dc.phi_clay.toFixed(4)));
    included.add(clay);
    compChecks.get(clay)!.checked = true;
    // The dry-clay framework needs bound water solved explicitly (PHIT basis).
    if (overrides.has("BoundWater")) {
      included.add("BoundWater");
      compChecks.get("BoundWater")!.checked = true;
    }
    renderTable();
    setStatus(
      `SandiMin: dry-clay endpoints applied to ${clay} — φ_clay ${dc.phi_clay.toFixed(4)}, ` +
        `CEC_eq ${dc.cec_equiv.toFixed(4)} meq/g (re-apply if fluid T/Rw/α or this clay's RHOB endpoint change)`,
    );
  });

  function readFluid(): SmFluidProps {
    return {
      rw: Number(rwInp.value) || 0.43,
      rw_temp_f: Number(rwTInp.value) || 77,
      rmf: Number(rmfInp.value) || 0.1,
      rmf_temp_f: Number(rmfTInp.value) || 62,
      ftemp_f: Number(ftInp.value) || 148,
      m: Number(mInp.value) || 2,
      n: Number(nInp.value) || 2,
      mud_type: mudSel.value,
      rsh: Number(rshInp.value) || 4,
      // SB-SAT-034: `a` has no default. An empty box must reach the backend as an ABSENT
      // field so it refuses by name, not as a silent 1 - that is the whole requirement.
      ...(archieAInp.value.trim() === ""
        ? {}
        : { archie_a: Number(archieAInp.value) }),
      indonesia_k: Number(indonesiaKSel.value),
      simandoux_c: Number(simandouxCInp.value) || 1,
      phit_sh: Number(phitShInp.value) || 0.1,
      ws_b: Number(wsBInp.value) || 0,
      // DEC-095: blank means "derive it from the resistivity", so it must be ABSENT rather than 0 -
      // the same reason `archie_a` above is spread in conditionally.
      ...(salWInp.value.trim() === "" ? {} : { salinity_w_ppm: Number(salWInp.value) }),
      ...(salMfInp.value.trim() === "" ? {} : { salinity_mf_ppm: Number(salMfInp.value) }),
      alpha_max: Number(alphaMaxInp.value) || 5,
      ...(cwbInp.value.trim() === "" ? {} : { cwb: Number(cwbInp.value) }),
      ...(cwbTInp.value.trim() === "" ? {} : { cwb_temp_f: Number(cwbTInp.value) }),
    };
  }

  let previewTimer: number | undefined;
  function refreshFluidPreview(): void {
    window.clearTimeout(previewTimer);
    previewTimer = window.setTimeout(() => {
      sandiminFluidCalc(readFluid())
        .then((fc) => {
          fluidPreview.textContent =
            `w=${fc.w.toFixed(2)}  Cw=${fc.cw.toFixed(2)}  ` +
            (mudSel.value === "OIL" ? "flushed-zone water = Cw (oil-based mud)" : `Cmf=${fc.cmf.toFixed(2)}`) +
            // A typed Cwb is the unflushed zone's own value, so that is the number shown, and
            // it is marked: the box it came from may be scrolled out of sight.
            (Number(cwbInp.value) > 0 ? `  Cwb=${fc.cbw_u.toFixed(2)} mho/m (typed)` : `  Cbw=${fc.cbw.toFixed(2)} mho/m`) +
            `  α(x/u)=${fc.alpha_x.toFixed(2)}/${fc.alpha_u.toFixed(2)}` +
            // DEC-095: an α the ceiling held down is not the α the reference spec asks for, so the
            // preview names the value it would have taken rather than showing a bare 5.00.
            (fc.alpha_uncapped_u > fc.alpha_u || fc.alpha_uncapped_x > fc.alpha_x
              ? ` (held from ${fc.alpha_uncapped_x.toFixed(2)}/${fc.alpha_uncapped_u.toFixed(2)})`
              : "") +
            `  salinity(w/mf)=${Math.round(fc.salinity_w_ppm)}/${Math.round(fc.salinity_mf_ppm)} ppm` +
            `  σCT=${fc.u_ct.toFixed(3)}  σCXO=${fc.u_cxo.toFixed(3)}`;
        })
        .catch(() => {
          fluidPreview.textContent = "Conductivities computed at run time.";
        });
    }, 250);
  }
  // Blank stays ABSENT, the `archie_a` idiom: a missing pressure or gravity must reach the backend
  // as missing so it refuses by name, never as a zero the run could compute with.
  function readFluidResponses(): SmFluidResponseCalc | undefined {
    if (!respCb.checked) return undefined;
    const num = (inp: HTMLInputElement): number | undefined =>
      inp.value.trim() === "" ? undefined : Number(inp.value);
    return {
      pressure_psi: num(pressInp) ?? 0,
      ...(pressCurveInp.value.trim() === "" ? {} : { pressure_curve: pressCurveInp.value.trim() }),
      ...(num(apiInp) === undefined ? {} : { oil_api: num(apiInp) }),
      ...(num(gasSgInp) === undefined ? {} : { gas_sg: num(gasSgInp) }),
    };
  }
  // The preview asks the backend for the SAME rows a run reports, so it cannot show a number the
  // run would not use; a refusal is shown as the refusal, with the control to fix named in it.
  let respTimer: number | undefined;
  function refreshRespPreview(): void {
    window.clearTimeout(respTimer);
    for (const [, inp] of respFields) inp.disabled = !respCb.checked;
    const calc = readFluidResponses();
    if (!calc) {
      respPreview.textContent = "Off - the typed RHOB, NPHI and U endpoints of the fluids are used.";
      return;
    }
    respTimer = window.setTimeout(() => {
      sandiminFluidResponses(readFluid(), calc, library.filter((c) => included.has(c.name)))
        .then((rows) => {
          respPreview.textContent =
            rows.length === 0
              ? "This model has no fluid the density, neutron or U log reads."
              : `At ${ftInp.value} °F, ${pressInp.value} psi - ` +
                rows
                  .map((r) => `${r.fluid}: density ${r.density.toFixed(3)}, neutron ${r.neutron.toFixed(3)}, U ${r.u.toFixed(3)}`)
                  .join("  ·  ");
        })
        .catch((e) => {
          respPreview.textContent = String(e);
        });
    }, 250);
  }
  respCb.addEventListener("change", refreshRespPreview);
  for (const [, inp] of respFields) inp.addEventListener("input", refreshRespPreview);
  // Which fluids are computed depends on the components ticked, so the preview follows the
  // component list too. One bubbling listener covers every tick box and the preset select.
  compBox.addEventListener("change", refreshRespPreview);

  // Fluid T/Rw changes also move the dry-clay panel's CEC_eq — keep both fresh.
  const refreshBothPreviews = (): void => {
    refreshFluidPreview();
    refreshDryPreview();
    refreshRespPreview();
  };
  for (const [, inp] of fluidFields) inp.addEventListener("input", refreshBothPreviews);
  // Oil-based mud has no water filtrate, so its three fields do not apply. Disabled, not hidden:
  // the values survive a switch back, and a greyed field says "not used" where a missing one says nothing.
  const syncMudFields = (): void => {
    for (const inp of [rmfInp, rmfTInp, salMfInp]) inp.disabled = mudSel.value === "OIL";
  };
  mudSel.addEventListener("change", () => {
    syncMudFields();
    refreshBothPreviews();
  });
  syncMudFields();
  refreshFluidPreview();
  refreshRespPreview();

  // --- Constraints tab: porosity source + program-constraint enables (Jauhar image 2) ----------
  // Every constraint already runs in the solver; this panel EXPOSES them. Defaults match the reviewed
  // behavior (all on, σ=0.01, CEC), so leaving this tab untouched changes nothing.
  const psBox = document.createElement("div");
  psBox.className = "sm-fluid-box";
  const psHead = document.createElement("div");
  psHead.className = "sm-group-head";
  psHead.textContent = "Porosity source (clay bound water)";
  psBox.appendChild(psHead);
  const psNote = document.createElement("div");
  psNote.className = "sm-hint pane-note";
  psNote.textContent =
    "What drives the BNDWAT tie v_bw = k·v_dryclay. CEC (default): k = α·96·CEC·ρ/(T+298). " +
    "Wet Clay Porosity: k = φ/(1−φ) from the per-clay φ on the Clay tab — this moves PHIE.";
  psBox.appendChild(psNote);
  const psRow = document.createElement("div");
  psRow.className = "sm-tool-row";
  const psCecLab = document.createElement("label");
  const psCecRadio = document.createElement("input");
  psCecRadio.type = "radio";
  psCecRadio.name = "sm-porosity-source";
  psCecRadio.checked = true;
  psCecLab.appendChild(psCecRadio);
  psCecLab.appendChild(document.createTextNode(" Cation Exchange Capacity"));
  const psWcpLab = document.createElement("label");
  const psWcpRadio = document.createElement("input");
  psWcpRadio.type = "radio";
  psWcpRadio.name = "sm-porosity-source";
  psWcpLab.appendChild(psWcpRadio);
  psWcpLab.appendChild(document.createTextNode(" Wet Clay Porosity"));
  psRow.appendChild(psCecLab);
  psRow.appendChild(psWcpLab);
  psBox.appendChild(psRow);
  constraintsPanel.appendChild(psBox);

  // Program constraints (enable toggles). UNITY lives here now (relocated from the run footer).
  const conBox = document.createElement("div");
  conBox.className = "sm-fluid-box";
  const conHead = document.createElement("div");
  conHead.className = "sm-group-head";
  conHead.textContent = "Program constraints";
  conBox.appendChild(conHead);
  const mkConstraint = (checked: boolean, label: string, note: string): HTMLInputElement => {
    const row = document.createElement("label");
    row.className = "sm-tool-row";
    row.title = note;
    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.checked = checked;
    const txt = document.createElement("span");
    txt.textContent = " " + label;
    row.appendChild(cb);
    row.appendChild(txt);
    conBox.appendChild(row);
    return cb;
  };
  const unityCb = mkConstraint(
    true,
    "UNITY — Σ minerals + unflushed fluids = 1 (hard)",
    "Hard unity constraint over the solved volumes.",
  );
  const porosityCb = mkConstraint(
    true,
    "POROSITY — Σ flushed fluids = Σ unflushed fluids",
    "Ties flushed- and virgin-zone porosity (soft).",
  );
  const bndwatCb = mkConstraint(
    true,
    "X&U BNDWAT — bound water tied to clay volume",
    "v_bw = k·v_dryclay via the chosen porosity source (soft).",
  );
  const waterMudCb = mkConstraint(
    true,
    "WATER MUD / OIL MUD — flushed water ≥ virgin water (WBM), ≤ (OBM)",
    "Water-based mud: invasion cannot lower water saturation (Sxo ≥ Sw). Oil-based mud: the mirror, " +
      "the flushed zone cannot hold more water than the virgin zone (Sxo ≤ Sw), applied when the model " +
      "has a free water in the flushed zone. The mud is the one chosen under Fluid properties.",
  );
  const sigmaRow = document.createElement("label");
  sigmaRow.className = "sm-tool-row";
  sigmaRow.title = "Soft-constraint tolerance σ; the constraint row weight is 1/σ. Default 0.01.";
  const sigmaLab = document.createElement("span");
  sigmaLab.textContent = "Constraint tolerance σ";
  const sigmaInp = numInput(0.01, 72);
  sigmaRow.appendChild(sigmaLab);
  sigmaRow.appendChild(sigmaInp);
  conBox.appendChild(sigmaRow);
  constraintsPanel.appendChild(conBox);

  // Log response methods. One so far: the neutron excavation effect (docs/multimin_ref_spec.md
  // section F5). Ticked for a new model, as in the reference suite; a saved set that predates it
  // loads unticked, because that is how it was solved.
  const methodBox = document.createElement("div");
  methodBox.className = "sm-fluid-box";
  const methodHead = document.createElement("div");
  methodHead.className = "sm-group-head";
  methodHead.textContent = "Log response methods";
  methodBox.appendChild(methodHead);
  const excavRow = document.createElement("label");
  excavRow.className = "sm-tool-row";
  excavRow.title =
    "Reads the neutron log lower than the volumes times their hydrogen index, by " +
    "K (2 phi^2 SwH + 0.04 phi)(1 - SwH): phi is the fluids the neutron log reads and SwH their " +
    "hydrogen index. K is 1, rising to 1.046 with calcite's share of the minerals. Applied only " +
    "when the model holds oil or gas the neutron log reads; a water-bearing model is not changed. " +
    "Without it a gas-bearing rock reads too much gas.";
  const excavCb = document.createElement("input");
  excavCb.type = "checkbox";
  excavCb.checked = true;
  const excavTxt = document.createElement("span");
  excavTxt.textContent = " Neutron excavation effect";
  excavRow.appendChild(excavCb);
  excavRow.appendChild(excavTxt);
  methodBox.appendChild(excavRow);
  constraintsPanel.appendChild(methodBox);

  function updateFluidVisibility(): void {
    const need = tools.some((t) => t.cond && t.on);
    fluidBox.style.display = need ? "" : "none";
    fluidHint.style.display = need ? "none" : "";
  }
  updateFluidVisibility();

  // --- Endpoints table (lives under the Minerals tab, below the selection list) -----------
  const tableWrap = document.createElement("div");
  tableWrap.className = "sm-table-wrap";
  const tableHead = document.createElement("div");
  tableHead.className = "sm-group-head";
  tableHead.textContent = "Endpoints (selected components × active logs)";
  mineralsPanel.appendChild(tableHead);
  mineralsPanel.appendChild(tableWrap);

  function renderTable(): void {
    tableWrap.innerHTML = "";
    const active = tools.filter((t) => t.on);
    const table = document.createElement("table");
    table.className = "sm-endpoints";
    const thead = document.createElement("thead");
    const hr = document.createElement("tr");
    for (const h of ["Component", ...active.map((t) => t.key), "CEC", "Min", "Max"]) {
      const th = document.createElement("th");
      th.textContent = h;
      if (h === "CEC")
        th.title =
          "Cation exchange capacity (meq/g, clays) — drives the bound-water constraint. " +
          "A converter-derived CEC_eq is paired to the clay's RHOB endpoint — re-Apply after editing either.";
      if (h === "Max") th.title = "Upper volume bound (hard)";
      if (h === "Min")
        th.title = "Lower volume bound (hard): the rock holds at least this much of the component at every depth. Minerals and clays only. 0 = no minimum.";
      hr.appendChild(th);
    }
    thead.appendChild(hr);
    table.appendChild(thead);
    const tbody = document.createElement("tbody");
    for (const c of library.filter((c) => included.has(c.name))) {
      const tr = document.createElement("tr");
      const nameTd = document.createElement("td");
      nameTd.className = "sm-comp-name";
      nameTd.textContent = c.name;
      tr.appendChild(nameTd);
      const m = overrides.get(c.name)!;
      for (const t of active) {
        const td = document.createElement("td");
        td.className = "sm-cell";
        const uZoneFluid = c.kind === "fluid" && c.zone === "U";
        if (t.cond) {
          const inZone = c.kind === "fluid" && (t.key === "CT" ? c.zone !== "X" : c.zone !== "U");
          // A special fluid adds no conductivity: it is left out of the conductivity equations.
          td.textContent = inZone && c.fluid_type !== "oil" && c.fluid_type !== "gas" && c.fluid_type !== "special" ? "auto" : "—";
          td.classList.add("sm-cell-auto");
        } else if (uZoneFluid && !t.custom) {
          td.textContent = "—";
          td.classList.add("sm-cell-auto");
          td.title = "Unflushed-zone fluids are seen only by CT";
        } else {
          const inp = numInput(m.get(t.key) ?? 0, 58);
          inp.addEventListener("input", () => m.set(t.key, Number(inp.value)));
          // Per-value provenance (SB-MIN-009): the library default's source, visible at the
          // point of use; an edited value is recorded as user-supplied on the run instead.
          const src = c.endpoint_sources?.[t.key];
          if (src) inp.title = `${src}\nAn edited value is recorded as user-supplied on the run.`;
          td.appendChild(inp);
        }
        tr.appendChild(td);
      }
      const cecTd = document.createElement("td");
      cecTd.className = "sm-cell";
      if (c.kind === "clay") {
        const inp = numInput(cecMap.get(c.name) ?? 0, 48);
        inp.addEventListener("input", () => cecMap.set(c.name, Number(inp.value)));
        cecTd.appendChild(inp);
      } else {
        cecTd.textContent = "—";
        cecTd.classList.add("sm-cell-auto");
      }
      tr.appendChild(cecTd);
      const minTd = document.createElement("td");
      minTd.className = "sm-cell";
      if (c.kind === "fluid") {
        minTd.textContent = "—";
        minTd.classList.add("sm-cell-auto");
        minTd.title = "A minimum volume is held on minerals and clays only";
      } else {
        const minInp = numInput(minMap.get(c.name) ?? 0, 48);
        minInp.setAttribute("aria-label", `Minimum volume of ${c.name}`);
        minInp.addEventListener("input", () => minMap.set(c.name, Number(minInp.value)));
        minTd.appendChild(minInp);
      }
      tr.appendChild(minTd);
      const maxTd = document.createElement("td");
      maxTd.className = "sm-cell";
      const maxInp = numInput(maxMap.get(c.name) ?? 1, 48);
      maxInp.addEventListener("input", () => maxMap.set(c.name, Number(maxInp.value)));
      maxTd.appendChild(maxInp);
      tr.appendChild(maxTd);
      tbody.appendChild(tr);
    }
    table.appendChild(tbody);
    tableWrap.appendChild(table);
    updateGroupCounts();
  }
  renderTable();

  // Start on the Log inputs tab now that every panel is populated.
  showTab("logs");

  // --- Wells + options + Run (persistent section, ABOVE the tabs) -----------
  // Jauhar field review: the apply-wells + Run controls sit on TOP so a run launches without
  // scrolling past every parameter tab. Scope selector (group / ★ pinned / selection / all)
  // instead of a per-well checklist — a 2000-well field can't be ticked one at a time.
  const runSection = document.createElement("div");
  runSection.className = "sm-run-section";
  // The scope control carries its own RUN ON label, so no second heading sits above it.
  runSection.appendChild(scope.el);

  // The run's own settings share ONE row of labelled cells (`.sm-run-grid`): where the run reads
  // from, where it writes, which zone, and under what name. Stacked one per line they took a
  // third of the pane before the model had started.
  const runGrid = document.createElement("div");
  runGrid.className = "sm-run-grid";

  // --- Input / output log set (`logSetPicker.ts`). A mineral inversion is only as reproducible
  // as the logs it was solved from: the same components, endpoints and constraints over a
  // re-run porosity return a different mineralogy. Output defaults to SANDIMIN, which is where
  // the volumes always went.
  const setPicker = buildLogSetPicker({ write: "SANDIMIN" });
  for (const row of setPicker.rows) runGrid.appendChild(row);

  // --- Zone. A run can be limited to one zone of each well: only that zone is solved, and every
  // other sample of each output curve keeps the value it already had. Running a well's zones one
  // after another, each with its own model, builds up one set of curves.
  runGrid.appendChild(
    formRow(
      "Zone",
      runZoneSel,
      "Whole well solves every sample. A zone solves only that zone and leaves the rest of each output curve " +
        "as it was. The list is the selected well's zones; in a multi-well run a well without that zone is refused by name.",
    ),
  );

  const prefixInp = document.createElement("input");
  prefixInp.type = "text";
  prefixInp.value = "SM";
  runGrid.appendChild(formRow("Output prefix", prefixInp, "Every output curve starts with this: SM_PHIE, SM_SWT and so on."));
  runSection.appendChild(runGrid);

  // --- Run, with the one run-time switch beside it -------------------------------------------
  // UNITY, POROSITY, BNDWAT, the mud rule + the porosity source live on the Constraints tab.
  const runRow = document.createElement("div");
  runRow.className = "mc-run-row";
  const runBtn = document.createElement("button");
  runBtn.type = "button";
  runBtn.classList.add("primary", "sm-run-btn");
  runBtn.textContent = "Run SandiMin";
  runRow.appendChild(runBtn);
  const reconLab = document.createElement("label");
  reconLab.className = "sm-run-check";
  const reconCb = document.createElement("input");
  reconCb.type = "checkbox";
  reconLab.title =
    "Emit per-tool reconstruction curves (<prefix>_<KEY>_REC / _DIF) and show the measured-vs-reconstructed QC after the run";
  reconLab.appendChild(reconCb);
  reconLab.appendChild(document.createTextNode(" Reconstruction QC"));
  runRow.appendChild(reconLab);
  const normLab = document.createElement("label");
  normLab.className = "sm-run-check";
  const normCb = document.createElement("input");
  normCb.type = "checkbox";
  normLab.title =
    "Also write each mineral's and clay's share of the solids (VOL_<COMPONENT>_NORM) and the clays' share (<prefix>_VSH_NORM). The grain density of the dry solids (<prefix>_RHOG) is written by every run, ticked or not; a model with a wet clay/shale writes none, because its dry density is not stated.";
  normLab.appendChild(normCb);
  normLab.appendChild(document.createTextNode(" Normalised volumes"));
  runRow.appendChild(normLab);
  const resultBox = document.createElement("div");
  runSection.appendChild(runRow);
  runSection.appendChild(resultBox);
  // Pin the whole run section above the parameter tabs.
  content.insertBefore(runSection, tabBar);
  // Cleanup for the reconstruction-QC canvas's resize observer (replaced each run).
  let detachRecon: (() => void) | null = null;

  /** The model as the pane holds it now: what a run sends and what a parameter set saves. One
   *  function for both, so a saved set cannot differ from what Run would have run. */
  function collectParams(): SandiminParams | null {
    // Per-value custody as run (SB-MIN-009 / SB-CORE-005): a value still at its library
    // default keeps the library's source string; any edited value — endpoint, CEC or WCP,
    // whatever path edited it — is recorded as user-supplied. The map rides the submitted
    // components into the run record's params_json.
    const USER_SUPPLIED = "user-supplied in the SandiMin dialog (this run)";
    const runSources = (c: SmComponent): Record<string, string> => {
      const out: Record<string, string> = { ...(c.endpoint_sources ?? {}) };
      for (const [k, v] of overrides.get(c.name)!) {
        if (v !== c.endpoints[k]) out[k] = USER_SUPPLIED;
      }
      if ((cecMap.get(c.name) ?? 0) !== c.cec) out.CEC = USER_SUPPLIED;
      if ((wcpMap.get(c.name) ?? 0) !== c.wet_clay_porosity) out.WCP = USER_SUPPLIED;
      return out;
    };
    const comps: SmComponent[] = library
      .filter((c) => included.has(c.name))
      .map((c) => ({
        name: c.name,
        kind: c.kind,
        zone: c.zone,
        fluid_type: c.fluid_type,
        endpoints: Object.fromEntries(overrides.get(c.name)!),
        endpoint_sources: runSources(c),
        cec: cecMap.get(c.name) ?? 0,
        wet_clay_porosity: wcpMap.get(c.name) ?? 0,
        max_vol: maxMap.get(c.name) ?? 1,
        // Sent only where one is typed, so a model without a minimum is the request it always was.
        ...(c.kind !== "fluid" && minMap.get(c.name) ? { min_vol: minMap.get(c.name) } : {}),
        // A blank resistivity stays ABSENT so the run refuses it by name, never a silent zero.
        ...(c.kind === "clay" && wetMap.get(c.name)
          ? {
              wet: true,
              bound_fraction: bndMap.get(c.name) ?? 1,
              ...((rshMap.get(c.name) ?? "") === "" ? {} : { resistivity: Number(rshMap.get(c.name)) }),
            }
          : {}),
      }));
    const activeTools = tools
      .filter((t) => t.on && t.curve.trim() !== "")
      .map((t) => ({ key: t.key, curve: t.curve, sigma: t.sigma }));
    if (comps.length < 2) {
      setStatus("SandiMin: select at least two components");
      return null;
    }
    return {
      components: comps,
      tools: activeTools,
      output_prefix: prefixInp.value.trim() || "SM",
      unity: unityCb.checked,
      fluid: readFluid(),
      ftemp_curve: ftempCurveInp.value.trim() || undefined,
      fluid_responses: readFluidResponses(),
      recon_qc: reconCb.checked,
      normalized: normCb.checked,
      sw_model: swModelSel.value as SwModel,
      porosity_source: psWcpRadio.checked ? "wet_clay_porosity" : "cec",
      enforce_porosity: porosityCb.checked,
      enforce_bndwat: bndwatCb.checked,
      enforce_water_mud: waterMudCb.checked,
      sigma_constraint: Number(sigmaInp.value) || 0.01,
      neutron_excavation: excavCb.checked,
    };
  }

  /** Puts a saved set into the pane. Returns the components the set names that the library does
   *  not have: the pane can only show library components, and saying which were left out is the
   *  difference between a loaded set and a silently smaller one. */
  function applyParams(p: SandiminParams): string[] {
    const known = new Set(library.map((c) => c.name));
    const missing = p.components.filter((c) => !known.has(c.name)).map((c) => c.name);
    included.clear();
    for (const c of p.components) {
      if (!known.has(c.name)) continue;
      included.add(c.name);
      const m = overrides.get(c.name)!;
      for (const [key, value] of Object.entries(c.endpoints)) m.set(key, value);
      cecMap.set(c.name, c.cec ?? 0);
      wcpMap.set(c.name, c.wet_clay_porosity ?? 0);
      maxMap.set(c.name, c.max_vol ?? 1);
      minMap.set(c.name, c.min_vol ?? 0);
      const wcp = wcpInputs.get(c.name);
      if (wcp) wcp.value = String(c.wet_clay_porosity ?? 0);
    }
    for (const [name, wet] of wetInputs) {
      const c = p.components.find((x) => x.name === name);
      const on = !!c?.wet;
      wet.cb.checked = on;
      wetMap.set(name, on);
      wet.rsh.value = on && c?.resistivity ? String(c.resistivity) : "";
      rshMap.set(name, wet.rsh.value);
      wet.bnd.value = String(on ? (c?.bound_fraction ?? 1) : 1);
      bndMap.set(name, Number(wet.bnd.value));
      wet.sync();
    }
    for (const [name, cb] of compChecks) cb.checked = included.has(name);
    presetSel.value = "";
    presetNote.style.display = "none";

    const saved = new Map(p.tools.map((t) => [t.key.toUpperCase(), t]));
    for (const t of tools) {
      const s = saved.get(t.key);
      t.on = !!s;
      if (s) {
        t.curve = s.curve;
        t.sigma = s.sigma;
      }
    }
    // A user-defined input the set carries and this pane has not been given yet.
    for (const [key, s] of saved) {
      if (tools.some((t) => t.key === key)) continue;
      tools.push({ key, label: s.key, curve: s.curve, sigma: s.sigma, on: true, custom: true });
      for (const m of overrides.values()) if (!m.has(key)) m.set(key, 0);
    }
    toolsBox.innerHTML = "";
    for (const t of tools) renderToolRow(t);
    updateToolsCount();

    const blank = (v: number | undefined | null): string => (v === undefined || v === null ? "" : String(v));
    const f = p.fluid;
    if (f) {
      rwInp.value = String(f.rw);
      rwTInp.value = String(f.rw_temp_f);
      rmfInp.value = String(f.rmf);
      rmfTInp.value = String(f.rmf_temp_f);
      ftInp.value = String(f.ftemp_f);
      mInp.value = String(f.m);
      nInp.value = String(f.n);
      mudSel.value = f.mud_type ?? "WATER";
      rshInp.value = String(f.rsh ?? 4);
      archieAInp.value = blank(f.archie_a);
      indonesiaKSel.value = String(f.indonesia_k ?? 1);
      simandouxCInp.value = String(f.simandoux_c ?? 1);
      phitShInp.value = String(f.phit_sh ?? 0.1);
      wsBInp.value = String(f.ws_b ?? 0);
      salWInp.value = blank(f.salinity_w_ppm);
      salMfInp.value = blank(f.salinity_mf_ppm);
      alphaMaxInp.value = String(f.alpha_max ?? 5);
      cwbInp.value = blank(f.cwb);
      cwbTInp.value = blank(f.cwb_temp_f);
    }
    ftempCurveInp.value = p.ftemp_curve ?? "";
    const r = p.fluid_responses;
    respCb.checked = !!r;
    pressInp.value = r && r.pressure_psi > 0 ? String(r.pressure_psi) : "";
    pressCurveInp.value = r?.pressure_curve ?? "";
    apiInp.value = blank(r?.oil_api);
    gasSgInp.value = blank(r?.gas_sg);
    swModelSel.value = p.sw_model ?? "linear_dw";
    syncSwModel();
    syncMudFields();
    (p.porosity_source === "wet_clay_porosity" ? psWcpRadio : psCecRadio).checked = true;
    unityCb.checked = p.unity;
    porosityCb.checked = p.enforce_porosity ?? true;
    bndwatCb.checked = p.enforce_bndwat ?? true;
    waterMudCb.checked = p.enforce_water_mud ?? true;
    sigmaInp.value = String(p.sigma_constraint ?? 0.01);
    excavCb.checked = p.neutron_excavation ?? false;
    prefixInp.value = p.output_prefix || "SM";
    reconCb.checked = !!p.recon_qc;
    normCb.checked = !!p.normalized;
    updateFluidVisibility();
    renderTable();
    refreshBothPreviews();
    return missing;
  }

  // --- Saved parameter sets --------------------------------------------------------------
  // A set is the model without the run: no wells, no zone, no log sets. Choosing one loads it
  // into the pane; Save writes the pane's model under the typed name, replacing a set of that
  // name - the zone plans that use it then use the new values, which is the point of editing one.
  const paramSets = new Map<string, SandiminParams>();
  const setsRow = document.createElement("div");
  setsRow.className = "sm-tool-row sm-params-row";
  const setsLab = document.createElement("span");
  setsLab.textContent = "Parameter set";
  setsLab.title = "A saved model: components, endpoints, input logs, fluid properties, Sw equation and constraints. Not the wells, zone or log sets.";
  const setSel = document.createElement("select");
  setSel.setAttribute("aria-label", "Parameter set");
  const setNameInp = document.createElement("input");
  setNameInp.className = "sm-params-name";
  setNameInp.placeholder = "name to save as";
  setNameInp.setAttribute("aria-label", "Parameter set name");
  const setSaveBtn = document.createElement("button");
  setSaveBtn.type = "button";
  setSaveBtn.className = "lp-btn";
  setSaveBtn.textContent = "Save";
  const setDeleteBtn = document.createElement("button");
  setDeleteBtn.type = "button";
  setDeleteBtn.className = "lp-btn";
  setDeleteBtn.textContent = "Delete";
  setsRow.append(setsLab, setSel, setNameInp, setSaveBtn, setDeleteBtn);
  runSection.insertBefore(setsRow, runSection.firstChild);

  async function refreshSets(keep = ""): Promise<void> {
    const docs = await listDocuments(PARAMS_DOC_TYPE).catch(() => []);
    paramSets.clear();
    for (const d of docs) {
      const p = parseParams(d.json);
      if (p) paramSets.set(d.name, p);
    }
    setSel.innerHTML = "";
    const head = document.createElement("option");
    head.value = "";
    head.textContent = paramSets.size ? "- choose to load -" : "- none saved -";
    setSel.appendChild(head);
    for (const name of [...paramSets.keys()].sort((a, b) => a.localeCompare(b))) {
      const o = document.createElement("option");
      o.value = name;
      o.textContent = name;
      setSel.appendChild(o);
    }
    setSel.value = paramSets.has(keep) ? keep : "";
    await renderPlan();
  }
  setSel.addEventListener("change", () => {
    const p = paramSets.get(setSel.value);
    if (!p) return;
    const missing = applyParams(p);
    setNameInp.value = setSel.value;
    setStatus(
      missing.length
        ? `SandiMin: loaded parameter set "${setSel.value}", without ${missing.join(", ")} - not in the component library, so the pane cannot show them`
        : `SandiMin: loaded parameter set "${setSel.value}"`,
    );
  });
  setSaveBtn.addEventListener("click", async () => {
    const name = setNameInp.value.trim();
    if (!name) {
      setStatus("SandiMin: type a name for the parameter set, then Save");
      setNameInp.focus();
      return;
    }
    const params = collectParams();
    if (!params) return;
    const existed = paramSets.has(name);
    try {
      await saveDocument(PARAMS_DOC_TYPE, name, JSON.stringify(params));
    } catch (e) {
      setStatus(`SandiMin: could not save parameter set "${name}": ${e}`);
      return;
    }
    await refreshSets(name);
    recordProcess("Edit", `SandiMin: ${existed ? "updated" : "saved"} parameter set "${name}"`);
    setStatus(`SandiMin: ${existed ? "updated" : "saved"} parameter set "${name}"`);
  });
  // Delete asks once more on the button itself: a set that zone plans use is not something to
  // lose to one stray click, and this pane does not interrupt with a dialog.
  let deleteArmed = "";
  setDeleteBtn.addEventListener("click", async () => {
    const name = setSel.value || setNameInp.value.trim();
    if (!paramSets.has(name)) {
      setStatus("SandiMin: choose a saved parameter set to delete");
      return;
    }
    if (deleteArmed !== name) {
      deleteArmed = name;
      setDeleteBtn.textContent = `Delete "${name}"?`;
      window.setTimeout(() => {
        deleteArmed = "";
        setDeleteBtn.textContent = "Delete";
      }, 4000);
      return;
    }
    deleteArmed = "";
    setDeleteBtn.textContent = "Delete";
    try {
      await deleteDocument(PARAMS_DOC_TYPE, name);
    } catch (e) {
      setStatus(`SandiMin: could not delete parameter set "${name}": ${e}`);
      return;
    }
    await refreshSets();
    recordProcess("Edit", `SandiMin: deleted parameter set "${name}"`);
    setStatus(`SandiMin: deleted parameter set "${name}"`);
  });

  // --- Zone plan -------------------------------------------------------------------------
  // Which saved set each zone of the selected well is solved with. Kept per well, because the
  // same formation is a different model in the next well. Running the plan is the zone run above,
  // once per planned zone from the shallowest down, on every well chosen under Apply to wells.
  const planBox = document.createElement("div");
  planBox.className = "sm-fluid-box";
  const planHead = document.createElement("div");
  planHead.className = "sm-group-head";
  const planNote = document.createElement("div");
  planNote.className = "sm-hint pane-note";
  planNote.textContent =
    "Give each zone the parameter set it is solved with. A zone left at 'not run' keeps what its curves hold. " +
    "Run zone plan solves every planned zone of every well chosen under Run on, each well by its own plan.";
  const planTable = document.createElement("table");
  planTable.className = "sm-endpoints sm-plan-table";
  const planRunRow = document.createElement("div");
  planRunRow.className = "sm-plan-run";
  const planRunBtn = document.createElement("button");
  planRunBtn.type = "button";
  planRunBtn.classList.add("primary", "sm-run-btn");
  planRunBtn.textContent = "Run zone plan";
  planRunRow.appendChild(planRunBtn);
  const planResult = document.createElement("div");
  planResult.className = "sm-plan-result";
  planBox.append(planHead, planNote, planTable, planRunRow, planResult);
  zonesPanel.appendChild(planBox);

  async function loadPlan(wellId: string): Promise<ZonePlan> {
    const docs = await listDocuments(PLAN_DOC_TYPE).catch(() => []);
    const doc = docs.find((d) => d.name === wellId);
    return doc ? parsePlan(doc.json) : {};
  }
  let planGen = 0;
  async function renderPlan(): Promise<void> {
    const gen = ++planGen;
    const well = selectedWell;
    planHead.textContent = well ? `Zone plan - ${well.well_name}` : "Zone plan";
    planTable.innerHTML = "";
    if (!well) {
      planNote.style.display = "";
      planTable.innerHTML = "<tbody><tr><td>Select a well to plan its zones.</td></tr></tbody>";
      return;
    }
    const plan = await loadPlan(well.well_id);
    if (gen !== planGen) return;
    if (zoneList.length === 0) {
      planTable.innerHTML = "<tbody><tr><td>This well has no zones. Add tops or zones first.</td></tr></tbody>";
      return;
    }
    const names = [...paramSets.keys()].sort((a, b) => a.localeCompare(b));
    planTable.innerHTML = `<thead><tr><th>Zone</th><th>Top (${storedDepthLabel()})</th><th>Parameter set</th></tr></thead>`;
    const body = document.createElement("tbody");
    for (const z of [...zoneList].sort((a, b) => a.top_depth - b.top_depth)) {
      const tr = document.createElement("tr");
      const nameTd = document.createElement("td");
      nameTd.className = "sm-comp-name";
      nameTd.textContent = z.zone_name;
      const topTd = document.createElement("td");
      topTd.textContent = z.top_depth.toFixed(1);
      const sel = document.createElement("select");
      sel.setAttribute("aria-label", `Parameter set for ${z.zone_name}`);
      const none = document.createElement("option");
      none.value = "";
      none.textContent = "not run";
      sel.appendChild(none);
      const planned = plan[z.zone_name];
      for (const n of names) {
        const o = document.createElement("option");
        o.value = n;
        o.textContent = n;
        sel.appendChild(o);
      }
      // A plan can name a set that has since been deleted; it stays visible, marked, so the
      // zone is not shown as planned with a set that is gone.
      if (planned && !paramSets.has(planned)) {
        const gone = document.createElement("option");
        gone.value = planned;
        gone.textContent = `${planned} (deleted)`;
        sel.appendChild(gone);
      }
      sel.value = planned ?? "";
      sel.addEventListener("change", async () => {
        if (sel.value) plan[z.zone_name] = sel.value;
        else delete plan[z.zone_name];
        try {
          await saveDocument(PLAN_DOC_TYPE, well.well_id, JSON.stringify(plan));
          setStatus(`SandiMin: ${well.well_name} ${z.zone_name} - ${sel.value ? `parameter set "${sel.value}"` : "not run"}`);
        } catch (e) {
          setStatus(`SandiMin: could not save the zone plan: ${e}`);
        }
      });
      const selTd = document.createElement("td");
      selTd.className = "sm-cell";
      selTd.appendChild(sel);
      tr.append(nameTd, topTd, selTd);
      body.appendChild(tr);
    }
    planTable.appendChild(body);
  }

  planRunBtn.addEventListener("click", async () => {
    const wellIds = scope.getWellIds();
    if (wellIds.length === 0) {
      setStatus("No wells in scope — pick a group, pin/select wells, or choose All");
      return;
    }
    const custody = await requestRunCustody("Run SandiMin zone plan");
    if (!custody) return;
    planRunBtn.disabled = true;
    planResult.innerHTML = "";
    const table = document.createElement("table");
    table.className = "sm-endpoints";
    table.innerHTML = "<thead><tr><th>Well</th><th>Zone</th><th>Parameter set</th><th>Samples solved</th><th>Incoherence (σ)</th><th>Note</th></tr></thead>";
    const body = document.createElement("tbody");
    table.appendChild(body);
    planResult.appendChild(table);
    const line = (cells: string[], warn = false): void => {
      const tr = document.createElement("tr");
      for (const text of cells) {
        const td = document.createElement("td");
        td.textContent = text;
        tr.appendChild(td);
      }
      if (warn) tr.style.color = "var(--warn)";
      body.appendChild(tr);
    };
    let solvedZones = 0;
    let problems = 0;
    const plans = await listDocuments(PLAN_DOC_TYPE).catch(() => []);
    for (const wellId of wellIds) {
      const wellName = wells.find((w) => w.well_id === wellId)?.well_name ?? wellId;
      const planDoc = plans.find((d) => d.name === wellId);
      const zones = await listZones(wellId).catch(() => [] as ZoneEntry[]);
      const runs = planRuns(zones, planDoc ? parsePlan(planDoc.json) : {}, paramSets);
      if (runs.length === 0) {
        problems += 1;
        line([wellName, "—", "—", "—", "—", "no zone of this well has a parameter set - give it one on this tab"], true);
        continue;
      }
      for (const run of runs) {
        if (!run.params) {
          problems += 1;
          line([wellName, run.zone, run.set, "—", "—", `parameter set "${run.set}" no longer exists - choose another for this zone`], true);
          continue;
        }
        setStatus(`SandiMin zone plan: ${wellName} ${run.zone}…`);
        try {
          const res = await runSandimin(
            requestFor(run.params, { wellId, zone: run.zone, inputSet: setPicker.inputSet(), outputSet: setPicker.outputSet(), custody }),
            { kind: "explicit", well_ids: [wellId] },
          );
          const w = res.wells[0];
          const failed = res.error ?? w?.error ?? null;
          if (failed) {
            problems += 1;
            line([wellName, run.zone, run.set, "—", "—", failed], true);
          } else {
            solvedZones += 1;
            const notes = [w.unconverged > 0 ? `${w.unconverged} not converged` : "", res.fluid_response_note ? "fluid responses computed" : "", res.grain_density_note ? "no grain density" : ""].filter(Boolean);
            line([wellName, run.zone, run.set, String(w.rows_solved), Number.isFinite(w.mean_recon) ? w.mean_recon.toFixed(3) : "—", notes.join("; ")]);
          }
        } catch (e) {
          problems += 1;
          line([wellName, run.zone, run.set, "—", "—", String(e)], true);
        }
      }
    }
    planRunBtn.disabled = false;
    const summary = `zone plan: ${solvedZones} zone${solvedZones === 1 ? "" : "s"} solved on ${wellIds.length} well${wellIds.length === 1 ? "" : "s"}${problems ? `, ${problems} not run` : ""}`;
    recordProcess("Module", `SandiMin ${summary}`, wellIds.join(", "));
    if (solvedZones > 0) bumpDataVersion();
    setStatus(`SandiMin ${summary}`);
  });
  planReady = true;
  void refreshSets();

  runBtn.addEventListener("click", async () => {
    const params = collectParams();
    if (!params) return;
    const applyWells = scope.getWellIds();
    if (applyWells.length === 0) {
      setStatus("No wells in scope — pick a group, pin/select wells, or choose All");
      return;
    }
    const custody = await requestRunCustody("Run SandiMin");
    if (!custody) return;
    const req: SandiminRequest = {
      ...params,
      apply_well_ids: applyWells,
      input_set: setPicker.inputSet(),
      output_set: setPicker.outputSet(),
      zone: runZoneSel.value || undefined,
      custody,
    };
    runBtn.disabled = true;
    setStatus("SandiMin: running…");
    let res: SandiminResult;
    try {
      res = await runSandimin(req, scope.backend());
    } catch (e) {
      setStatus(`SandiMin failed: ${e}`);
      runBtn.disabled = false;
      return;
    }
    runBtn.disabled = false;
    if (res.error) {
      setStatus(`SandiMin: ${res.error}`);
      return;
    }
    detachRecon?.();
    detachRecon = null;
    resultBox.innerHTML = "";

    // Degrees-of-freedom badge: dof 0 means the reconstruction can't validate the model.
    const dofLine = document.createElement("div");
    dofLine.className = "mc-chain-note";
    if (res.dof <= 0 && res.dof_note) {
      dofLine.style.color = "var(--warn)";
      dofLine.textContent = `DOF ${res.dof} — ${res.dof_note}`;
    } else {
      dofLine.textContent = `Model DOF ${res.dof} (over-determined — RECON/incoherence is a real fit-quality signal).`;
    }
    resultBox.appendChild(dofLine);

    // PL-1: some volumes came from a search that had not finished. Warn-coloured like the other
    // two qualifiers, because nothing in the table below can tell those samples apart.
    if (res.convergence_note) {
      const convLine = document.createElement("div");
      convLine.className = "mc-chain-note";
      convLine.style.color = "var(--warn)";
      convLine.textContent = res.convergence_note;
      resultBox.appendChild(convLine);
    }

    // A zone run says which zone it solved and what it cleared inside it.
    if (res.zone_note) {
      const zoneLine = document.createElement("div");
      zoneLine.className = "mc-chain-note";
      zoneLine.textContent = res.zone_note;
      resultBox.appendChild(zoneLine);
    }

    // The model can state no grain density. Every run writes one where it can, so this is
    // said dim; it is drawn for attention only where the normalised outputs were asked for.
    if (res.grain_density_note) {
      const grainLine = document.createElement("div");
      grainLine.className = normCb.checked ? "mc-chain-note" : "sm-hint";
      grainLine.textContent = res.grain_density_note;
      resultBox.appendChild(grainLine);
    }

    // The run computed its fluid endpoints, so the typed ones in the table were not what it read.
    if (res.fluid_response_note) {
      const respLine = document.createElement("div");
      respLine.className = "mc-chain-note";
      respLine.textContent = res.fluid_response_note;
      resultBox.appendChild(respLine);
    }

    // DEC-095: the run departed from the reference spec's uncapped α and says so.
    if (res.alpha_note) {
      const alphaLine = document.createElement("div");
      alphaLine.className = "mc-chain-note";
      alphaLine.style.color = "var(--warn)";
      alphaLine.textContent = res.alpha_note;
      resultBox.appendChild(alphaLine);
    }

    const table = document.createElement("table");
    table.className = "sm-endpoints";
    table.innerHTML =
      "<thead><tr><th>Well</th><th>Samples solved</th><th>Incoherence (σ)</th><th>Note</th></tr></thead>";
    const tb = document.createElement("tbody");
    for (const w of res.wells) {
      const tr = document.createElement("tr");
      const name = wells.find((x) => x.well_id === w.well_id)?.well_name || w.well_id;
      for (const cell of [
        name,
        // PL-1: the unconverged share rides in the count it qualifies, so a run with several
        // degenerate wells shows every one of them - the note above can only name the worst.
        w.unconverged > 0 ? `${w.rows_solved} (${w.unconverged} unconverged)` : String(w.rows_solved),
        Number.isFinite(w.mean_recon) ? w.mean_recon.toFixed(3) : "—",
        w.error ?? "—",
      ]) {
        const td = document.createElement("td");
        td.className = "sm-cell";
        td.textContent = cell;
        tr.appendChild(td);
      }
      tb.appendChild(tr);
    }
    table.appendChild(tb);
    resultBox.appendChild(table);

    // --- Core calibration ---------------------------------------------------
    // Only rendered when some well actually has plugs. RECON above measures the fit to the model's
    // OWN input logs; this measures it against an INDEPENDENT measurement, which is the one that
    // can tell you the endpoints are wrong.
    // A well whose core could not be READ is shown too, with the reason in place of the fits —
    // otherwise a cross-datum delivery hides this whole section and reads as "no core here".
    if (res.wells.some((w) => w.core_phie || w.core_phit || w.core_gd || w.core_note || w.core_gd_note)) {
      const coreCap = document.createElement("div");
      coreCap.className = "mc-chain-note";
      coreCap.textContent =
        // AUDIT-2026-08-20 finding 33: the backend ties within one metre of hole restated in the
        // PROJECT's stored unit, so this has to say the same distance the tie actually used.
        `Core calibration — RMS of (model − core) over plugs tied to a solved sample within ${Math.round(metresInStored(1) * 100) / 100} ${storedDepthLabel()}; ` +
        "bias is the mean signed error, so its sign says which way the model reads. Core φ is shown " +
        "against both porosities because the drying protocol decides which one a plug should match " +
        "(oven-dried drives off clay-bound water → PHIT; humidity-dried retains some → nearer PHIE).";
      const coreTable = document.createElement("table");
      coreTable.className = "sm-endpoints";
      coreTable.innerHTML =
        "<thead><tr><th>Well</th><th>Core φ vs PHIE</th><th>Core φ vs PHIT</th><th>Core ρg (g/cc)</th></tr></thead>";
      const coreBody = document.createElement("tbody");
      const fitCell = (f: SmCoreFit | null): string =>
        f ? `${f.rms.toFixed(3)}  (bias ${f.bias >= 0 ? "+" : ""}${f.bias.toFixed(3)}, n=${f.n})` : "—";
      for (const w of res.wells) {
        if (!w.core_phie && !w.core_phit && !w.core_gd && !w.core_note && !w.core_gd_note) continue;
        const tr = document.createElement("tr");
        const name = wells.find((x) => x.well_id === w.well_id)?.well_name || w.well_id;
        if (w.core_note) {
          // The reason spans the three fit columns: there is no number to put in any of them.
          const td = document.createElement("td");
          td.className = "sm-cell";
          td.textContent = name;
          const note = document.createElement("td");
          note.className = "sm-cell";
          note.colSpan = 3;
          note.textContent = w.core_note;
          tr.append(td, note);
          coreBody.appendChild(tr);
          continue;
        }
        // A grain density that could not be compared says so in its own cell; the porosity fits stand.
        const grainCell = w.core_gd ? fitCell(w.core_gd) : w.core_gd_note ? "not compared" : "—";
        for (const cell of [name, fitCell(w.core_phie), fitCell(w.core_phit), grainCell]) {
          const td = document.createElement("td");
          td.className = "sm-cell";
          td.textContent = cell;
          if (cell === "not compared" && w.core_gd_note) td.title = w.core_gd_note;
          tr.appendChild(td);
        }
        coreBody.appendChild(tr);
      }
      coreTable.appendChild(coreBody);
      resultBox.append(coreCap, coreTable);
    }

    const okWells = res.wells.filter((w) => !w.error).length;
    if (okWells > 0) {
      recordProcess(
        "Module",
        `SandiMin (${params.components.map((c) => c.name).join(", ")}) → ${res.outputs.join(", ")}`,
        applyWells.join(", "),
      );
      bumpDataVersion();
      setStatus(`SandiMin: wrote ${res.outputs.length} curves to ${okWells} well(s)`);
      // Reconstruction QC: for the first solved well, plot measured vs reconstructed per tool.
      if (reconCb.checked) {
        const firstOk = res.wells.find((w) => !w.error && w.rows_solved > 0);
        if (firstOk) {
          const prefix = (prefixInp.value.trim() || "SM").toUpperCase();
          detachRecon = await renderReconQc(resultBox, firstOk.well_id, prefix, params.tools, req.input_set ?? null);
        }
      }
    } else {
      setStatus("SandiMin: no well solved — check curves and endpoints");
    }
  });

  return {
    el: content,
    dispose: () => {
      window.clearTimeout(previewTimer);
      window.clearTimeout(dryTimer);
      detachRecon?.();
      unsubWell();
      scope.dispose();
    },
  };
}

/** Measured-vs-reconstructed QC for one well: for each active tool with a `<prefix>_<KEY>_REC`
 *  curve, plot (measured, reconstructed) points coloured by tool against the 1:1 line — points on
 *  the diagonal are a perfect reconstruction, scatter off it is the tool's incoherence. Returns a
 *  cleanup that detaches the canvas resize observer (null if nothing could be drawn). */
async function renderReconQc(
  host: HTMLElement,
  wellId: string,
  prefix: string,
  tools: { key: string; curve: string }[],
  inputSet: string | null,
): Promise<(() => void) | null> {
  // Curve-safe token matching the backend curve_token() (uppercase, non-alphanumeric → '_').
  const token = (s: string) =>
    s.trim().toUpperCase().replace(/[^A-Z0-9]/g, "_").replace(/^_+|_+$/g, "");
  const series: { label: string; meas: number[]; rec: number[] }[] = [];
  const leftOut: string[] = [];
  // Each curve whole and on its own depths, the read the log view makes. Not the plot's typed
  // read: these axes are each tool's own range and carry no unit, and that read refuses a log
  // whose unit token it cannot type. `class_curve` is the request's "do not thin this" switch.
  const whole = (curve_name: string, set_name?: string | null) => ({ curve_name, set_name: set_name || null, class_curve: true });
  for (const t of tools) {
    const input = t.curve.trim().toUpperCase();
    const recName = `${prefix}_${token(t.key)}_REC`;
    if (!input) continue;
    try {
      // The input is read from the log set the run named, where that is a delivered set that
      // holds it; otherwise by the name alone, as the run read it.
      let got = inputSet ? await getTrackData(wellId, [whole(input, inputSet), whole(recName)], 1).catch(() => []) : [];
      if (got.length < 2 || got[0].depth.length === 0) got = await getTrackData(wellId, [whole(input), whole(recName)], 1);
      const [measC, recC] = got;
      if (!measC || !recC || recC.depth.length === 0) {
        leftOut.push(`${t.key} (no rebuilt log)`);
        continue;
      }
      // Paired by depth, never by position: the two curves need not start at the same depth.
      const [meas, rec] = pairByDepth(measC.depth, measC.value, recC.depth, recC.value);
      if (meas.length > 0) series.push({ label: t.key, meas, rec });
      else leftOut.push(`${t.key} (no depth holds both the log and its rebuilt log)`);
    } catch (e) {
      leftOut.push(`${t.key} (${String((e as Error)?.message ?? e)})`);
    }
  }
  if (series.length === 0 && leftOut.length > 0) {
    const none = document.createElement("div");
    none.className = "sm-hint";
    none.textContent = `Reconstruction QC could not be drawn: ${leftOut.join("; ")}.`;
    host.appendChild(none);
  }
  if (series.length === 0) return null;

  const cap = document.createElement("div");
  cap.className = "mc-hist-caption";
  cap.textContent = "Reconstruction: measured against rebuilt, per tool";
  queueMicrotask(() => cap.after(paneNote("Each tool is put on its own range, measured and rebuilt together, so tools in different units share one square. The dashed line is a perfect fit; scatter off it is that tool's misfit.")));
  host.appendChild(cap);
  const canvas = document.createElement("canvas");
  canvas.className = "mc-hist plot-canvas sm-recon-plot";
  host.appendChild(canvas);
  if (leftOut.length > 0) {
    const part = document.createElement("div");
    part.className = "sm-hint";
    part.textContent = `Not in this plot: ${leftOut.join("; ")}.`;
    host.appendChild(part);
  }

  // Normalized ONCE, each tool over the range its measured AND reconstructed values share, so a
  // perfect fit lands on the diagonal and tools in very different units share one square.
  const points: ReconPoints[] = series.map((s) => {
    let lo = Infinity;
    let hi = -Infinity;
    for (const v of s.meas) {
      lo = Math.min(lo, v);
      hi = Math.max(hi, v);
    }
    for (const v of s.rec) {
      lo = Math.min(lo, v);
      hi = Math.max(hi, v);
    }
    const span = hi - lo || 1;
    return { label: s.label, x: s.meas.map((v) => (v - lo) / span), y: s.rec.map((v) => (v - lo) / span) };
  });

  const view: ViewportRef = { current: null };
  let plot: PlotCanvas | null = null;
  const draw = () => {
    plot = drawReconScatter(canvas, points, view.current);
  };
  draw();
  // The same plot every other pane has: Ctrl+wheel to zoom, drag to pan, double-click for the
  // full square again.
  const offZoom = attachZoomPan({ canvas, getPlot: () => plot, view, redraw: draw });
  const offResize = attachResizeRedraw(canvas, draw);
  return () => {
    offZoom();
    offResize();
  };
}

interface ReconPoints {
  label: string;
  x: number[];
  y: number[];
}

/** Per-tool measured-vs-reconstructed scatter on the shared plot canvas: the gridded plot area,
 *  the 1:1 line, one colour per tool, and the sample box (points drawn over points in all, with
 *  those past each limit of a zoomed view). */
function drawReconScatter(canvas: HTMLCanvasElement, points: ReconPoints[], view: Viewport | null): PlotCanvas {
  fitCanvasBackingStore(canvas);
  const plot = new PlotCanvas(
    canvas,
    { label: "measured (each tool on its own range)", min: view?.xMin ?? 0, max: view?.xMax ?? 1, log: false, invert: false },
    { label: "reconstructed", min: view?.yMin ?? 0, max: view?.yMax ?? 1, log: false, invert: false },
    { top: SAMPLE_BOX_TOP.xy },
  );
  plot.drawFrame();
  const d0 = Math.min(plot.x.min, plot.y.min);
  const d1 = Math.max(plot.x.max, plot.y.max);
  plot.drawLine([[d0, d0], [d1, d1]], plot.theme.warn, 1, [5, 4]);
  points.forEach((s, si) => plot.drawScatter(s.x, s.y, faciesColor(si), 1.8));
  plot.drawSampleBox(limitCounts(points.flatMap((s) => s.x), points.flatMap((s) => s.y), plot.x, plot.y));

  // The tools' colour key, in the top margin beside the sample box.
  const { ctx } = plot;
  ctx.save();
  ctx.font = canvasFont(plot.theme, 10, 400);
  ctx.textAlign = "left";
  let lx = plot.plotRect.x0;
  const ly = plot.margin.top - 8;
  for (let si = 0; si < points.length; si++) {
    ctx.fillStyle = faciesColor(si);
    ctx.fillRect(lx, ly - 8, 8, 8);
    ctx.fillStyle = plot.theme.text;
    ctx.fillText(points[si].label, lx + 11, ly);
    lx += 11 + ctx.measureText(points[si].label).width + 12;
  }
  ctx.restore();
  return plot;
}
