import {
  getCurveData,
  listComputedCatalog,
  listZones,
  runCutoffSweep,
  swMethodSpread,
  type ComputedCatalogEntry,
  type SmFluidProps,
  type SwSpreadResult,
  type WellSummary,
  type ZoneEntry,
} from "../ipc";
import { shownDepthLabel, toShownDepth } from "../depthUnitPref";
import { setFace } from "./icons";
import { appState } from "../state";
import { loadCutoffDefaults } from "./cutoffs";
import { formRow } from "./modal";
import { PARAM_SOURCE_TOPICS, withParamSources } from "./paramSources";
import {
  attachResizeRedraw,
  canvasFont,
  faciesColor,
  fitCanvasBackingStore,
  limitCounts,
  PlotCanvas,
  readTheme,
  SAMPLE_BOX_TOP,
} from "./plotCanvas";
import { type PlotContent } from "./plotCommon";

/** Results-QC dashboard (playbook #8) — the "does this interpretation hold together?" surface.
 *
 *  A per-zone QC scorecard (increment 2) plus a detail view (increment 3):
 *
 *   • **Sw-method spread** — the `sw_method_spread` backend: how far the canonical Archie,
 *     typed Simandoux, Indonesia, and Juhász equations (+ Waxman-Smits/dual-water when Qv/Swb exist)
 *     disagree over the zone. A wide spread means the
 *     model choice changes the answer — the classic fresh-water Mahakam-sand trap.
 *   • **Buckles / bulk-volume-water** — BVW = SWE·PHIE. In rock at irreducible saturation BVW is roughly
 *     constant; a high coefficient of variation flags either a genuine transition or an inconsistent Sw.
 *
 *  The detail view draws, for the selected zone, an **Sw-envelope track** (min/max band + each model,
 *  linked to `appState.hoverDepth`) and a **Buckles crossplot** (Sw vs PHIE with constant-BVW
 *  hyperbolae), and exports the whole scorecard to CSV. Traffic-light and plot colours come from the
 *  theme (`--accent` ok / `--accent2` caution / `--warn` alert) — never hard-coded red/green — so the
 *  panel follows light/dark/branded skins.
 *
 *  Three rollup rows aggregate the sibling analyses so each zone reads as one verdict:
 *   • **Recon incoherence** — mean/max of a SandiMin `*_RECON` curve (Quanti.Elan incoherence): do the
 *     solved volumes rebuild the measured logs? (#2)
 *   • **MC uncertainty** — mean P50 and the LOW–HIGH band of the persisted `MC_<curve>_LOW/_P50/_HIGH`
 *     curves: how wide is the input-uncertainty envelope? (#1)
 *   • **Cutoff sensitivity** — a live `run_cutoff_sweep` nudging the PHIE≥ cutoff by ±0.02 v/v: is net
 *     pay robust to the cutoff, or does a small change move the number?
 *  Each degrades to a grey "na — run X first" row (never a silent pass) when its source curves are absent. */

type CheckStatus = "ok" | "warn" | "alert" | "na";

/** Coefficient-of-variation thresholds for the Buckles BVW check (heuristic prompts, not physics). */
const BVW_CV_OK = 0.15;
const BVW_CV_WARN = 0.3;
/** Fraction-of-divergent-depths thresholds for the Sw-spread check. */
const SPREAD_FRAC_OK = 0.1;
const SPREAD_FRAC_WARN = 0.4;
/** Mean σ-incoherence thresholds for the SandiMin reconstruction (`*_RECON`) check (heuristic). */
const RECON_MEAN_OK = 1.0;
const RECON_MEAN_WARN = 2.0;
/** Relative LOW–HIGH band (band ÷ |P50|) thresholds for the Monte-Carlo uncertainty check. */
const MC_REL_OK = 0.15;
const MC_REL_WARN = 0.35;
/** Fractional net-pay move for a ±0.02 v/v PHIE-cutoff nudge — the cutoff-sensitivity thresholds. */
const CUT_SENS_OK = 0.15;
const CUT_SENS_WARN = 0.4;
/** Canonical equation-id draw order → stable colour per model across zones. */
const MODEL_ORDER = [
  "archie_total",
  "simandoux_bardon_pied",
  "simandoux_modified_slb",
  "indonesia",
  "juhasz",
  "waxman_smits",
  "dual_water_nonlinear",
];

interface BucklesResult {
  status: CheckStatus;
  detail: string;
  tooltip: string;
  /** Finite SWE / PHIE pairs for the crossplot, and their BVW mean / CV / count. */
  swe: number[];
  phie: number[];
  mean: number;
  cv: number;
  n: number;
}

interface ReconResult {
  status: CheckStatus;
  detail: string;
  tooltip: string;
  curve: string | null;
  mean: number;
  max: number;
  fracGt2: number;
  n: number;
}

interface McResultRow {
  status: CheckStatus;
  detail: string;
  tooltip: string;
  key: string | null;
  p50: number;
  band: number;
  rel: number;
  n: number;
}

interface CutoffResultRow {
  status: CheckStatus;
  detail: string;
  tooltip: string;
  property: string;
  net: number;
  sens: number;
  peak: number;
}

interface ZoneDatum {
  name: string;
  top: number | null;
  base: number | null;
  spread: SwSpreadResult | null;
  spreadErr: string | null;
  buckles: BucklesResult;
  recon: ReconResult;
  mc: McResultRow;
  cutoff: CutoffResultRow;
  el: HTMLElement;
}

function modelColor(name: string): string {
  const i = MODEL_ORDER.indexOf(name);
  return faciesColor(i >= 0 ? i : MODEL_ORDER.length);
}

