// Turns the transcribed recipes into the list the capture driver runs: my corrections applied,
// in the order given. usage: node g15_build.mjs <out.json> <chapter> [chapter...]
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
const HERE = path.dirname(fileURLToPath(import.meta.url));
const all = {};
for (const b of "ABCDEF") for (const r of JSON.parse(fs.readFileSync(path.join(HERE, "recipes", `${b}.json`), "utf8"))) all[r.chapter] = r;
const GENERIC = "Guide demo re-run, parameters unchanged";
// Where the chapter's text and its old picture disagreed, the text is what the reader is told to
// do, so the picture follows the text. Each entry says which chapter lines it rests on.
const FIX = {
  // fill_gaps.html: the walkthrough fills PHIE (573 to 594 finite samples), not GR
  fill_gaps: (r) => { r.fields.CURVE = "PHIE"; r.layout.tracks = [
    { title: "PHIE / PHIE_C", width_weight: 1, scale_type: "linear", curves: [{ curve_name: "PHIE", color: "#2f6f9f", min: 0.5, max: 0 }, { curve_name: "PHIE_C", color: "#c0392b", min: 0.5, max: 0 }] },
    { title: "PHIE_C_FILL", width_weight: 0.5, scale_type: "linear", curves: [{ curve_name: "PHIE_C_FILL", color: "#c0392b", min: 0, max: 2 }] }]; },
  // sspw.html: "NPHI input on NPHI_SS"
  sspw: (r) => { r.fields.NPHI = "NPHI_SS"; },
  badhole: (r) => { delete r.fields.DRHO_MAX_UNIT; },
  precalc: (r) => { Object.assign(r.fields, { OPT_TU: "degC", SURF_TEMP: "26.7", TEMP_GRAD: "0.0474" }); r.expect.outcome = "0 clean · 3 degraded · 0 failed"; },
  log_predict: (r) => { Object.assign(r.fields, { OPT_COMBINE: "MAX_RAW", MASK: "BADHOLE" }); },
  splice: (r) => { r.fields.BOT_CURVE = "GR_EC"; r.layout.tracks[0].curves.splice(1, 0, { curve_name: "GR_EC", color: "#3b6ea5", min: r.layout.tracks[0].curves[0].min, max: r.layout.tracks[0].curves[0].max }); },
};
// A run reference that the old picture's box cut off in mid-sentence is typed up to its last
// whole clause; nothing in it is reworded.
const REF = {
  perm_coates: "C 70 = the Schlumberger K-4 chart value as the module doc records it (fractional form)",
  thin_bed_ts: "PHI_SD_MAX 0.27 = P99 PHIE of this dataset (the phimax pick)",
  rocktyping: "GHE method (Corbett-Potter bins, shipped); PERM_XFM selected by name",
  lucia_rfn: "Global transform constants as shipped (Jennings-Lucia 2003); PERM_XFM by name",
  rt_cutoff: "Starting ladder from this dataset: VSH1/VSH2 = P90/P95 of sand VSH (GR<60)",
  electrofacies: "Shipped defaults: K 5, seed 42, z-scored GR/RHOB/NPHI/DT/SP",
  toc_passey: "R_BASE 2.5 / DT_BASE 117.9 = medians of RES_DEEP and DT over the shale (GR>=112)",
  kerogen: "RHO_KERO 1.10 matches the SandiMin Kerogen component",
  gip: "VL 100 / PL 1000 recorded project seeds standing in for a measured isotherm",
  brittleness: "Demonstration: this delivery carries no shear sonic and no mineral-solver volumes",
};
// today's output name for the rock type class
FIX.rocktyping = (r) => { for (const t of r.layout.tracks) for (const c of t.curves) if (c.curve_name === "RT") { c.curve_name = "RT_CLASS"; if (t.title === "RT") t.title = "RT_CLASS"; } };
// The four porosity chapters quote a run with no exclusion flags (density: median PHIE 0.0848 on
// all 1185 samples, three wells degraded by the shale ceiling). Checked: with the flags unset
// today's run gives exactly those numbers; with them set it gives 573 samples and three clean.
const NOFLAGS = (r) => { for (const k of ["BADHOLE", "GAS_FLAG", "COAL_FLAG", "TIGHT_FLAG", "COND_FLAG"]) if (k in r.fields) r.fields[k] = "(none)"; };
for (const n of ["phi_den", "phi_dn", "phi_dnbk", "phi_son"]) FIX[n] = NOFLAGS;
// The fill-gaps chapter quotes PHIE WITH the exclusion (573 finite samples): density porosity is
// run again with its flags, unpictured, before it.
all["phi_den_flags"] = Object.assign(structuredClone(all["phi_den"]), { pictures: [], run: true, expect: { outcome: "3 clean · 0 degraded · 0 failed" } });
// The refusal each chapter opens with: the same pane, set up as the chapter's text says, Run pressed.
const REFUSED = {
  normalize: ["guide-normalize-refused.png", { REF_LOW: "", REF_HIGH: "" }],
  phimax: ["guide-phimax-refused.png", { MODE: "linear", PHIMAX0: "0.27" }],
  rt_cutoff: ["guide-rtcutoff-refused.png", { VSH1: "0.467", VSH2: "0.458" }],
  toc_passey: ["guide-toc-refused.png", { R_BASE: "" }],
  gip: ["guide-gip-refused.png", { VL: "" }],
  perm_coates: ["guide-permcoates-refused.png", { CONST_COATES: "" }],
};
// The saturation chapters quote a run on SONIC porosity with its exclusion flags (573 samples):
// sonic porosity is run with its flags, unpictured, before them.
all["phi_son_flags"] = Object.assign(structuredClone(all["phi_son"]), { pictures: [], run: true, expect: {} });
const [out, ...names] = process.argv.slice(2);
const list = names.map((n0) => {
  const quiet = n0.endsWith('~'); const n = quiet ? n0.slice(0, -1) : n0; const made = build(n); if (quiet) { made.pictures = []; made.run = true; } return made; });
function build(n) {
  if (n.endsWith("!")) { const c = n.slice(0, -1); const r = structuredClone(all[c]); FIX[c]?.(r); if (REF[c]) r.fields['RUN SOURCE / REFERENCE'] = REF[c]; for (const k of Object.keys(r.fields)) if (r.fields[k] === '') delete r.fields[k]; Object.assign(r.fields, REFUSED[c][1]); r.refused = REFUSED[c][0]; r.pictures = []; r.expect = {}; return r; }
  if (!all[n]) throw new Error("no recipe " + n); const r = structuredClone(all[n]); FIX[n]?.(r); if (REF[n]) r.fields['RUN SOURCE / REFERENCE'] = REF[n]; for (const k of Object.keys(r.fields)) if (r.fields[k] === '') delete r.fields[k]; return r; }
fs.writeFileSync(out, JSON.stringify(list, null, 1));
console.log(out, list.length, "recipes");