// SB-CUT-016: absent-capable, so a cut-off with no value opens blank instead of showing "null".
function numInput(value: number | null, step = "any", width = "5.5em"): HTMLInputElement {
  const i = document.createElement("input");
  i.className = "form-control";
  i.type = "number";
  i.step = step;
  i.style.width = width;
  i.value = typeof value === "number" && Number.isFinite(value) ? String(value) : "";
  return i;
}

function num(input: HTMLInputElement, fallback: number): number {
  const v = parseFloat(input.value);
  return Number.isFinite(v) ? v : fallback;
}

/** Redundant status coding for the traffic-light rows — reuses processingPanel's proven glyph set
 *  plus a screen-reader word, so a verdict is never carried by colour alone. The status colours map
 *  to the brand `--accent`/`--accent2`/`--warn` tokens, which on the shipped skins make a pass read
 *  as an alarm (Halliburton red) or a warn read as a pass (default olive `--accent2`); a glyph keeps
 *  every row legible in any palette and to colour-vision-deficient readers. */
const CHECK_GLYPH: Record<CheckStatus, string> = { ok: "✓", warn: "⚠", alert: "✗", na: "–" };
const CHECK_WORD: Record<CheckStatus, string> = { ok: "pass", warn: "warning", alert: "fail", na: "not run" };

/** A traffic-light check row: status glyph + label + detail, with the full notes trail as a tooltip. */
function checkRow(status: CheckStatus, label: string, detail: string, tooltip?: string): HTMLElement {
  const row = document.createElement("div");
  row.className = "rqc-check";
  const dot = document.createElement("span");
  dot.className = `rqc-dot rqc-dot-${status}`;
  dot.textContent = CHECK_GLYPH[status];
  dot.setAttribute("role", "img");
  dot.setAttribute("aria-label", CHECK_WORD[status]);
  const name = document.createElement("span");
  name.className = "rqc-check-label";
  name.textContent = label;
  const det = document.createElement("span");
  det.className = "rqc-check-detail";
  det.textContent = detail;
  if (tooltip) row.title = tooltip;
  row.append(dot, name, det);
  return row;
}

/** BVW = SWE·PHIE over a depth window, aligned by index (both curves share the well grid). */
async function computeBuckles(wellId: string, dmin: number | null, dmax: number | null): Promise<BucklesResult> {
  const empty = (status: CheckStatus, detail: string, tooltip: string): BucklesResult => ({
    status, detail, tooltip, swe: [], phie: [], mean: NaN, cv: NaN, n: 0,
  });
  let series;
  try {
    series = await getCurveData(wellId, ["SWE", "PHIE"], dmin, dmax);
  } catch (err) {
    return empty("na", "curve fetch failed", String(err));
  }
  const swe = series.find((s) => s.curve_name.toUpperCase() === "SWE");
  const phie = series.find((s) => s.curve_name.toUpperCase() === "PHIE");
  if (!swe || !phie) return empty("na", "no SWE/PHIE curve", "Buckles needs both SWE and PHIE.");
  if (swe.value.length !== phie.value.length) {
    return empty("na", "SWE/PHIE grids differ", "The two curves are not on the same depth grid.");
  }
  const sArr: number[] = [];
  const pArr: number[] = [];
  const bvw: number[] = [];
  for (let i = 0; i < swe.value.length; i++) {
    const s = swe.value[i];
    const p = phie.value[i];
    if (Number.isFinite(s) && Number.isFinite(p)) {
      sArr.push(s);
      pArr.push(p);
      bvw.push(s * p);
    }
  }
  if (bvw.length < 5) return empty("na", "too few samples", `only ${bvw.length} finite SWE·PHIE pairs`);
  const mean = bvw.reduce((a, b) => a + b, 0) / bvw.length;
  const variance = bvw.reduce((a, b) => a + (b - mean) * (b - mean), 0) / bvw.length;
  const cv = mean > 0 ? Math.sqrt(variance) / mean : Infinity;
  const status: CheckStatus = cv <= BVW_CV_OK ? "ok" : cv <= BVW_CV_WARN ? "warn" : "alert";
  const detail = `BVW ${mean.toFixed(3)} · CV ${(cv * 100).toFixed(0)}% · n=${bvw.length}`;
  const tooltip =
    status === "ok"
      ? "BVW is tight — consistent with a single irreducible saturation."
      : "BVW varies across the zone — a genuine transition (expected) or an inconsistent Sw. Check the Buckles crossplot.";
  return { status, detail, tooltip, swe: sArr, phie: pArr, mean, cv, n: bvw.length };
}

/** Traffic-light + detail for the Sw-method spread result. */
function spreadCheck(spread: SwSpreadResult): { status: CheckStatus; detail: string; tooltip: string } {
  const models = spread.methods.map((m) => m.name).join(", ");
  if (spread.methods.length < 2 || spread.n_samples === 0) {
    return { status: "na", detail: `${spread.methods.length} model(s) — not comparable`, tooltip: spread.notes.join("\n") };
  }
  const frac = spread.frac_divergent ?? 0;
  const status: CheckStatus = frac <= SPREAD_FRAC_OK ? "ok" : frac <= SPREAD_FRAC_WARN ? "warn" : "alert";
  const mean = spread.mean_spread ?? NaN;
  const max = spread.max_spread ?? NaN;
  const worstAt = Number.isFinite(spread.max_spread_depth ?? NaN)
    ? ` @ ${toShownDepth(spread.max_spread_depth ?? 0).toFixed(0)} ${shownDepthLabel()}`
    : "";
  const detail = `mean ${mean.toFixed(3)} · max ${max.toFixed(3)}${worstAt} · ${(frac * 100).toFixed(0)}% divergent`;
  return { status, detail, tooltip: `Models: ${models}\n${spread.notes.join("\n")}` };
}

// ---- Rollup rows (aggregate the sibling analyses) --------------------------------------------

/** The most-recently-created `*_RECON` incoherence curve on the well, if any (created_at ISO sorts
 *  lexically, so the newest SandiMin run wins). */
function pickRecon(catalog: ComputedCatalogEntry[]): string | null {
  const recon = catalog.filter((e) => e.curve_name.toUpperCase().endsWith("_RECON"));
  if (!recon.length) return null;
  recon.sort((a, b) => (b.created_at ?? "").localeCompare(a.created_at ?? ""));
  return recon[0].curve_name;
}

/** The output key (PHIE / SWE / VSH) that has a persisted MC P50 + at least one LOW/HIGH bound. */
function pickMcKey(catalog: ComputedCatalogEntry[]): string | null {
  const has = (name: string) => catalog.some((e) => e.curve_name.toUpperCase() === name);
  for (const key of ["PHIE", "SWE", "VSH"]) {
    if (has(`MC_${key}_P50`) && (has(`MC_${key}_LOW`) || has(`MC_${key}_HIGH`))) return key;
  }
  return null;
}

/** Recon-incoherence rollup: mean/max of the σ-weighted `*_RECON` residual over the zone. RECON ≈ 0
 *  means the solved volumes rebuild the logs; a high mean means an endpoint or a missing component is
 *  off. Read-only — aggregates a curve a prior SandiMin (recon-QC) run already wrote. */
async function computeRecon(
  wellId: string,
  reconCurve: string | null,
  dmin: number | null,
  dmax: number | null,
): Promise<ReconResult> {
  const empty = (status: CheckStatus, detail: string, tooltip: string): ReconResult => ({
    status, detail, tooltip, curve: reconCurve, mean: NaN, max: NaN, fracGt2: NaN, n: 0,
  });
  if (!reconCurve) {
    return empty("na", "run SandiMin recon QC first", "No *_RECON curve on this well. Run SandiMin with Reconstruction QC on, then Recompute.");
  }
  let series;
  try {
    series = await getCurveData(wellId, [reconCurve], dmin, dmax);
  } catch (err) {
    return empty("na", "curve fetch failed", String(err));
  }
  const s = series.find((x) => x.curve_name.toUpperCase() === reconCurve.toUpperCase());
  if (!s) return empty("na", "curve not found", `${reconCurve} is not present over this interval.`);
  let sum = 0;
  let n = 0;
  let max = 0;
  let gt2 = 0;
  for (let i = 0; i < s.value.length; i++) {
    const v = s.value[i];
    if (!Number.isFinite(v)) continue;
    const a = Math.abs(v);
    sum += a;
    n++;
    if (a > max) max = a;
    if (a > 2) gt2++;
  }
  if (n < 5) return empty("na", "too few samples", `only ${n} finite ${reconCurve} samples over this interval`);
  const mean = sum / n;
  const fracGt2 = gt2 / n;
  const status: CheckStatus = mean <= RECON_MEAN_OK ? "ok" : mean <= RECON_MEAN_WARN ? "warn" : "alert";
  const detail = `${reconCurve}: mean ${mean.toFixed(2)}σ · max ${max.toFixed(1)}σ · ${(fracGt2 * 100).toFixed(0)}% >2σ · n=${n}`;
  const tooltip =
    status === "ok"
      ? `The solved volumes rebuild the measured logs within ~1σ — the mineral model is coherent here. (A near-zero incoherence can also mean an exactly-determined model — dof 0 — that cannot be validated; check the SandiMin dof note.)`
      : `The solved volumes miss the measured logs by >1σ on average — a wrong endpoint or a missing component is likely over this interval. Inspect the ${reconCurve.replace(/_RECON$/i, "")}_*_DIF residual tracks.`;
  return { status, detail, tooltip, curve: reconCurve, mean, max, fracGt2, n };
}

/** Monte-Carlo uncertainty rollup: mean P50 and the mean LOW–HIGH band of the persisted per-sample
 *  MC curves for the chosen output key, and the band as a fraction of |P50|. Read-only — aggregates
 *  curves a prior Monte-Carlo (persist) run already wrote. */
async function computeMc(
  wellId: string,
  mcKey: string | null,
  dmin: number | null,
  dmax: number | null,
): Promise<McResultRow> {
  const empty = (status: CheckStatus, detail: string, tooltip: string): McResultRow => ({
    status, detail, tooltip, key: mcKey, p50: NaN, band: NaN, rel: NaN, n: 0,
  });
  if (!mcKey) {
    return empty("na", "run Monte Carlo (persist) first", "No MC_<curve>_LOW/_P50/_HIGH curves on this well. Run Monte Carlo with Persist curves on, then Recompute.");
  }
  const lo = `MC_${mcKey}_LOW`;
  const mid = `MC_${mcKey}_P50`;
  const hi = `MC_${mcKey}_HIGH`;
  let series;
  try {
    series = await getCurveData(wellId, [lo, mid, hi], dmin, dmax);
  } catch (err) {
    return empty("na", "curve fetch failed", String(err));
  }
  const find = (name: string) => series.find((x) => x.curve_name.toUpperCase() === name);
  const sLo = find(lo);
  const sMid = find(mid);
  const sHi = find(hi);
  if (!sMid || (!sLo && !sHi)) return empty("na", "MC curves missing", `${mid} plus a LOW/HIGH bound are needed over this interval.`);
  let sumP50 = 0;
  let sumBand = 0;
  let n = 0;
  const len = sMid.value.length;
  for (let i = 0; i < len; i++) {
    const m = sMid.value[i];
    if (!Number.isFinite(m)) continue;
    const l = sLo ? sLo.value[i] : NaN;
    const h = sHi ? sHi.value[i] : NaN;
    let band = NaN;
    if (Number.isFinite(l) && Number.isFinite(h)) band = h - l;
    else if (Number.isFinite(h)) band = 2 * (h - m); // one-sided fallback → symmetric estimate
    else if (Number.isFinite(l)) band = 2 * (m - l);
    if (!Number.isFinite(band)) continue;
    sumP50 += m;
    sumBand += Math.abs(band);
    n++;
  }
  if (n < 5) return empty("na", "too few samples", `only ${n} finite MC ${mcKey} samples over this interval`);
  const p50 = sumP50 / n;
  const band = sumBand / n;
  const rel = p50 !== 0 ? band / Math.abs(p50) : Infinity;
  const status: CheckStatus = rel <= MC_REL_OK ? "ok" : rel <= MC_REL_WARN ? "warn" : "alert";
  const detail = `${mcKey} P50 ${p50.toFixed(3)} · P10–P90 band ${band.toFixed(3)} (${(rel * 100).toFixed(0)}%) · n=${n}`;
  const tooltip =
    `Mean P50 with the mean LOW–HIGH spread (the MC run's low/high percentiles, default P10/P90).\n` +
    (status === "ok"
      ? "A tight band — the volumetrics are robust to input uncertainty here."
      : "A wide band — the interval carries real input-uncertainty; carry the P10/P90 through to reserves rather than a single number.");
  return { status, detail, tooltip, key: mcKey, p50, band, rel, n };
}

/** Cutoff-sensitivity rollup: a live PHIE-cutoff sweep, measuring the fractional net-pay move for a
 *  ±0.02 v/v nudge of the porosity cutoff around its operating value. A steep response means the pay
 *  number hinges on the cutoff choice. Read-only (no curves written). */
async function computeCutoff(
  wellId: string,
  zoneName: string | null,
  vshMax: number | null,
  phieMin: number | null,
  sweMax: number | null,
): Promise<CutoffResultRow> {
  const empty = (status: CheckStatus, detail: string, tooltip: string): CutoffResultRow => ({
    status, detail, tooltip, property: "PHIE", net: NaN, sens: NaN, peak: NaN,
  });
  // SB-CUT-016: this probe sweeps ±0.02 AROUND the operating PHIE cutoff. With no cutoff set
  // there is no centre to sweep around, so it says so rather than inventing one.
  if (phieMin === null) {
    return empty(
      "na",
      "no PHIE cutoff set",
      "The cutoff-sensitivity probe sweeps around your operating PHIE cutoff. Set one above and " +
        "it will run — SandiBumi ships no cutoff value of its own.",
    );
  }
  const held = (v: number | null, d = 2) => (v === null ? "unfiltered" : v.toFixed(d));
  const half = 0.04;
  const sweepLo = Math.max(0, phieMin - half);
  const sweepHi = phieMin + half;
  let res;
  try {
    res = await runCutoffSweep(
      {
        well_ids: [wellId],
        property: "PHIE",
        // SB-CUT-019: the probe's cut-offs are held in v/v and travel with that unit.
        vsh_max: vshMax === null ? null : { value: vshMax, unit: "v/v" },
        phie_min: { value: phieMin, unit: "v/v" },
        swe_max: sweMax === null ? null : { value: sweMax, unit: "v/v" },
        perm_min: null,
        sweep_min: sweepLo,
        sweep_max: sweepHi,
        steps: 9,
        metric: "NET",
        zone: zoneName,
        dst_dataset: null,
      },
      { kind: "explicit", well_ids: [wellId] },
    );
  } catch (err) {
    return empty("na", "sweep failed", String(err));
  }
  const s = res.series[0];
  if (!s || s.cutoffs.length < 3) return empty("na", "no sweep data", "The cutoff sweep returned no net-pay series for this interval.");
  const nearest = (target: number): number => {
    let bi = 0;
    let bd = Infinity;
    for (let i = 0; i < s.cutoffs.length; i++) {
      const d = Math.abs(s.cutoffs[i] - target);
      if (d < bd) {
        bd = d;
        bi = i;
      }
    }
    return bi;
  };
  const net = s.values[nearest(phieMin)];
  const vLo = s.values[nearest(phieMin - 0.02)];
  const vHi = s.values[nearest(phieMin + 0.02)];
  if (!Number.isFinite(net) || net <= 0) {
    return empty("na", "no net pay at cutoff", "Net pay is zero or undefined at the operating PHIE cutoff — no sensitivity to report.");
  }
  const dNet = Math.abs((Number.isFinite(vHi) ? vHi : net) - (Number.isFinite(vLo) ? vLo : net));
  const sens = net > 0 ? dNet / net : Infinity;
  const status: CheckStatus = sens <= CUT_SENS_OK ? "ok" : sens <= CUT_SENS_WARN ? "warn" : "alert";
  // Net pay is a THICKNESS in the project's own unit; the `m` here was hard-coded, so a 100 ft
  // net read `NET 100.0 m`. The sensitivity beside it is a ratio and is unaffected.
  const detail = `NET ${toShownDepth(net).toFixed(1)} ${shownDepthLabel()} @ PHIE≥${phieMin.toFixed(2)} · ±0.02φ → ±${(sens * 100).toFixed(0)}% net`;
  const tooltip =
    `Sweeping the PHIE≥ cutoff by ±0.02 v/v around ${phieMin.toFixed(2)} (VSH≤${held(vshMax)}, SWE≤${held(sweMax)} held) moves net pay by ${(sens * 100).toFixed(0)}%.\n` +
    (status === "ok"
      ? "Pay is robust to the porosity cutoff here."
      : "Pay is sensitive to the cutoff — a small φ-cutoff change moves the number; justify the cutoff or report a range.");
  return { status, detail, tooltip, property: "PHIE", net, sens, peak: s.peak };
}

// ---- CSV -------------------------------------------------------------------------------------

function csvCell(v: string | number | null): string {
  if (v === null || v === undefined || (typeof v === "number" && !Number.isFinite(v))) return "";
  const s = typeof v === "number" ? String(v) : v;
  return /[",\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
}

function scorecardCsv(well: WellSummary, zones: ZoneDatum[]): string {
  const csvUnit = shownDepthLabel();
  /** A length for the CSV, converted like every other value the user READS. `null` stays null. */
  const csvDepth = (v: number | null | undefined): number | null =>
    v === null || v === undefined || !Number.isFinite(v) ? null : toShownDepth(v);
  const header = [
    // The four LENGTH columns name their unit and carry the same converted value the panel
    // shows, so a scorecard and its export cannot disagree. `cutoff_net_m` was the only one that
    // named a unit at all and it named the wrong one on a foot project; `top`, `base` and
    // `max_spread_depth` named none, which is not better - a reader cannot tell 1000 ft from
    // 1000 m. Everything else here is a ratio, a count or a sigma and is unit-free.
    "well", "zone", `top_${csvUnit}`, `base_${csvUnit}`, "models", "mean_spread", "max_spread",
    `max_spread_depth_${csvUnit}`,
    "frac_divergent", "bvw_mean", "bvw_cv", "bvw_n",
    "recon_curve", "recon_mean_sigma", "recon_max_sigma", "recon_frac_gt2",
    "mc_key", "mc_p50", "mc_band", "mc_rel_band",
    "cutoff_property", `cutoff_net_${csvUnit}`, "cutoff_sens_frac", "cutoff_peak",
  ];
  const lines = [header.join(",")];
  for (const z of zones) {
    const s = z.spread;
    lines.push(
      [
        csvCell(well.well_name), csvCell(z.name), csvCell(csvDepth(z.top)), csvCell(csvDepth(z.base)),
        csvCell(s ? s.methods.map((m) => m.name).join(" | ") : z.spreadErr ?? ""),
        csvCell(s?.mean_spread ?? null), csvCell(s?.max_spread ?? null), csvCell(csvDepth(s?.max_spread_depth)),
        csvCell(s?.frac_divergent ?? null), csvCell(z.buckles.mean), csvCell(z.buckles.cv), csvCell(z.buckles.n),
        csvCell(z.recon.curve), csvCell(z.recon.mean), csvCell(z.recon.max), csvCell(z.recon.fracGt2),
        csvCell(z.mc.key), csvCell(z.mc.p50), csvCell(z.mc.band), csvCell(z.mc.rel),
        csvCell(z.cutoff.property), csvCell(csvDepth(z.cutoff.net)), csvCell(z.cutoff.sens), csvCell(z.cutoff.peak),
      ].join(","),
    );
  }
  return lines.join("\n");
}

function downloadCsv(filename: string, text: string): void {
  const blob = new Blob([text], { type: "text/csv;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  URL.revokeObjectURL(url);
}

// ---- Plots -----------------------------------------------------------------------------------

/** Sw-envelope track: depth (Y, inverted) vs Sw (X), a min/max band, one line per model, and a marker
 *  at the crosshair depth. */
function drawEnvelope(canvas: HTMLCanvasElement, spread: SwSpreadResult | null): void {
  fitCanvasBackingStore(canvas);
  const theme = readTheme(canvas);
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  const depthLabel = `Depth (${shownDepthLabel()})`;
  if (!spread || spread.depth.length < 2) {
    // clear + hint
    const pc = new PlotCanvas(canvas, { label: "Sw", min: 0, max: 1, log: false, invert: false }, { label: depthLabel, min: 0, max: 1, log: false, invert: true });
    pc.drawFrame();
    return;
  }
  // Converted ONCE, here, so every axis bound, band vertex, model line and the crosshair below
  // all live in the same space. Converting the axis and leaving one consumer on stored depths
  // would put the crosshair at the wrong sand rather than produce an obvious error.
  const depths = spread.depth.map(toShownDepth);
  let dMin = Infinity;
  let dMax = -Infinity;
  for (const d of depths) {
    if (Number.isFinite(d)) {
      dMin = Math.min(dMin, d);
      dMax = Math.max(dMax, d);
    }
  }
  if (!(dMax > dMin)) dMax = dMin + 1;
  const pc = new PlotCanvas(
    canvas,
    { label: "Sw (v/v)", min: 0, max: 1, log: false, invert: false },
    { label: depthLabel, min: dMin, max: dMax, log: false, invert: true },
  );
  pc.drawFrame();

  // min/max envelope band
  const r = pc.plotRect;
  const idx: number[] = [];
  for (let i = 0; i < depths.length; i++) {
    if (Number.isFinite(depths[i]) && Number.isFinite(spread.sw_min[i] ?? NaN) && Number.isFinite(spread.sw_max[i] ?? NaN)) idx.push(i);
  }
  if (idx.length >= 2) {
    ctx.save();
    ctx.beginPath();
    ctx.rect(r.x0, r.y0, r.w, r.h);
    ctx.clip();
    ctx.beginPath();
    idx.forEach((i, k) => {
      const [px, py] = pc.toPx(spread.sw_min[i] as number, depths[i]);
      if (k === 0) ctx.moveTo(px, py);
      else ctx.lineTo(px, py);
    });
    for (let k = idx.length - 1; k >= 0; k--) {
      const i = idx[k];
      const [px, py] = pc.toPx(spread.sw_max[i] as number, depths[i]);
      ctx.lineTo(px, py);
    }
    ctx.closePath();
    ctx.globalAlpha = 0.16;
    ctx.fillStyle = theme.accent;
    ctx.fill();
    ctx.globalAlpha = 1;
    ctx.restore();
  }

  // one line per model
  for (const m of spread.methods) {
    const pts: [number, number][] = [];
    for (let i = 0; i < depths.length; i++) {
      const v = m.values[i];
      if (v !== null && Number.isFinite(v) && Number.isFinite(depths[i])) pts.push([v, depths[i]]);
    }
    pc.drawLine(pts, modelColor(m.name), 1.3);
  }

  // crosshair depth marker (horizontal)
  // `hoverDepth` is broadcast in STORED units by the log view, so it converts like the rest.
  const hoverStored = appState.hoverDepth.get();
  const hd = hoverStored === null ? null : toShownDepth(hoverStored);
  if (hd !== null && hd >= dMin && hd <= dMax) {
    const [, py] = pc.toPx(0, hd);
    ctx.save();
    ctx.strokeStyle = theme.warn;
    ctx.lineWidth = 1.2;
    ctx.setLineDash([4, 3]);
    ctx.beginPath();
    ctx.moveTo(r.x0, py);
    ctx.lineTo(r.x0 + r.w, py);
    ctx.stroke();
    ctx.restore();
  }
}

/** Buckles crossplot: Sw (X) vs PHIE (Y), scatter + constant-BVW hyperbolae (Sw·φ = const). */
function drawBucklesPlot(canvas: HTMLCanvasElement, b: BucklesResult): void {
  fitCanvasBackingStore(canvas);
  const theme = readTheme(canvas);
  let phiMax = 0.4;
  for (const p of b.phie) if (Number.isFinite(p)) phiMax = Math.max(phiMax, p);
  phiMax = Math.min(0.6, Math.ceil(phiMax * 10) / 10);
  const pc = new PlotCanvas(
    canvas,
    { label: "Sw (v/v)", min: 0, max: 1, log: false, invert: false },
    { label: "PHIE (v/v)", min: 0, max: phiMax, log: false, invert: false },
    { top: SAMPLE_BOX_TOP.xy },
  );
  pc.drawFrame();
  // The axes are fixed (Sw 0 to 1, PHIE to at most 0.6), so a saturation above one or a porosity
  // past the top is off the plot: the sample box says how many.
  pc.drawSampleBox(limitCounts(b.swe, b.phie, pc.x, pc.y));

  // constant bulk-volume-water hyperbolae φ = BVW / Sw
  for (const bvw of [0.02, 0.04, 0.06, 0.08, 0.1]) {
    const pts: [number, number][] = [];
    for (let sw = bvw / phiMax; sw <= 1.0001; sw += 0.01) {
      const phi = bvw / Math.min(sw, 1);
      if (phi <= phiMax) pts.push([Math.min(sw, 1), phi]);
    }
    pc.drawLine(pts, theme.grid, 1, [3, 3]);
    if (pts.length) {
      const ctx = pc.ctx;
      const [px, py] = pc.toPx(pts[0][0], pts[0][1]);
      ctx.save();
      ctx.fillStyle = theme.text;
      ctx.font = canvasFont(theme, 9);
      ctx.textAlign = "left";
      ctx.fillText(bvw.toFixed(2), px + 2, py + 9);
      ctx.restore();
    }
  }
  pc.drawScatter(b.swe, b.phie, undefined, 2.0);
}

export async function buildResultsQcContent(
  well: WellSummary,
  setStatus: (text: string) => void,
): Promise<PlotContent> {
  const content = document.createElement("div");
  content.className = "results-qc";

  // ---- Sw parameters (editable defaults; the user confirms them — nothing fabricated) ----
  const controls = document.createElement("div");
  controls.className = "rqc-controls";
  const rwIn = numInput(0.1, "0.0001");
  const rwTIn = numInput(75);
  const ftIn = numInput(210);
  const mIn = numInput(2, "0.01");
  const nIn = numInput(2, "0.01");
  const rshIn = numInput(4, "0.1");
  const aIn = numInput(1, "0.1");
  const divIn = numInput(0.1, "0.01");
  // Operating cutoffs for the cutoff-sensitivity probe (the user confirms them — nothing fabricated).
  // Seed from the one shared cutoff source so this probe centres on the same PHIE/SWE the pay summary
  // and Monte Carlo use — it previously hard-coded PHIE ≥ 0.08 / SWE ≤ 0.5 against their 0.1 / 0.6.
  const cuts = await loadCutoffDefaults();
  const vshMaxIn = numInput(cuts.vsh_max, "0.01");
  const phieMinIn = numInput(cuts.phie_min, "0.01");
  const sweMaxIn = numInput(cuts.swe_max, "0.01");
  controls.append(
    formRow("Rw", withParamSources(rwIn, PARAM_SOURCE_TOPICS.formationWaterResistivity)),
    formRow("Rw °F", rwTIn),
    formRow("Form °F", ftIn),
    formRow("m", withParamSources(mIn, PARAM_SOURCE_TOPICS.archieM)),
    formRow("n", withParamSources(nIn, PARAM_SOURCE_TOPICS.archieN)),
    formRow("Rsh", withParamSources(rshIn, PARAM_SOURCE_TOPICS.shaleResistivity)),
    formRow("a", withParamSources(aIn, PARAM_SOURCE_TOPICS.archieA)),
    formRow("Diverge", divIn),
    formRow("VSH≤", withParamSources(vshMaxIn, PARAM_SOURCE_TOPICS.cutoffVshMax)),
    formRow("PHIE≥", withParamSources(phieMinIn, PARAM_SOURCE_TOPICS.cutoffPhieMin)),
    formRow("SWE≤", withParamSources(sweMaxIn, PARAM_SOURCE_TOPICS.cutoffSweMax)),
  );
  const runBtn = document.createElement("button");
  runBtn.className = "btn btn-accent rqc-run";
  runBtn.textContent = "Recompute";
  const csvBtn = document.createElement("button");
  csvBtn.className = "plot-export-btn rqc-csv";
  setFace(csvBtn, "icon:download CSV");
  csvBtn.title = "Export the per-zone scorecard as CSV";
  controls.append(runBtn, csvBtn);
  content.append(controls);

  const statusLine = document.createElement("div");
  statusLine.className = "rqc-status";
  content.append(statusLine);

  const body = document.createElement("div");
  body.className = "rqc-body";
  content.append(body);

  // ---- detail view (Sw-envelope track + Buckles crossplot for one zone) ----
  const detail = document.createElement("div");
  detail.className = "rqc-detail";
  const detailControls = document.createElement("div");
  detailControls.className = "rqc-detail-controls";
  const zoneSel = document.createElement("select");
  zoneSel.className = "form-control";
  detailControls.append(formRow("Detail zone", zoneSel));
  const legend = document.createElement("div");
  legend.className = "rqc-legend";
  detailControls.append(legend);
  detail.append(detailControls);
  const plots = document.createElement("div");
  plots.className = "rqc-plots";
  const envWrap = document.createElement("div");
  envWrap.className = "rqc-plot";
  const envTitle = document.createElement("div");
  envTitle.className = "rqc-plot-title";
  envTitle.textContent = "Sw-method envelope";
  const envCanvas = document.createElement("canvas");
  envCanvas.className = "plot-canvas rqc-canvas";
  envWrap.append(envTitle, envCanvas);
  const buckWrap = document.createElement("div");
  buckWrap.className = "rqc-plot";
  const buckTitle = document.createElement("div");
  buckTitle.className = "rqc-plot-title";
  buckTitle.textContent = "Buckles (Sw vs PHIE)";
  const buckCanvas = document.createElement("canvas");
  buckCanvas.className = "plot-canvas rqc-canvas";
  buckWrap.append(buckTitle, buckCanvas);
  plots.append(envWrap, buckWrap);
  detail.append(plots);
  content.append(detail);

  const fluid = (): SmFluidProps => {
    const rw = num(rwIn, 0.1);
    const rwT = num(rwTIn, 75);
    return {
      rw,
      rw_temp_f: rwT,
      rmf: rw, // filtrate props do not affect the Sw envelope (virgin-zone conductivities only)
      rmf_temp_f: rwT,
      ftemp_f: num(ftIn, 210),
      m: num(mIn, 2),
      n: num(nIn, 2),
      mud_type: "WATER",
      rsh: num(rshIn, 4),
      archie_a: num(aIn, 1),
    };
  };

  let zoneData: ZoneDatum[] = [];

  const selectedZone = (): ZoneDatum | undefined => zoneData.find((z) => z.name === zoneSel.value);

  const rebuildLegend = () => {
    legend.textContent = "";
    const z = selectedZone();
    const models = z?.spread?.methods ?? [];
    for (const m of models) {
      const item = document.createElement("span");
      item.className = "rqc-legend-item";
      const sw = document.createElement("span");
      sw.className = "rqc-swatch";
      sw.style.background = modelColor(m.name);
      item.append(sw, document.createTextNode(m.name));
      legend.append(item);
    }
    const bandNote = document.createElement("span");
    bandNote.className = "rqc-legend-note";
    bandNote.textContent = "shaded = min–max envelope · dashed = constant BVW";
    legend.append(bandNote);
  };

  const drawDetail = () => {
    const z = selectedZone();
    drawEnvelope(envCanvas, z?.spread ?? null);
    drawBucklesPlot(buckCanvas, z?.buckles ?? { status: "na", detail: "", tooltip: "", swe: [], phie: [], mean: NaN, cv: NaN, n: 0 });
    rebuildLegend();
  };

  zoneSel.addEventListener("change", drawDetail);

  const compute = async () => {
    runBtn.disabled = true;
    statusLine.textContent = "Computing QC checks…";
    body.textContent = "";
    zoneData = [];

    let zones: ZoneEntry[] = [];
    try {
      zones = await listZones(well.well_id);
    } catch {
      zones = [];
    }
    const targets: { name: string; top: number | null; base: number | null }[] = zones.length
      ? zones.map((z) => ({ name: z.zone_name, top: z.top_depth, base: z.bottom_depth }))
      : [{ name: "All depth", top: null, base: null }];

    const divThreshold = num(divIn, 0.1);
    const f = fluid();
    let flagged = 0;

    // Discover the sibling analyses' persisted curves once (well-level), then aggregate per zone.
    let catalog: ComputedCatalogEntry[] = [];
    try {
      catalog = await listComputedCatalog(well.well_id);
    } catch {
      catalog = [];
    }
    const reconCurve = pickRecon(catalog);
    const mcKey = pickMcKey(catalog);
    // SB-CUT-016: a blank box is ABSENT, and the saved project default may itself be absent.
    const cutOf = (i: HTMLInputElement, saved: number | null): number | null => {
      const v = parseFloat(i.value);
      return Number.isFinite(v) ? v : saved;
    };
    const vshMax = cutOf(vshMaxIn, cuts.vsh_max);
    const phieMin = cutOf(phieMinIn, cuts.phie_min);
    const sweMax = cutOf(sweMaxIn, cuts.swe_max);

    for (const t of targets) {
      const card = document.createElement("div");
      card.className = "rqc-card";
      const head = document.createElement("div");
      head.className = "rqc-card-head";
      head.textContent =
        t.top !== null && t.base !== null ? `${t.name} (${t.top.toFixed(0)}–${t.base.toFixed(0)} m)` : t.name;
      card.append(head);

      let spread: SwSpreadResult | null = null;
      let spreadErr: string | null = null;
      try {
        spread = await swMethodSpread({
          well_id: well.well_id,
          depth_min: t.top,
          depth_max: t.base,
          fluid: f,
          divergence_threshold: divThreshold,
        });
        const c = spreadCheck(spread);
        if (c.status === "alert" || c.status === "warn") flagged++;
        card.append(checkRow(c.status, "Sw-method spread", c.detail, c.tooltip));
      } catch (err) {
        spreadErr = String(err);
        card.append(checkRow("alert", "Sw-method spread", "failed", spreadErr));
        flagged++;
      }

      const buckles = await computeBuckles(well.well_id, t.top, t.base);
      if (buckles.status === "alert" || buckles.status === "warn") flagged++;
      card.append(checkRow(buckles.status, "Buckles (BVW)", buckles.detail, buckles.tooltip));

      const recon = await computeRecon(well.well_id, reconCurve, t.top, t.base);
      if (recon.status === "alert" || recon.status === "warn") flagged++;
      card.append(checkRow(recon.status, "Recon incoherence", recon.detail, recon.tooltip));

      const mc = await computeMc(well.well_id, mcKey, t.top, t.base);
      if (mc.status === "alert" || mc.status === "warn") flagged++;
      card.append(checkRow(mc.status, "MC uncertainty", mc.detail, mc.tooltip));

      const cutoff = await computeCutoff(well.well_id, t.top !== null || t.base !== null ? t.name : null, vshMax, phieMin, sweMax);
      if (cutoff.status === "alert" || cutoff.status === "warn") flagged++;
      card.append(checkRow(cutoff.status, "Cutoff sensitivity", cutoff.detail, cutoff.tooltip));

      // Clicking a card focuses the detail plots on that zone.
      card.addEventListener("click", () => {
        zoneSel.value = t.name;
        drawDetail();
      });

      body.append(card);
      zoneData.push({ name: t.name, top: t.top, base: t.base, spread, spreadErr, buckles, recon, mc, cutoff, el: card });
    }

    // Refresh the detail-zone dropdown, keeping the current pick if it survives.
    const prev = zoneSel.value;
    zoneSel.textContent = "";
    for (const z of zoneData) {
      const o = document.createElement("option");
      o.value = z.name;
      o.textContent = z.name;
      zoneSel.append(o);
    }
    zoneSel.value = zoneData.some((z) => z.name === prev) ? prev : (zoneData[0]?.name ?? "");
    drawDetail();

    statusLine.textContent = `${targets.length} zone(s) · ${flagged} check(s) flagged`;
    setStatus(`Results-QC: ${well.well_name} — ${targets.length} zone(s), ${flagged} flagged`);
    runBtn.disabled = false;
  };

  runBtn.addEventListener("click", () => void compute());
  csvBtn.addEventListener("click", () => {
    if (!zoneData.length) {
      setStatus("Nothing to export yet — Recompute first");
      return;
    }
    downloadCsv(`${well.well_name}_results_qc.csv`, scorecardCsv(well, zoneData));
    setStatus(`Exported ${zoneData.length}-zone scorecard for ${well.well_name}`);
  });
  void compute();

  // Highlight the zone card the crosshair is over, and redraw the envelope's depth marker.
  let rafId = 0;
  const unsubHover = appState.hoverDepth.subscribe((d) => {
    for (const z of zoneData) {
      const active = d !== null && z.top !== null && z.base !== null && d >= z.top && d <= z.base;
      z.el.classList.toggle("rqc-card-active", active);
    }
    if (!rafId) {
      rafId = requestAnimationFrame(() => {
        rafId = 0;
        drawEnvelope(envCanvas, selectedZone()?.spread ?? null);
      });
    }
  });
  const unsubTheme = appState.themeVersion.subscribe(() => drawDetail());
  // The depth axis is drawn in the DISPLAYED unit, which is switchable from the log view at any
  // moment, and the project unit is re-read on a project switch. Without these the axis would
  // keep its old label and its old numbers while the rest of the application had moved.
  const unsubShown = appState.displayDepthUnit.subscribe(() => drawDetail());
  const unsubStored = appState.projectDepthUnit.subscribe(() => drawDetail());
  const disposeEnvResize = attachResizeRedraw(envCanvas, drawDetail);
  const disposeBuckResize = attachResizeRedraw(buckCanvas, drawDetail);

  return {
    el: content,
    dispose: () => {
      unsubHover();
      unsubTheme();
      unsubShown();
      unsubStored();
      disposeEnvResize();
      disposeBuckResize();
      if (rafId) cancelAnimationFrame(rafId);
    },
  };
}
