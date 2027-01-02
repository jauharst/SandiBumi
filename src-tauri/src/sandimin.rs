//! SandiMin — user-defined multi-mineral / fluid optimizer (file renamed from
//! multimin2.rs when the internal names caught up with the product name), modeled on
//! the reference multi-mineral solver and IP's Mineral Solver (spec extracted from both installs, see
//! docs/multimin_ref_spec.md and docs/multimin_ip_spec.md).
//!
//! Formulation (standard convention):
//! - One volume vector per depth frame: minerals + clays (common to both zones) plus
//!   flushed-zone (X / Sxo) and unflushed-zone (U / Sw) fluid sets.
//! - Every tool responds to X-zone fluids except the deep conductivity CT, which sees
//!   the U zone; CXO (flushed conductivity) sees the X zone.
//! - Resistivity enters as CONDUCTIVITY via the DUAL WATER LINEAR transform: with
//!   w = 0.75·m + 0.25·n the response row  Ct^(1/w) = Σ v_i · C_i^(1/w)  is linear in
//!   the volumes (C_i = fluid conductivity endpoints; minerals/hydrocarbons are 0).
//!   The measured resistivity curve is converted (C = 1/R) and transformed before entering
//!   the system. Row uncertainty: U_ct = 0.03·Cw^(1/w), U_cxo = 0.03·Cmf^(1/w).
//! - Hard constraints: Σ(minerals + clays + U-zone fluids) = 1 (UNITY, X fluids excluded)
//!   and per-component box bounds 0 ≤ v ≤ max_vol (fluids default 0.5).
//! - Soft "Tool" constraints at σ = 0.01 (treated as pseudo-measurements):
//!   POROSITY (Σ X fluids = Σ U fluids) and BNDWAT (bound water tied to clay volumes via
//!   k = 96·CEC·ρ_clay / (T°C + 298) · α, the Dual-Water clay-bound-water multiplier).
//!   WATER MUD (Sxo ≥ Sw for water-based mud) is enforced by a re-solve when violated.
//!
//! The solver is a bounded, equality-constrained active-set least squares (KKT system with
//! a unity Lagrange multiplier; components can be fixed at 0 or at their upper bound).
//! RECON is the INCOHERENCE — the σ-weighted RMS of (reconstructed − measured) over the live tool
//! rows. This is the standard goodness-of-fit statistic for a weighted least-squares log-response
//! inversion: the residual vector divided by each tool's own uncertainty, so tools measured to
//! different precisions contribute on comparable terms (Mayer & Sibbit, SPE 9341, "GLOBAL, a new
//! approach to computer-processed log interpretation", 1980 — the primary source for the
//! simultaneous log-response inversion this module implements). A high value flags a model that
//! cannot reproduce the logs. With `recon_qc` the reconstruction is
//! decomposed per tool: `<prefix>_<KEY>_REC` (measurement rebuilt from the volumes, display units)
//! and `<prefix>_<KEY>_DIF` (that tool's σ-unit residual, whose RMS over tools is RECON), so the
//! user can see WHICH log the model fails to honour. The reconstruction only discriminates when the
//! system is over-determined — the reported `dof` says whether that holds.

use crate::equations::fetch_curve_frame;

/// The log set SandiMin output lands in when the caller names none — the value that used to be
/// hardcoded, so an older payload writes exactly where it always did.
const DEFAULT_SANDIMIN_SET: &str = "SANDIMIN";
use duckdb::Connection;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;

// ---------------------------------------------------------------------------
// Request / result types
// ---------------------------------------------------------------------------

/// One mineral, clay, or fluid component.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Component {
    pub name: String,
    /// "mineral" | "clay" | "fluid"
    #[serde(default)]
    pub kind: String,
    /// Fluids only: "X" (flushed / Sxo), "U" (unflushed / Sw), or "" (seen by both zones).
    #[serde(default)]
    pub zone: String,
    /// Fluids only: "water" | "bound_water" | "oil" | "gas" | "special". A SPECIAL fluid is pore
    /// space filled with something that is neither water nor hydrocarbon - whole-mud solids such
    /// as barite in the flushed zone. Its responses are always the typed ones, and what it does
    /// in each equation is in docs/multimin_ref_spec.md section E3.
    #[serde(default)]
    pub fluid_type: String,
    /// Tool-key → endpoint response, in display units (g/cc, v/v, us/ft, API, ...).
    pub endpoints: HashMap<String, f64>,
    /// Tool-key → per-value provenance (SB-MIN-009 / SB-CORE-005, DEC-078). Also carries
    /// `CEC` and `WCP` entries for the two row scalars, and `VP`/`VS` entries recording the
    /// derivation. The library fills this; the run dialog replaces an edited value's entry
    /// with a user-supplied marker, and the whole map rides `params_json` with the
    /// submitted components so every run record carries its endpoint custody.
    #[serde(default)]
    pub endpoint_sources: HashMap<String, String>,
    /// Cation exchange capacity, meq/g (clays; drives the bound-water constraint under the CEC
    /// porosity source).
    #[serde(default)]
    pub cec: f64,
    /// Wet-clay total porosity φ_clay (clays) — the alternative bound-water driver under the
    /// Wet-Clay-Porosity source: v_bw = φ_clay/(1−φ_clay)·v_dryclay (no CEC/T/α). Default 0.
    #[serde(default)]
    pub wet_clay_porosity: f64,
    /// Upper volume bound (default: 1.0 minerals, 0.5 fluids).
    #[serde(default = "default_one")]
    pub max_vol: f64,
    /// Lower volume bound, minerals and clays only: the rock holds at least this much of the
    /// component at every depth. Default 0, which is the solver as it always was
    /// (docs/multimin_ref_spec.md section E4).
    #[serde(default)]
    pub min_vol: f64,
    /// Clays only. A WET clay/shale: its endpoints are those of the shale as it sits in the
    /// ground, bound water included, so the model carries no bound-water component for it and
    /// `wet_clay_porosity` is its own total porosity. Absent = a dry clay, as before
    /// (docs/multimin_ref_spec.md section E2).
    #[serde(default)]
    pub wet: bool,
    /// Wet clay/shale only: its resistivity in ohm.m, the shale term of the Indonesia equation.
    /// No default - 0 means not given, and the run refuses by name.
    #[serde(default)]
    pub resistivity: f64,
    /// Wet clay/shale only: the fraction of its porosity counted as bound water, 0 to 1. The rest
    /// counts as effective porosity. Default 1: all of a shale's own porosity is bound.
    #[serde(default = "default_one")]
    pub bound_fraction: f64,
}

fn default_one() -> f64 {
    1.0
}

/// A tool (input log) in the inversion. Keys "CT"/"CXO" are conductivity rows: `curve`
/// is a RESISTIVITY curve (ohmm) converted to conductivity (mho/m) per sample; their
/// endpoints come from the fluid properties, not from the endpoints table. `sigma <= 0`
/// on CT/CXO means "auto" (0.03·C^(1/w)).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    pub key: String,
    pub curve: String,
    pub sigma: f64,
}

/// Saturation model for SandiMin's deep/flushed conductivity tools (Jauhar's Sw-equation request).
///
/// `linear_dw` (default) is the current in-inversion linearised dual-water `Ct^(1/w) = Σ v·C^(1/w)`
/// with a single exponent `w = 0.75m + 0.25n`; it is linear in the volume vector and leaves every
/// already-reviewed number untouched. The shaly-sand forms are **post-solve**: the mineral inversion
/// runs on the lithology tools with NO conductivity row, then Sw is computed from the closed form
/// using the solved effective porosity + shale volume and the deep resistivity, and the U-zone
/// water/HC volumes are redistributed to honour it (so PHIE is unchanged and SWE = the model Sw).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SwModel {
    /// Linearised dual-water, in-inversion. Default — nothing moves.
    #[default]
    LinearDw,
    /// Clavier-Coates-Dumanoir dual-water, exact form honouring m and n separately (Newton form
    /// solved by bisection). Post-solve; the bound-water saturation comes from the solved v_bw.
    DualWaterNonlinear,
    /// Archie (1942) clean-sand, total-porosity form. Post-solve; ignores the clay conductivity term.
    #[serde(alias = "archie")]
    ArchieTotal,
    /// Archie (1942) clean-sand, EFFECTIVE-porosity form (SB-SAT-002): Sw = (a*Rw/(Rt*phie^m))^(1/n)
    /// directly on phie, so bound water never enters the equation and no total->effective back-out
    /// exists. On the dossier reference case it sits 25.0 saturation units from `ArchieTotal` -
    /// the two are separately named because nothing else distinguishes them in an output.
    ArchieEffective,
    /// Poupon-Leveaux "Indonesia" (1971), effective-porosity form. Non-linear in Sw, post-solve.
    Indonesia,
    /// Simandoux / Bardon-Pied form without a `(1-Vsh)` divisor. Post-solve.
    SimandouxBardonPied,
    /// Modified Simandoux / Schlumberger form with a `(1-Vsh)` divisor. The legacy serialized
    /// `simandoux` id selected this equation, so it remains an input-only alias.
    #[serde(alias = "simandoux")]
    SimandouxModifiedSlb,
    /// Juhász (1981) normalized Waxman-Smits, wet-shale excess-conductivity form. Post-solve; the excess
    /// conductivity comes from the shale point (Rsh, φ_sh) rather than a temperature-form Cwb.
    Juhasz,
    /// Waxman-Smits (1968), total-porosity B·Qv form. Post-solve; the excess conductivity is B·Qv with
    /// Qv from the solved clay volumes (Qv = Σ v_clay·CEC·ρ / φt) and B from the Juhász B(T,Rw) fit
    /// (`waxman_b`) unless overridden by FluidProps.ws_b.
    WaxmanSmits,
    /// SB-SAT-026: RtC excess-conductivity (docs/method_lrlc_rtc_imts.md), Jauhar's own method,
    /// computed by `lrlc::sw_rtc` — NOT a SandiMin solver model. It lives in this registry only so
    /// its `SW_METHOD` flag code resolves through the one shared vocabulary.
    SwRtc,
    /// SB-SAT-026: iterative mineral-textural-scaled Waxman-Smits (docs/method_lrlc_rtc_imts.md),
    /// computed by `lrlc::sw_imts` — registry identity only, never solver-selectable.
    SwImts,
    /// SB-SAT-026: saturation-height function (Leverett-J / Skelt-Harrison, `satheight::sw_height`)
    /// — registry identity only, never solver-selectable.
    SwHeight,
}

impl SwModel {
    pub fn id(self) -> &'static str {
        match self {
            SwModel::LinearDw => "linear_dw",
            SwModel::DualWaterNonlinear => "dual_water_nonlinear",
            SwModel::ArchieTotal => "archie_total",
            SwModel::ArchieEffective => "archie_effective",
            SwModel::Indonesia => "indonesia",
            SwModel::SimandouxBardonPied => "simandoux_bardon_pied",
            SwModel::SimandouxModifiedSlb => "simandoux_modified_slb",
            SwModel::Juhasz => "juhasz",
            SwModel::WaxmanSmits => "waxman_smits",
            SwModel::SwRtc => "sw_rtc",
            SwModel::SwImts => "sw_imts",
            SwModel::SwHeight => "sw_height",
        }
    }

    /// SB-SAT-026: whether the SandiMin solver implements this model. The registry deliberately
    /// carries MORE identities than the solver — every saturation method's `SW_METHOD` flag
    /// resolves through one vocabulary — so the solver must refuse the ones it does not compute
    /// rather than let a deserialized request reach a post-solve branch that does not exist.
    pub fn solver_selectable(self) -> bool {
        !matches!(self, SwModel::SwRtc | SwModel::SwImts | SwModel::SwHeight)
    }

    /// Stable numeric encoding used only because computed curve samples are `f32`. These are
    /// categorical identifiers, not petrophysical parameters: callers must resolve them through
    /// [`sw_model_id_from_flag`] and must never perform arithmetic on them.
    pub fn flag_code(self) -> f32 {
        match self {
            SwModel::LinearDw => 1.0,
            SwModel::DualWaterNonlinear => 2.0,
            SwModel::ArchieTotal => 3.0,
            SwModel::Indonesia => 4.0,
            SwModel::SimandouxBardonPied => 5.0,
            SwModel::SimandouxModifiedSlb => 6.0,
            SwModel::Juhasz => 7.0,
            SwModel::WaxmanSmits => 8.0,
            SwModel::ArchieEffective => 9.0,
            SwModel::SwRtc => 10.0,
            SwModel::SwImts => 11.0,
            SwModel::SwHeight => 12.0,
        }
    }

    /// Every model except the default linearised dual-water replaces the in-inversion conductivity row
    /// with a post-solve Sw computed from the solved volumes.
    /// The non-linear dual-water model and Archie on total porosity are the exception when they
    /// read a conductivity: the equation is solved inside the inversion (docs/multimin_ref_spec.md
    /// sections E5 and E6) and the water/hydrocarbon split it finds is kept - nothing follows.
    fn is_post_solve(self) -> bool {
        !matches!(self, SwModel::LinearDw)
    }

    /// SB-SAT-025: the mnemonic token this model's UNCLIPPED diagnostic curves carry in SandiMin —
    /// `SWE_<token>` beside the working `SWE`, exactly as `sw_arch` ships `SWE_ARCH` and `sw_indo`
    /// ships `SWE_INDO`. One token per EQUATION, not per selector entry, which is why the two
    /// Archie branches share `ARCH` and the two Simandoux branches share `SIM` — that is what the
    /// shipped modules already do, and the producing branch is recorded separately and exactly by
    /// `SW_METHOD`.
    ///
    /// `None` means SandiMin computes no closed form here, so there is no discarded root to
    /// report and a twin would be an invention:
    ///
    /// * `LinearDw` puts the conductivity row INSIDE the least-squares system, where the answer is
    ///   bounded by the solver's hard `0 ≤ v ≤ max_vol` box and unity. Nothing is clipped after the
    ///   fact — an unclipped twin would mean re-solving without the box, which is a different
    ///   problem whose answer can carry negative volumes, not the same one unclipped.
    /// * `SwRtc`/`SwImts`/`SwHeight` are other modules' identities; the solver refuses them by name
    ///   ([`SwModel::solver_selectable`]), and each of those modules ships its own twin already.
    pub fn diagnostic_token(self) -> Option<&'static str> {
        match self {
            SwModel::ArchieTotal | SwModel::ArchieEffective => Some("ARCH"),
            SwModel::Indonesia => Some("INDO"),
            SwModel::SimandouxBardonPied | SwModel::SimandouxModifiedSlb => Some("SIM"),
            SwModel::DualWaterNonlinear => Some("DW"),
            SwModel::Juhasz => Some("JUH"),
            SwModel::WaxmanSmits => Some("WS"),
            SwModel::LinearDw | SwModel::SwRtc | SwModel::SwImts | SwModel::SwHeight => None,
        }
    }
}

/// One user-facing saturation-model identity. The id is the value persisted in a new run; the
/// label deliberately leads with that id so a result and the selector can be matched without
/// translating a vendor adjective whose meaning changes between products.
#[derive(Debug, Clone, Serialize)]
pub struct SwModelChoice {
    pub id: &'static str,
    pub label: &'static str,
    /// The registry identity this entry stands for. Skipped on the wire - the dialog reads `id`,
    /// and this exists so the selectable list is FILTERED by `SwModel::solver_selectable` rather
    /// than by a second copy of the rule written as string literals.
    #[serde(skip)]
    pub model: SwModel,
    /// Exact class code written to the per-sample `SW_METHOD` curve. It is an encoding whose
    /// meaning comes from `id`; it is not a saturation value and is declared as a class curve.
    pub flag_code: f32,
}

/// One catalog entry. The id and the flag code are the MODEL's own answers, never restated
/// here: an entry that could disagree with the enum about either is an entry that can ship a
/// model under another model's identity. Only the label is written out, because it is prose.
fn choice(model: SwModel, label: &'static str) -> SwModelChoice {
    SwModelChoice { id: model.id(), label, flag_code: model.flag_code(), model }
}

pub fn sw_model_catalog() -> Vec<SwModelChoice> {
    vec![
        choice(SwModel::LinearDw, "linear_dw — linearized dual-water"),
        choice(SwModel::DualWaterNonlinear, "dual_water_nonlinear — Clavier dual-water (m and n separate)"),
        choice(SwModel::ArchieTotal, "archie_total — Archie on total porosity"),
        choice(SwModel::ArchieEffective, "archie_effective — Archie on effective porosity"),
        choice(SwModel::Indonesia, "indonesia — Poupon-Leveaux"),
        choice(SwModel::SimandouxBardonPied, "simandoux_bardon_pied — Simandoux / Bardon-Pied form"),
        choice(SwModel::SimandouxModifiedSlb, "simandoux_modified_slb — Modified Simandoux / Schlumberger form"),
        choice(SwModel::Juhasz, "juhasz — normalized Qv"),
        choice(SwModel::WaxmanSmits, "waxman_smits — B·Qv"),
        choice(SwModel::SwRtc, "sw_rtc — RtC excess-conductivity (LRLC)"),
        choice(SwModel::SwImts, "sw_imts — iterative mineral-textural-scaled Waxman-Smits (LRLC)"),
        choice(SwModel::SwHeight, "sw_height — saturation-height function"),
    ]
}

/// The models the SandiMin dialog may OFFER — the registry minus the identities other modules own.
/// The one wording of the SB-SAT-026 refusal, shared by the solver and its test probe so the
/// message the user reads is the message the proof pins.
fn solver_refusal(model: SwModel) -> String {
    format!("'{}' is another module's method identity, not a SandiMin solver model", model.id())
}

/// Test seam: the refusal `run_sandimin` issues for a registry-only identity, without a database.
#[cfg(test)]
pub(crate) fn run_sandimin_selectability_probe(model: SwModel) -> String {
    if model.solver_selectable() {
        return String::new();
    }
    solver_refusal(model)
}

pub fn solver_selectable_models() -> Vec<SwModelChoice> {
    sw_model_catalog()
        .into_iter()
        .filter(|choice| choice.model.solver_selectable())
        .collect()
}

/// Resolve a stored method-flag sample to the canonical equation identifier. Exact equality is
/// intentional: writers emit the small integer class codes above, so a fractional value is corrupt
/// categorical data rather than something to round to the nearest method.
pub fn sw_model_id_from_flag(flag: f32) -> Option<&'static str> {
    sw_model_catalog().into_iter().find(|entry| entry.flag_code == flag).map(|entry| entry.id)
}

/// Build the per-sample method-flag curve used by SandiMin. A missing saturation has no producing
/// result to identify and therefore carries `f32::NAN`, matching the product-wide missing-data
/// contract; every produced sample carries the exact categorical code for `model`.
pub(crate) fn saturation_method_flag_curve(
    prefix: &str,
    model: SwModel,
    produced: &[bool],
) -> (String, Vec<f32>) {
    let name = if prefix.is_empty() { "SW_METHOD".to_string() } else { format!("{prefix}_SW_METHOD") };
    let code = model.flag_code();
    debug_assert_eq!(sw_model_id_from_flag(code), Some(model.id()));
    let values = produced.iter().map(|present| if *present { code } else { f32::NAN }).collect();
    (name, values)
}

/// What drives the clay bound-water (BNDWAT) constraint (Jauhar field review, image 2 "Porosity Source").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PorositySource {
    /// Cation exchange capacity: v_bw = α·96·CEC·ρ/(T+298)·v_dryclay. Default — nothing moves.
    #[default]
    Cec,
    /// Wet-clay porosity: v_bw = φ_clay/(1−φ_clay)·v_dryclay (geometric; no CEC/T/α). Moves PHIE
    /// relative to the CEC route, so it's opt-in.
    WetClayPorosity,
}

/// Poupon-Leveaux (`indonesia`) water saturation, effective-porosity form, solved for Sw∈[0,1]:
///   1/√Rt = [ Vsh^(1 − k·Vsh/2)/√Rsh + √(φe^m / (a·Rw)) ] · Sw^(n/2)
/// Rw and Rsh are at formation temperature. Returns NaN on non-physical inputs.
///
/// This is [`sw_indonesia_unlimited`] clamped into [0, 1] - the same relationship the Simandoux
/// pair has, so the working curve and its unlimited diagnostic can never come from two different
/// equations.
pub fn sw_indonesia(
    rt: f64,
    phie: f64,
    vsh: f64,
    rw: f64,
    rsh: f64,
    m: f64,
    n: f64,
    a: f64,
    k: f64,
) -> f64 {
    sw_indonesia_unlimited(rt, phie, vsh, rw, rsh, m, n, a, k).clamp(0.0, 1.0)
}

/// `indonesia` WITHOUT the physical clamp - the raw answer the equation gives for the parameters
/// it was handed, which is what an unlimited diagnostic curve is for (DEC-085's "diagnostics stay
/// raw"; SB-SAT-025). An Rw entered a decade low drives the true root above 1, and a diagnostic
/// that reports 1.000 there is bit-identical to the working curve beside it.
///
/// AUDIT-2026-08-20 finding 51: `modules::sw_indo` used to carry its own EXPANDED transcription
/// of this equation. The two are algebraically identical - the module's `v` is Vsh^(2-k·Vsh), and
/// (f1 + f2 + f3) expands the square of this function's denominator term for term - but the
/// GUARDS diverged, and a pin that keeps two implementations agreeing is the tell that there
/// should be one. `sw_sim` next door had already delegated; this is the family member it skipped.
#[allow(clippy::too_many_arguments)]
pub fn sw_indonesia_unlimited(
    rt: f64,
    phie: f64,
    vsh: f64,
    rw: f64,
    rsh: f64,
    m: f64,
    n: f64,
    a: f64,
    k: f64,
) -> f64 {
    if !(rt > 0.0) || !(phie > 0.0) || !(rw > 0.0) || !(n > 0.0) || !k.is_finite() {
        return f64::NAN;
    }
    let vsh = vsh.clamp(0.0, 1.0);
    let a = a.max(1e-9);
    let term_sh = if rsh > 0.0 { vsh.powf(1.0 - k * vsh / 2.0) / rsh.sqrt() } else { 0.0 };
    let term_sand = (phie.powf(m) / (a * rw)).sqrt();
    let denom = term_sh + term_sand;
    if !(denom > 0.0) {
        return f64::NAN;
    }
    let sw_half = (1.0 / rt).sqrt() / denom; // = Sw^(n/2)
    sw_half.powf(2.0 / n)
}

/// How far above Sw = 1 the unlimited root is chased before the diagnostic saturates. Each step
/// doubles, so 40 reaches ~1.1e12 — far past any reading anyone would quote, while keeping the
/// search bounded for a caller that hands in a degenerate coefficient.
const SIM_ROOT_MAX_DOUBLINGS: usize = 40;

/// The Simandoux family root WITHOUT the physical clamp — the raw answer the equation gives for
/// the parameters it was handed, which is what an unlimited diagnostic curve is for (DEC-085's
/// "diagnostics stay raw"; SB-SAT-025's rule for the saturation-height pair). An Rw entered a
/// decade low drives the true root above 1, and a diagnostic that reports 1.000 there is
/// bit-identical to the working curve beside it — so the pair agrees, the wet leg looks real,
/// and the one ambiguity the unlimited twin exists to break survives (AUDIT-2026-08-20 finding 4).
///
/// This is the ONLY Simandoux root solver: the clipped public entry points
/// ([`sw_simandoux_bardon_pied`], [`sw_simandoux_modified_slb`]) are their unlimited twins
/// clamped into [0, 1], so the working curve and the diagnostic can never come from two
/// different equations.
fn solve_simandoux_root_unlimited(ct: f64, coef_sand: f64, coef_sh: f64, n: f64) -> f64 {
    if !(coef_sand > 0.0) {
        // Degenerate: no sand term — the shale term alone gives Sw (or NaN if no shale either).
        return if coef_sh > 0.0 { ct / coef_sh } else { f64::NAN };
    }
    if (n - 2.0).abs() < 1e-9 {
        // coef_sand·Sw² + coef_sh·Sw − ct = 0 — closed form, so the raw root needs no search.
        let disc = coef_sh * coef_sh + 4.0 * coef_sand * ct;
        if disc < 0.0 {
            return f64::NAN;
        }
        return (-coef_sh + disc.sqrt()) / (2.0 * coef_sand);
    }
    // General n: f(Sw) = coef_sand·Sw^n + coef_sh·Sw − ct is increasing on [0, ∞) for
    // coef_sand > 0, coef_sh ≥ 0, n > 0; f(0) = −ct < 0, so the root is positive and unique.
    let f = |sw: f64| coef_sand * sw.powf(n) + coef_sh * sw - ct;
    let (mut lo, mut hi) = (0.0f64, 1.0f64);
    if f(hi) <= 0.0 {
        // The root is at or above 1 — the case the old code answered with a flat 1.0. Widen the
        // bracket instead of truncating the answer.
        let mut bracketed = false;
        for _ in 0..SIM_ROOT_MAX_DOUBLINGS {
            lo = hi;
            hi *= 2.0;
            if f(hi) > 0.0 {
                bracketed = true;
                break;
            }
        }
        if !bracketed {
            // Nothing physical reaches here (Sw^n diverges), but a caller's degenerate
            // coefficients could: report the saturation point rather than looping or lying.
            return hi;
        }
    }
    for _ in 0..60 {
        let mid = 0.5 * (lo + hi);
        if f(mid) > 0.0 {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    0.5 * (lo + hi)
}


/// `simandoux_bardon_pied`, effective-porosity form, solved for Sw∈[0,1]:
///   1/Rt = φe^m·Sw^n / (a·Rw) + Vsh·Sw / Rsh
/// Geolog calls this `MODIFIED`; IP calls it plain `Simandoux`. The equation id above is the
/// SandiBumi identity and neither vendor adjective is persisted as the method name.
pub fn sw_simandoux_bardon_pied(
    rt: f64,
    phie: f64,
    vsh: f64,
    rw: f64,
    rsh: f64,
    m: f64,
    n: f64,
    a: f64,
) -> f64 {
    sw_simandoux_bardon_pied_unlimited(rt, phie, vsh, rw, rsh, m, n, a).clamp(0.0, 1.0)
}

/// `simandoux_bardon_pied` WITHOUT the physical clamp — the unlimited diagnostic companion of
/// [`sw_simandoux_bardon_pied`], which is this value clamped into [0, 1]. See
/// [`solve_simandoux_root_unlimited`] for why the raw reading is the one worth keeping.
pub fn sw_simandoux_bardon_pied_unlimited(
    rt: f64,
    phie: f64,
    vsh: f64,
    rw: f64,
    rsh: f64,
    m: f64,
    n: f64,
    a: f64,
) -> f64 {
    if !(rt > 0.0) || !(phie > 0.0) || !(rw > 0.0) || !(n > 0.0) {
        return f64::NAN;
    }
    let vsh = vsh.clamp(0.0, 1.0);
    let coef_sand = phie.powf(m) / (a.max(1e-9) * rw);
    let coef_sh = if rsh > 0.0 { vsh / rsh } else { 0.0 };
    solve_simandoux_root_unlimited(1.0 / rt, coef_sand, coef_sh, n)
}

/// `simandoux_modified_slb`, effective-porosity form, solved for Sw∈[0,1]:
///   1/Rt = φe^m·Sw^n / (a·Rw·(1 − Vsh)) + Vsh^C·Sw / Rsh
/// IP and Techlog call this `Modified Simandoux`; Geolog calls it `SCHLUM`. `C=1` reproduces IP E64.
pub fn sw_simandoux_modified_slb(
    rt: f64,
    phie: f64,
    vsh: f64,
    rw: f64,
    rsh: f64,
    m: f64,
    n: f64,
    a: f64,
    c: f64,
) -> f64 {
    sw_simandoux_modified_slb_unlimited(rt, phie, vsh, rw, rsh, m, n, a, c).clamp(0.0, 1.0)
}

/// `simandoux_modified_slb` WITHOUT the physical clamp — the unlimited diagnostic companion of
/// [`sw_simandoux_modified_slb`], which is this value clamped into [0, 1].
///
/// The `VSH >= 1` answer stays 1.0 in BOTH renderings, and that is not the clamp this function
/// removes: it is the declared singularity convention (the 1/(1−Vsh) term has no value there),
/// which `sw_sim` reports by name through SB-SAT-030 rather than passing off as a computed
/// saturation. A raw reading requires an equation to have been evaluated.
#[allow(clippy::too_many_arguments)]
pub fn sw_simandoux_modified_slb_unlimited(
    rt: f64,
    phie: f64,
    vsh: f64,
    rw: f64,
    rsh: f64,
    m: f64,
    n: f64,
    a: f64,
    c: f64,
) -> f64 {
    if !(rt > 0.0) || !(phie > 0.0) || !(rw > 0.0) || !(n > 0.0) || !(c > 0.0) {
        return f64::NAN;
    }
    if vsh >= 1.0 {
        return 1.0;
    }
    let vsh = vsh.clamp(0.0, 1.0);
    let coef_sand = phie.powf(m) / (a.max(1e-9) * rw * (1.0 - vsh));
    let coef_sh = if rsh > 0.0 { vsh.powf(c) / rsh } else { 0.0 };
    solve_simandoux_root_unlimited(1.0 / rt, coef_sand, coef_sh, n)
}

/// Clavier-Coates-Dumanoir dual-water TOTAL water saturation (SPEJ 1984), exact form honouring m and
/// n separately (unlike the linearised in-inversion row, which folds them into w = 0.75m+0.25n):
///   Ct = (φt^m · Swt^n / a) · [ Cw + (Cwb − Cw)·Swb/Swt ]
/// rearranged to the increasing-in-Swt root equation (Geolog sw_dual CALC_SW):
///   Cw·Swt^n + Swb·(Cwb − Cw)·Swt^(n−1) − a·Ct/φt^m = 0,   Ct = 1/Rt.
/// `swb` is the bound-water saturation (v_bw/φt) taken from the solved bound-water volume — so no Qv
/// is needed. Conductivities are mho/m at formation temperature. Returns SWT∈[0,1] (bisection; the
/// n==2 case closes to a quadratic). NaN on non-physical inputs.
pub fn sw_dual_nonlinear(rt: f64, phit: f64, swb: f64, cw: f64, cwb: f64, m: f64, n: f64, a: f64) -> f64 {
    dual_nonlinear_via(sw_cond_root, rt, phit, swb, cw, cwb, m, n, a)
}

/// SB-SAT-025: [`sw_dual_nonlinear`]'s unclipped diagnostic twin — same excess-conductivity
/// coefficient, raw root.
pub fn sw_dual_nonlinear_unlimited(
    rt: f64,
    phit: f64,
    swb: f64,
    cw: f64,
    cwb: f64,
    m: f64,
    n: f64,
    a: f64,
) -> f64 {
    dual_nonlinear_via(sw_cond_root_unlimited, rt, phit, swb, cw, cwb, m, n, a)
}

/// The one statement of dual water's excess-conductivity coefficient, `Swb·(Cwb−Cw)`. The working
/// curve and its diagnostic differ ONLY in which root solver they hand it to — written twice, the
/// two could come to disagree about the coefficient, and the diagnostic would then be reporting a
/// different equation instead of the same one unclipped (AUDIT-2026-08-20 finding 44's family).
fn dual_nonlinear_via(
    root: CondRoot,
    rt: f64,
    phit: f64,
    swb: f64,
    cw: f64,
    cwb: f64,
    m: f64,
    n: f64,
    a: f64,
) -> f64 {
    if !(rt > 0.0) {
        return f64::NAN;
    }
    // Dual water's excess-conductivity coefficient is Swb·(Cwb−Cw); the rest of the algebra is shared
    // with Juhász (differing only in that coefficient), so both route through sw_cond_root.
    let swb = swb.clamp(0.0, 1.0);
    root(phit, 1.0 / rt, cw, swb * (cwb - cw), m, n, a)
}

/// Which root of the shared excess-conductivity equation a model is being evaluated through:
/// [`sw_cond_root`] for the working curve, [`sw_cond_root_unlimited`] for the SB-SAT-025 twin.
type CondRoot = fn(f64, f64, f64, f64, f64, f64, f64) -> f64;

/// Core conductivity-root solver shared by the excess-conductivity Sw models (dual-water non-linear and
/// Juhász). Solves  `cw·Swt^n + lin·Swt^(n−1) − a·Ct/φt^m = 0`  for the physical SWT∈[0,1], where `lin`
/// is the model's excess-conductivity coefficient — dual water: `Swb·(Cwb−Cw)`; Juhász: `QVN·(Cwsh−Cw)`.
/// Conductivities are mho/m. `n ≥ 1` is required: a sub-linear exponent makes the `Swt^(n−1)` term
/// diverge at Swt→0, blowing up g(0) and collapsing the bisection/short-circuit logic (which assumes g
/// rises from g(0)=−rhs<0) to SWT=0 regardless of Rt — so it's rejected as NaN, and the post-solve
/// caller's is_finite() check then leaves the linear inversion's split untouched rather than zeroing it.
/// At exactly `n = 1` the same term stops vanishing (0^0 = 1), and where the excess-conductivity
/// coefficient alone exceeds the measured `a·Ct/φt^m` there is no root in [0, 1]: that returns NaN
/// too, rather than the SWT = 0 - all hydrocarbon - the algebra would otherwise hand out.
fn sw_cond_root(phit: f64, ct: f64, cw: f64, lin: f64, m: f64, n: f64, a: f64) -> f64 {
    let raw = sw_cond_root_unlimited(phit, ct, cw, lin, m, n, a);
    // AUDIT-2026-08-20 finding 11. A NEGATIVE root is a different animal from one above 1, and it
    // is only reachable at EXACTLY n = 1: above it, Swt^(n-1) -> 0 kills the excess-conductivity
    // offset, so the equation's value at Swt = 0 is -rhs < 0 always and the root is positive. At
    // n = 1, Rust's 0^0 = 1 leaves that offset standing, and a negative root says the CLAY TERM
    // ALONE conducts more than the rock actually measures. There is then no root in [0, 1] at all
    // - and the answer this used to return was SWT = 0.0, a hundred per cent hydrocarbon, written
    // as an ordinary curve.
    //
    // That is the optimistic extreme handed out precisely where the model has broken down, and it
    // REWARDS an over-estimated Qv/Cwb/Swb with more pay. What the condition actually evidences is
    // a clay term set too high, or an Rt too high for the bed - not a hydrocarbon leg. SB-SAT-030
    // rules the shape ("MUST NOT return Sw = 1 unflagged... returning a plausible number from a
    // singular equation is exactly the fail-silent pattern"); this is its mirror at the dry end,
    // and SB-SAT-028 rules that a solver with no answer returns null.
    //
    // MISSING rather than a flag because this is a pure function with no run context to record
    // into - and it is the refusal this function's own doc already reasons for at n < 1, where the
    // same Swt^(n-1) term collapses the solve to SWT = 0 regardless of Rt. Same failure, same
    // answer. Every caller already tests is_finite(), so the linear inversion's split is left
    // untouched rather than zeroed, and resultsqc plots the sample as the gap it is.
    //
    // Note the asymmetry, and that it is deliberate: a root ABOVE 1 is the ordinary WET-ZONE clamp
    // every saturation model applies - the rock measures at least the conductivity fully
    // water-saturated rock would have - so it clamps to 1.0 the way Archie's own does. A root
    // BELOW 0 has no such reading. SB-SAT-025's diagnostic twin is where both survive unclipped.
    if raw < 0.0 {
        return f64::NAN;
    }
    raw.clamp(0.0, 1.0)
}

/// SB-SAT-025: [`sw_cond_root`] without the clamp and without the refusal — the raw root of
/// `cw·Swt^n + lin·Swt^(n−1) − a·Ct/φt^m = 0` wherever it actually lies, including above 1 (an Rw
/// or Rt that does not match the bed) and below 0 (an excess-conductivity term that alone
/// out-conducts the measurement). Those two readings are exactly what the working curve's 1.0 and
/// its MISSING erase, and telling them apart is the whole reason the requirement asks for a twin.
///
/// The closed forms are used where they exist, so the diagnostic is exact rather than bisected:
/// `n = 2` is the quadratic (the same root the working curve takes) and `n = 1` is linear. For any
/// other `n > 1` the value at Swt = 0 is `−rhs < 0`, so a sign change is bracketed by doubling
/// upward — `cw > 0` makes the equation rise without bound, and at the f64 limit it rises to
/// infinity, so the search terminates.
fn sw_cond_root_unlimited(phit: f64, ct: f64, cw: f64, lin: f64, m: f64, n: f64, a: f64) -> f64 {
    if !(ct > 0.0) || !(phit > 0.0) || !(cw > 0.0) || !(n >= 1.0) {
        return f64::NAN;
    }
    let a = a.max(1e-9);
    let rhs = a * ct / phit.powf(m); // the constant term a·Ct/φt^m (> 0)
    if (n - 2.0).abs() < 1e-9 {
        // cw·Swt² + lin·Swt − rhs = 0. disc = lin² + 4·cw·rhs is always ≥ 0 (cw>0, rhs>0), so the
        // positive root exists; cw>0 makes it the physical branch.
        let disc = lin * lin + 4.0 * cw * rhs;
        return (-lin + disc.sqrt()) / (2.0 * cw);
    }
    if (n - 1.0).abs() < 1e-9 {
        // cw·Swt + lin − rhs = 0, exactly — and the one exponent at which the root can be negative.
        return (rhs - lin) / cw;
    }
    // General n > 1: g(Swt) = cw·Swt^n + lin·Swt^(n−1) − rhs, with g(0) = −rhs < 0.
    let g = |swt: f64| cw * swt.powf(n) + lin * swt.powf(n - 1.0) - rhs;
    let (mut lo, mut hi) = (0.0f64, 1.0f64);
    if g(1.0) <= 0.0 {
        // Off the top of the scale. Double until the sign changes; g → +∞ as Swt → ∞ for cw > 0.
        lo = 1.0;
        hi = 2.0;
        while hi.is_finite() && g(hi) <= 0.0 {
            lo = hi;
            hi *= 2.0;
        }
        if !hi.is_finite() {
            return f64::INFINITY;
        }
    }
    for _ in 0..60 {
        let mid = 0.5 * (lo + hi);
        if g(mid) > 0.0 {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    0.5 * (lo + hi)
}

/// Archie (1942) clean-sand TOTAL water saturation — no shale term:
///   Swt = ( a·Rw / (φt^m · Rt) )^(1/n)
/// The exactly-invertible base case (so there is no separate "linear/non-linear" Archie). Rw at
/// formation temperature. Returns SWT∈[0,1]; NaN on non-physical inputs.
pub fn sw_archie(rt: f64, phit: f64, rw: f64, m: f64, n: f64, a: f64) -> f64 {
    sw_archie_unlimited(rt, phit, rw, m, n, a).clamp(0.0, 1.0)
}

/// SB-SAT-025: [`sw_archie`] with the clamp left off — the raw equation value, which is what
/// `sw_arch`'s own `SWT_ARCH`/`SWE_ARCH` diagnostics already publish. Archie is exactly
/// invertible, so above 1 this is a real reading of the inputs (an Rw entered a decade high, a φ
/// too low for the bed), not a numerical artefact; clamping it to 1.0 makes that indistinguishable
/// from wet rock.
pub fn sw_archie_unlimited(rt: f64, phit: f64, rw: f64, m: f64, n: f64, a: f64) -> f64 {
    if !(rt > 0.0) || !(phit > 0.0) || !(rw > 0.0) || !(n > 0.0) {
        return f64::NAN;
    }
    let a = a.max(1e-9);
    ((a * rw) / (phit.powf(m) * rt)).powf(1.0 / n)
}

/// SB-SAT-023: the effective back-out, `SWE = MAX((SWT − Swb)/(1 − Swb), 0)`. `Swb = 1` is all
/// bound water and yields SWE = 1, never a division by zero (IP E78; Geolog `sw_ws.lls:296` is the
/// algebraically identical form).
pub fn swe_from_swt(swt: f64, swb: f64) -> f64 {
    swe_from_swt_unlimited(swt, swb).max(0.0)
}

/// SB-SAT-025: [`swe_from_swt`] with the `MAX(…, 0)` left off — the back-out that KEEPS THE SIGN.
/// A negative effective saturation is not a saturation; it is the evidence that the total root
/// came back below the bound-water fraction, i.e. that the model went out of range at the dry end,
/// and the floor in the working curve erases exactly that. `sw_arch` already reasons this way for
/// its own `SWE_ARCH` (`modules.rs`, "the diagnostic backs the UNCLIPPED SWT out and keeps the
/// sign"); this is that rule shared rather than written twice.
pub fn swe_from_swt_unlimited(swt: f64, swb: f64) -> f64 {
    if swb >= 1.0 {
        return 1.0;
    }
    (swt - swb) / (1.0 - swb)
}

/// SB-SAT-023: the inverse lift, `SwT = Sw(1 − Swb) + Swb` — and `SxoT = Sxo(1 − Swb) + Swb` is
/// the SAME published formula applied to Sxo, deliberately one implementation. A round trip
/// through the pair is the identity for Swb < 1; at Swb = 1 the map is non-invertible because
/// everything is bound water, and both directions return 1.
pub fn swt_from_swe(swe: f64, swb: f64) -> f64 {
    if swb >= 1.0 {
        return 1.0;
    }
    swe * (1.0 - swb) + swb
}

/// SB-SAT-023: Juhász's own bound-water term — `Qvn = clamp(Vsh·φt_sh/φt, 0, 1)` from the shale
/// point (Geolog `sw_juha.lls:262`; Techlog agrees) — NOT `1 − φe/φt`, and on the dossier fixture
/// the two differ by tens of saturation units.
pub fn juhasz_qvn(vsh: f64, phit_sh: f64, phit: f64) -> f64 {
    if !(phit > 0.0) {
        return f64::NAN;
    }
    (vsh * phit_sh / phit).clamp(0.0, 1.0)
}

/// SB-SAT-023: which `Swb` rule a model's effective back-out uses. Recorded on the run result —
/// the solver's construction makes φt ≡ φe + v_bw, which COLLAPSES `1 − φe/φt` with `v_bw/φt`,
/// so the name is the only place the distinction survives.
pub fn effective_backout_rule(model: SwModel) -> &'static str {
    match model {
        SwModel::Juhasz => "juhasz_qvn",
        _ => "porosity_volume_1_minus_phie_over_phit",
    }
}

/// SB-SAT-023: the per-model effective back-out itself. Returns `(SWE, rule name)`.
///
/// Retained as the requirement's own published form and pinned by test, but no longer on the
/// solver's hot path: SB-SAT-025 moved the single clip to the one call site where the post-solve
/// root is applied, so production now reaches this rule through [`effective_backout_unlimited`]
/// and clamps once. The two are provably the same number there — `MAX(x, 0)` followed by
/// `clamp(0, 1)` is `clamp(0, 1)` — and routing the working curve through its own second
/// evaluation is exactly the drift SB-SAT-025's twin must not have.
#[allow(dead_code)]
pub fn effective_backout(
    model: SwModel,
    swt: f64,
    phie: f64,
    phit: f64,
    vsh: f64,
    phit_sh: f64,
) -> (f64, &'static str) {
    match effective_backout_swb(model, phie, phit, vsh, phit_sh) {
        Some(swb) => (swe_from_swt(swt, swb), effective_backout_rule(model)),
        None => (f64::NAN, effective_backout_rule(model)),
    }
}

/// SB-SAT-025: [`effective_backout`] through the sign-keeping [`swe_from_swt_unlimited`], for the
/// unclipped diagnostic. Identical in every other respect — the SAME `Swb` rule, so the diagnostic
/// and its working curve differ ONLY by the clip, which is the entire claim a diagnostic twin makes.
pub fn effective_backout_unlimited(
    model: SwModel,
    swt: f64,
    phie: f64,
    phit: f64,
    vsh: f64,
    phit_sh: f64,
) -> (f64, &'static str) {
    match effective_backout_swb(model, phie, phit, vsh, phit_sh) {
        Some(swb) => (swe_from_swt_unlimited(swt, swb), effective_backout_rule(model)),
        None => (f64::NAN, effective_backout_rule(model)),
    }
}

/// The bound-water saturation the model's back-out rule uses. One statement, so the clipped and
/// unclipped back-outs cannot come to disagree about WHICH Swb they divide by — a divergence there
/// would leave the diagnostic reporting a different equation rather than the same one unclipped.
fn effective_backout_swb(
    model: SwModel,
    phie: f64,
    phit: f64,
    vsh: f64,
    phit_sh: f64,
) -> Option<f64> {
    let swb = match model {
        SwModel::Juhasz => juhasz_qvn(vsh, phit_sh, phit),
        _ => {
            if !(phit > 0.0) {
                return None;
            }
            1.0 - (phie / phit).clamp(0.0, 1.0)
        }
    };
    swb.is_finite().then_some(swb)
}

/// Juhász (1981) "normalized Waxman-Smits" TOTAL water saturation — the wet-shale excess-conductivity
/// form Jauhar groups with the "use wet parameters straight away" methods. Instead of dual water's
/// temperature-form Cwb, the clay excess conductivity is read straight from the SHALE point:
///   Cwsh = 1/(Rsh·φ_sh^m),  QVN = Vsh·φ_sh/φt  (normalized Qv),
/// and SWT solves  Cw·Swt^n + QVN·(Cwsh−Cw)·Swt^(n−1) = Ct/φt^m  (a = 1). `Rsh` is the shale
/// resistivity at formation temperature and `phit_sh` the wet-clay (shale) total porosity. With Vsh=0
/// (QVN=0) it collapses to clean-sand Archie. Returns SWT∈[0,1]; NaN on non-physical inputs.
pub fn sw_juhasz(
    rt: f64,
    phit: f64,
    vsh: f64,
    cw: f64,
    rsh: f64,
    phit_sh: f64,
    m: f64,
    n: f64,
) -> f64 {
    juhasz_via(sw_cond_root, rt, phit, vsh, cw, rsh, phit_sh, m, n)
}

/// SB-SAT-025: [`sw_juhasz`]'s unclipped diagnostic twin — same normalized-Qv coefficient, raw root.
pub fn sw_juhasz_unlimited(
    rt: f64,
    phit: f64,
    vsh: f64,
    cw: f64,
    rsh: f64,
    phit_sh: f64,
    m: f64,
    n: f64,
) -> f64 {
    juhasz_via(sw_cond_root_unlimited, rt, phit, vsh, cw, rsh, phit_sh, m, n)
}

/// The one statement of Juhász's excess-conductivity coefficient, `QVN·(Cwsh−Cw)` — see
/// [`dual_nonlinear_via`] for why the working curve and its twin share it rather than restate it.
fn juhasz_via(
    root: CondRoot,
    rt: f64,
    phit: f64,
    vsh: f64,
    cw: f64,
    rsh: f64,
    phit_sh: f64,
    m: f64,
    n: f64,
) -> f64 {
    if !(rt > 0.0) || !(rsh > 0.0) || !(phit_sh > 0.0) || !(phit > 0.0) {
        return f64::NAN;
    }
    let qvn = (vsh * phit_sh / phit).clamp(0.0, 1.0);
    let cwsh = 1.0 / (rsh * phit_sh.powf(m)); // 100%-shale water conductivity from the shale point
    root(phit, 1.0 / rt, cw, qvn * (cwsh - cw), m, n, 1.0)
}

/// Waxman-Smits (1968) water saturation, total-porosity basis. The conductivity model is
///   Ct = (φt^m / a) · (Cw·Swt^n + B·Qv·Swt^(n−1)),   a = 1,
/// i.e. free-water conduction plus an excess clay-counterion term B·Qv that does NOT scale with Swt^n.
/// Rearranged this is exactly the shared root `cw·Swt^n + (B·Qv)·Swt^(n−1) − Ct/φt^m = 0`, so it reuses
/// `sw_cond_root` with `lin = B·Qv`. `qv` is the cation concentration in meq/mL of pore water and `b` the
/// equivalent counterion conductance (mho·mL/(m·meq)); see `waxman_b`. A clean sand (Qv = 0) collapses to
/// Archie. Exponents are the Waxman-Smits m*/n* (passed in as `m`,`n`).
pub fn sw_waxman_smits(rt: f64, phit: f64, qv: f64, cw: f64, b: f64, m: f64, n: f64) -> f64 {
    waxman_smits_via(sw_cond_root, rt, phit, qv, cw, b, m, n)
}

/// SB-SAT-025: [`sw_waxman_smits`]'s unclipped diagnostic twin — same `B·Qv` coefficient, raw root.
pub fn sw_waxman_smits_unlimited(
    rt: f64,
    phit: f64,
    qv: f64,
    cw: f64,
    b: f64,
    m: f64,
    n: f64,
) -> f64 {
    waxman_smits_via(sw_cond_root_unlimited, rt, phit, qv, cw, b, m, n)
}

/// The one statement of the Waxman-Smits excess term `B·Qv` — see [`dual_nonlinear_via`] for why
/// the working curve and its twin share it rather than restate it.
fn waxman_smits_via(
    root: CondRoot,
    rt: f64,
    phit: f64,
    qv: f64,
    cw: f64,
    b: f64,
    m: f64,
    n: f64,
) -> f64 {
    if !(rt > 0.0) || !(phit > 0.0) || !(cw > 0.0) {
        return f64::NAN;
    }
    let lin = (b * qv).max(0.0); // the excess counterion conductance is non-negative
    root(phit, 1.0 / rt, cw, lin, m, n, 1.0)
}

/// Waxman-Smits counterion conductance B(T, Rw) — Juhász's (1981) closed-form fit of the
/// Waxman-Thomas B chart (Techlog "1972 Waxman B chart original fit" / IP2025 PhiSw, verified against
/// both installs' docs):
///   B = (−1.28 + 0.225·T − 0.0004059·T²) / (1 + (0.045·T − 0.27)·Rw^1.23),
/// with `t_c` the formation temperature in °C and `rw` the formation-water resistivity in ohm·m at
/// that temperature. The result is in mho·mL/(m·meq): paired with Qv in meq/mL and Cw in mho/m it
/// makes the excess term B·Qv come out in mho/m. Clamped ≥ 0 (the numerator dips negative below ~6 °C).
/// This is the *auto* B; a core-measured value can override it (FluidProps.ws_b) because the fit is
/// known to overshoot above ~120 °C. A non-positive Rw (or a degenerate denominator, only reachable at
/// near-freezing formation temperature with ultra-fresh water — outside any real reservoir) falls back
/// to the salinity-independent numerator.
pub fn waxman_b(t_c: f64, rw: f64) -> f64 {
    let num = -1.28 + 0.225 * t_c - 0.0004059 * t_c * t_c;
    if !(rw > 0.0) {
        return num.max(0.0);
    }
    let den = 1.0 + (0.045 * t_c - 0.27) * rw.powf(1.23);
    if !(den > 0.0) {
        return num.max(0.0);
    }
    (num / den).max(0.0)
}

/// Fluid / saturation parameters (needed when CT or CXO participates).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FluidProps {
    /// Formation water resistivity sample (ohmm) + its temperature (°F).
    pub rw: f64,
    pub rw_temp_f: f64,
    /// Mud filtrate resistivity sample (ohmm) + its temperature (°F).
    pub rmf: f64,
    pub rmf_temp_f: f64,
    /// Formation temperature (°F) at the interval of interest.
    pub ftemp_f: f64,
    /// Archie/dual-water exponents; w = 0.75·m + 0.25·n.
    pub m: f64,
    pub n: f64,
    /// "WATER" | "OIL"
    #[serde(default = "default_mud")]
    pub mud_type: String,
    /// Shale resistivity Rsh (ohmm) at formation temperature — the 100%-shale Rt used by the
    /// shaly-sand Sw models (Indonesia/Simandoux). Ignored by the dual-water models. Default 4.0.
    #[serde(default = "default_rsh")]
    pub rsh: f64,
    /// Archie tortuosity factor a (Indonesia/Simandoux). The dual-water models use a = 1 by
    /// construction, but they are not the only callers of this field, so it carries NO default.
    // SB-SAT-034: `a` ships NoDefault. IP publishes no default for a/m/n at all - the
    // 1.0/2.0/2.0 commonly quoted are Basic Log Analysis values only - and a cementation
    // exponent is a rock property measured on core. A shipped exponent is the
    // highest-consequence silent default in petrophysics, so this field is REQUIRED and
    // deserialization refuses without it, naming the parameter, exactly as `rw` already does.
    pub archie_a: f64,
    /// Indonesia shale exponent coefficient in `Vsh^(2-k·Vsh)`. Geolog's FULL/SIMPLE/TAR_SAND
    /// presets are k=1/0/2; k=1 is the cited FULL default.
    #[serde(default = "default_indonesia_k")]
    pub indonesia_k: f64,
    /// `simandoux_modified_slb` shale exponent C. Geolog validates 1..2 and ships C=1, which
    /// reproduces IP E64. Ignored by `simandoux_bardon_pied`, whose shale term is linear Vsh.
    #[serde(default = "default_simandoux_c")]
    pub simandoux_c: f64,
    /// Wet-clay (shale) total porosity φ_sh — the "wet clay porosity" used by Juhász's normalized Qv
    /// (QVN = Vsh·φ_sh/φt) and shale-point conductivity (Cwsh = 1/(Rsh·φ_sh^m)). Only Juhász reads it.
    /// Default 0.10.
    #[serde(default = "default_phit_sh")]
    pub phit_sh: f64,
    /// Optional core-measured Waxman-Smits B override, mho·mL/(m·meq). 0 (default) ⇒ compute B(T,Rw)
    /// from `waxman_b`. Only the Waxman-Smits model reads it — an escape hatch for when the Juhász
    /// B(T) fit disagrees with a measured B (it overshoots above ~120 °C).
    #[serde(default)]
    pub ws_b: f64,
    /// Formation-water NaCl-equivalent salinity (ppm). `None` derives it from `rw` through the
    /// Bateman-Konen inverse, which is what this always did - but that inverse ASSUMES the dissolved
    /// solids behave as pure NaCl, and in the fresh-to-brackish water where the diffuse-layer
    /// expansion actually bites, bicarbonate and sulphate make a real water analysis disagree with
    /// it. A measured salinity is better evidence than a back-calculation from Rw, so when the user
    /// has one it WINS (DEC-095, Jauhar 2026-08-22: "salinity input from user").
    #[serde(default)]
    pub salinity_w_ppm: Option<f64>,
    /// Mud-filtrate NaCl-equivalent salinity (ppm), same rule against `rmf`. Read only on WATER mud -
    /// an oil mud's X zone takes the formation water's alpha by construction.
    #[serde(default)]
    pub salinity_mf_ppm: Option<f64>,
    /// Ceiling on the dual-water diffuse-layer expansion alpha. **The reference spec's form has NO
    /// ceiling** (`docs/multimin_ref_spec.md:60` - alpha = sqrt(20455/n) below 20,455 ppm NaCl,
    /// else 1), so a run that reaches this ceiling has left the spec and must not do so silently.
    /// Default 5.0, unchanged from the literal it replaces; it binds below 818 ppm. For scale, IP
    /// 2025's Sand/Silt/Malay model caps the same physical quantity - bound water against the clay's
    /// own total porosity - at 1.5x, which is the equivalent of alpha = 1.5 and would bind below
    /// 9,091 ppm (`docs/research_2026-07/ip2025_chm_ingest/B_core_petro.md` 2.4, T2).
    #[serde(default = "default_alpha_max")]
    pub alpha_max: f64,
    /// Clay-bound-water conductivity (mho/m) of the UNFLUSHED zone, typed by the analyst, at
    /// `cwb_temp_f`. `None` computes it from temperature, 0.0007 (T+8.5)(T+298), which is what
    /// this always did. That formula is the dual-water theory value for a clean sodium clay; a
    /// conductivity picked on the shale itself (so the model's shale resistivity matches the
    /// log's) routinely sits well below it, and then the computed value explains the same
    /// reading with less bound water, so less clay. A typed value WINS. A non-finite or
    /// non-positive entry is not a value and falls back (docs/multimin_ref_spec.md section F4).
    #[serde(default)]
    pub cwb: Option<f64>,
    /// Temperature (degF) the typed `cwb` belongs to. `None` = the formation temperature
    /// `ftemp_f`. At another temperature the typed value is carried there by the dual-water
    /// formula's own temperature term.
    #[serde(default)]
    pub cwb_temp_f: Option<f64>,
}

fn default_mud() -> String {
    "WATER".into()
}
fn default_rsh() -> f64 {
    4.0
}
fn default_indonesia_k() -> f64 {
    1.0
}
fn default_simandoux_c() -> f64 {
    1.0
}
fn default_phit_sh() -> f64 {
    0.10
}
fn default_alpha_max() -> f64 {
    5.0
}

/// Derived fluid quantities (also exposed to the dialog via `sandimin_fluid_calc`).
#[derive(Debug, Clone, Serialize)]
pub struct FluidCalc {
    pub w: f64,
    /// Formation-water conductivity at formation temperature (mho/m).
    pub cw: f64,
    /// Conductivity of the water in the FLUSHED zone (mho/m): the mud filtrate under water-base
    /// mud, and the formation water itself (equal to `cw`) under oil-base mud, where no water
    /// filtrate invades. See [`fluid_calc_at`].
    pub cmf: f64,
    /// Clay-bound-water conductivity (mho/m) and its per-zone α-reduced values.
    pub cbw: f64,
    pub cbw_x: f64,
    pub cbw_u: f64,
    pub alpha_x: f64,
    pub alpha_u: f64,
    /// Alpha BEFORE `FluidProps.alpha_max` was applied. Equal to `alpha_x`/`alpha_u` where the
    /// ceiling did not bind, so `alpha_uncapped_u > alpha_u` is exactly "the ceiling bound here" -
    /// which is what lets a run SAY it departed from the reference spec's uncapped form (DEC-095).
    pub alpha_uncapped_x: f64,
    pub alpha_uncapped_u: f64,
    pub salinity_w_ppm: f64,
    pub salinity_mf_ppm: f64,
    /// Auto uncertainties for the transformed CT/CXO rows.
    pub u_ct: f64,
    pub u_cxo: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SandiminRequest {
    pub components: Vec<Component>,
    pub tools: Vec<ToolSpec>,
    pub apply_well_ids: Vec<String>,
    #[serde(default = "default_prefix")]
    pub output_prefix: String,
    /// Read every tool curve from THIS log set's stored values (latest version per well) rather
    /// than from whatever the current values are. Curves the set never wrote fall back to normal
    /// resolution, and an empty name means "current values" — the behaviour before this existed.
    ///
    /// Jauhar, 2026-08-05. A mineral inversion is only as reproducible as the logs it was solved
    /// from: re-run the porosity and the same components, endpoints and constraints return a
    /// different mineralogy, with nothing in the stored run able to say which RHOB it saw.
    #[serde(default)]
    pub input_set: Option<String>,
    /// Version the solved volumes into this log set. Defaults to `SANDIMIN` — the value that was
    /// hardcoded — so an older payload writes exactly where it always did.
    #[serde(default)]
    pub output_set: Option<String>,
    pub custody: crate::ancestry::RunCustody,
    #[serde(default = "default_true")]
    pub unity: bool,
    /// Required when CT or CXO is among the tools.
    #[serde(default)]
    pub fluid: Option<FluidProps>,
    /// Optional per-depth formation-temperature curve name. The curve is read in its DECLARED unit
    /// (degF or degC) and a curve holding data with any other unit, or none, fails that well by
    /// name - see [`ftemp_curve_unit`]. When set and in the sane range at a
    /// depth (`FTEMP_MIN_F..FTEMP_MAX_F`), the temperature-dependent fluid quantities (Cw, Cmf, Cbw, the
    /// auto CT/CXO σ, the BNDWAT multiplier and the Waxman-Smits B) are recomputed for that sample
    /// instead of using `fluid.ftemp_f`. A missing curve or an out-of-range/non-finite sample (a null
    /// sentinel like ±999.25) falls back to the fixed temperature.
    #[serde(default)]
    pub ftemp_curve: Option<String>,
    /// Emit per-tool reconstruction-QC curves: for each active tool a `<prefix>_<KEY>_REC`
    /// (measurement rebuilt from the solved volumes, in the tool's display units) and
    /// `<prefix>_<KEY>_DIF` (the σ-unit residual = that tool's term of RECON). Off by default
    /// to keep the curve set lean.
    #[serde(default)]
    pub recon_qc: bool,
    /// Also write the normalised volumes (`VOL_<COMPONENT>_NORM`) and the normalised clay
    /// (`<prefix>_VSH_NORM`) - docs/multimin_ref_spec.md section K3. Off by default. The grain
    /// density (`<prefix>_RHOG`) is NOT behind this: every run whose model can state one writes
    /// it (Jauhar, 2027-01-02).
    #[serde(default)]
    pub normalized: bool,
    /// Saturation model for the conductivity tools. Default `linear_dw` = the current in-inversion
    /// linearised dual-water (nothing moves). `indonesia`/`simandoux` are post-solve shaly-sand forms.
    #[serde(default)]
    pub sw_model: SwModel,
    /// What drives the clay bound-water constraint: `cec` (default) or `wet_clay_porosity`.
    #[serde(default)]
    pub porosity_source: PorositySource,
    /// Soft-constraint enable flags (Jauhar field review, image 2 "Constraints"). All default to on,
    /// so an absent block leaves the solver byte-identical to before. POROSITY ties flushed/virgin
    /// porosity (Σ X fluids = Σ U fluids); BNDWAT ties clay bound water to clay volume; WATER MUD keeps
    /// flushed-zone water ≥ virgin water for water-based mud (invasion ⇒ Sxo ≥ Sw). UNITY has its own
    /// `unity` flag above.
    #[serde(default = "default_true")]
    pub enforce_porosity: bool,
    #[serde(default = "default_true")]
    pub enforce_bndwat: bool,
    #[serde(default = "default_true")]
    pub enforce_water_mud: bool,
    /// Soft-constraint tolerance σ (the row weight is 1/σ). Default 0.01 — the reviewed nominal.
    /// A non-positive value falls back to the default so a stray 0 can't blow up the weight.
    #[serde(default = "default_sigma_constraint")]
    pub sigma_constraint: f64,
    /// Run on ONE zone of each well instead of the whole well. Only samples inside the zone
    /// (top inclusive, base exclusive, the convention every zone read uses) are solved and written;
    /// every other sample of each output curve keeps the value it already had, so running a well's
    /// zones one after another, each with its own model, builds up one set of curves. A well that
    /// has no zone of this name fails by name. Absent or blank = the whole well, as before.
    #[serde(default)]
    pub zone: Option<String>,
    /// Compute the density, neutron and U responses of the fluids at each depth instead of reading
    /// the typed endpoints. Absent = the typed endpoints, as before. See [`FluidResponseCalc`].
    #[serde(default)]
    pub fluid_responses: Option<FluidResponseCalc>,
    /// Apply the neutron excavation effect to the neutron log (docs/multimin_ref_spec.md section
    /// F5). It acts only where the model holds oil or gas the neutron log reads, as the reference
    /// suite does. Absent = off, so an older payload solves exactly as it did.
    #[serde(default)]
    pub neutron_excavation: bool,
}

/// What computing the fluid responses needs beyond the fluid properties already given.
///
/// With this set, every fluid the nuclear tools read (a flushed-zone or shared water, bound water,
/// oil or gas) takes its RHOB, NPHI and U endpoint from `fluidprops` at that sample's temperature
/// and pressure, and the typed value in the endpoints table is not used for those three logs.
/// Nothing here carries a default: a pressure or a gravity this run invented would compute and plot
/// like a real one (docs/multimin_ref_spec.md section F3).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FluidResponseCalc {
    /// Formation pressure, psi absolute. Used at every depth when `pressure_curve` is blank, and at
    /// any depth where that curve has no usable value.
    pub pressure_psi: f64,
    /// Optional per-depth formation-pressure curve, read in its DECLARED unit (psi, kPa, MPa or
    /// bar); a curve holding data with another unit, or none, fails that well by name.
    #[serde(default)]
    pub pressure_curve: Option<String>,
    /// Stock-tank oil gravity, degAPI. Required when the model has an oil the nuclear tools read.
    #[serde(default)]
    pub oil_api: Option<f64>,
    /// Gas gravity, air = 1, at a 100 psig separator. Required with such an oil or a gas.
    #[serde(default)]
    pub gas_sg: Option<f64>,
}

/// One computed fluid, as the pane's preview and the run's note show it.
#[derive(Debug, Clone, Serialize)]
pub struct FluidResponseRow {
    pub fluid: String,
    /// What the density tool reads (g/cc) - the RHOB endpoint.
    pub density: f64,
    /// Hydrogen index - the NPHI endpoint.
    pub neutron: f64,
    /// U (barns/cc) - the U endpoint, and what a PEF tool mixes with.
    pub u: f64,
    /// True density at reservoir conditions (g/cc), for reference only.
    pub reservoir_density: f64,
}

/// Which fluid a component is, for the purpose of computing what the nuclear tools read in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeenFluid {
    /// Water in the flushed zone: mud filtrate under water-base mud, formation water under oil-base.
    FlushedWater,
    FormationWater,
    Oil,
    Gas,
}

impl SeenFluid {
    fn label(self) -> &'static str {
        match self {
            SeenFluid::FlushedWater => "flushed-zone water",
            SeenFluid::FormationWater => "formation water",
            SeenFluid::Oil => "oil",
            SeenFluid::Gas => "gas",
        }
    }
}

/// The fluids the nuclear tools read, by component index. A fluid exclusive to the unflushed zone
/// is invisible to every tool but deep conductivity, so it is not here. A SHARED water or bound
/// water sits beside the flushed-zone fluids whenever the model separates the two zones, so it is
/// then the flushed-zone water; in a model with no such split there is one water and it is the
/// formation water.
fn seen_fluids(comps: &[Component], has_split: bool) -> Vec<(usize, SeenFluid)> {
    comps
        .iter()
        .enumerate()
        // A special fluid's responses are always the typed ones: there is no fluid to compute.
        .filter(|(_, c)| {
            c.kind.eq_ignore_ascii_case("fluid")
                && !c.zone.trim().eq_ignore_ascii_case("U")
                && !c.fluid_type.trim().eq_ignore_ascii_case("special")
        })
        .map(|(i, c)| {
            let kind = match c.fluid_type.trim().to_lowercase().as_str() {
                "oil" => SeenFluid::Oil,
                "gas" => SeenFluid::Gas,
                _ if c.zone.trim().eq_ignore_ascii_case("X") || has_split => SeenFluid::FlushedWater,
                _ => SeenFluid::FormationWater,
            };
            (i, kind)
        })
        .collect()
}

/// Which of a computed fluid's three responses a tool mixes with: 0 density, 1 neutron, 2 U.
fn response_slot(key: &str) -> Option<usize> {
    match key.trim().to_uppercase().as_str() {
        "RHOB" => Some(0),
        "NPHI" => Some(1),
        "U" | "PEF" => Some(2),
        _ => None,
    }
}

/// Refuses a computed-response request that cannot be computed, by name. Returns the gravities it
/// checked so the caller cannot use one it did not validate.
fn check_fluid_response_request(
    rc: &FluidResponseCalc,
    has_fluid_props: bool,
    seen: &[(usize, SeenFluid)],
) -> Result<(), String> {
    if !has_fluid_props {
        return Err("Compute fluid responses is on but the fluid properties are missing - the water responses come from Rw, Rmf and the formation temperature. Fill the Fluid properties panel, or turn Compute fluid responses off to use the typed endpoints".to_string());
    }
    if !(rc.pressure_psi.is_finite() && rc.pressure_psi > 0.0) {
        return Err("Compute fluid responses is on but Formation pressure (psi) is blank or not above zero - every fluid response depends on pressure and no value is assumed. Enter the formation pressure in Formation pressure (psi), or turn Compute fluid responses off".to_string());
    }
    let has = |kind: SeenFluid| seen.iter().any(|(_, k)| *k == kind);
    let usable = |v: Option<f64>| v.is_some_and(|x| x.is_finite() && x > 0.0);
    if has(SeenFluid::Oil) && !usable(rc.oil_api) {
        return Err("Compute fluid responses is on and the model has an oil, but Oil gravity (degAPI) is blank - the oil's density depends on it and no gravity is assumed. Enter the stock-tank gravity in Oil gravity (degAPI), or turn Compute fluid responses off".to_string());
    }
    if (has(SeenFluid::Oil) || has(SeenFluid::Gas)) && !usable(rc.gas_sg) {
        return Err("Compute fluid responses is on and the model has an oil or a gas, but Gas gravity (air = 1) is blank - the gas density and the gas dissolved in the oil both depend on it and no gravity is assumed. Enter it in Gas gravity (air = 1), or turn Compute fluid responses off".to_string());
    }
    Ok(())
}

/// The three responses of every seen fluid at one temperature and pressure, as
/// `(component index, [density, neutron, U])`. `None` when any of them is not a usable number, so
/// a caller never mixes a computed endpoint with a typed one inside one sample.
fn fluid_responses_at(
    rc: &FluidResponseCalc,
    fc: &FluidCalc,
    seen: &[(usize, SeenFluid)],
    t_f: f64,
    p_psi: f64,
) -> Option<Vec<(usize, [f64; 3])>> {
    let mut out = Vec::with_capacity(seen.len());
    for &(index, kind) in seen {
        let r = match kind {
            SeenFluid::FlushedWater => crate::fluidprops::water(fc.salinity_mf_ppm, t_f, p_psi),
            SeenFluid::FormationWater => crate::fluidprops::water(fc.salinity_w_ppm, t_f, p_psi),
            SeenFluid::Oil => crate::fluidprops::oil(rc.oil_api?, rc.gas_sg?, t_f, p_psi),
            SeenFluid::Gas => crate::fluidprops::gas(rc.gas_sg?, t_f, p_psi),
        };
        if !r.is_usable() {
            return None;
        }
        out.push((index, [r.rho_tool, r.hi, r.u]));
    }
    Some(out)
}

/// The computed responses at the FIXED formation temperature and pressure, one row per kind of
/// fluid in the model - what the pane previews and what a run reports. An empty list means the
/// model has no fluid the nuclear tools read.
pub fn fluid_response_preview(
    props: &FluidProps,
    rc: &FluidResponseCalc,
    components: &[Component],
) -> Result<Vec<FluidResponseRow>, String> {
    let zs = classify(components);
    let seen = seen_fluids(components, zs.has_split);
    check_fluid_response_request(rc, true, &seen)?;
    let fc = fluid_calc(props);
    let mut rows: Vec<FluidResponseRow> = Vec::new();
    for kind in [SeenFluid::FlushedWater, SeenFluid::FormationWater, SeenFluid::Oil, SeenFluid::Gas] {
        if !seen.iter().any(|(_, k)| *k == kind) {
            continue;
        }
        let r = match kind {
            SeenFluid::FlushedWater => crate::fluidprops::water(fc.salinity_mf_ppm, props.ftemp_f, rc.pressure_psi),
            SeenFluid::FormationWater => crate::fluidprops::water(fc.salinity_w_ppm, props.ftemp_f, rc.pressure_psi),
            SeenFluid::Oil => crate::fluidprops::oil(rc.oil_api.unwrap_or(f64::NAN), rc.gas_sg.unwrap_or(f64::NAN), props.ftemp_f, rc.pressure_psi),
            SeenFluid::Gas => crate::fluidprops::gas(rc.gas_sg.unwrap_or(f64::NAN), props.ftemp_f, rc.pressure_psi),
        };
        if !r.is_usable() {
            return Err(format!(
                "the {} response cannot be computed at {:.0} degF and {:.0} psi - the correlation did not return a number there. Check Formation temp, Formation pressure (psi) and the gravities, or turn Compute fluid responses off to use the typed endpoints",
                kind.label(), props.ftemp_f, rc.pressure_psi
            ));
        }
        rows.push(FluidResponseRow {
            fluid: kind.label().to_string(),
            density: r.rho_tool,
            neutron: r.hi,
            u: r.u,
            reservoir_density: r.rho_reservoir,
        });
    }
    Ok(rows)
}

/// The unit a formation-pressure curve is declared in, as the `(factor, offset)` that turns a
/// value into psi absolute. Same rule as the temperature curve: read in the declared unit or
/// refused, never guessed - 2000 is a plausible pressure in psi and in kPa. Only `psig` is gauge
/// and gets the atmosphere added; every other spelling is taken as absolute.
fn pressure_curve_to_psi(curve: &str, declared: Option<&str>) -> Result<(f64, f64), String> {
    let fix = "Choose a curve declared in psi, kPa, MPa or bar in Pressure curve, or leave Pressure curve blank to use Formation pressure (psi) at every depth";
    match declared.map(str::trim).filter(|unit| !unit.is_empty()) {
        Some(unit) => match unit.to_lowercase().as_str() {
            "psi" | "psia" => Ok((1.0, 0.0)),
            "psig" => Ok((1.0, 14.696)),
            "kpa" => Ok((1.0 / 6.894757, 0.0)),
            "mpa" => Ok((1000.0 / 6.894757, 0.0)),
            "bar" => Ok((100.0 / 6.894757, 0.0)),
            _ => Err(format!(
                "pressure curve {curve} is declared in '{unit}' - SandiMin reads pressure in psi, kPa, MPa or bar only and will not guess what '{unit}' means. {fix}"
            )),
        },
        None => Err(format!(
            "pressure curve {curve} has no declared unit - the same number is a plausible pressure in psi and in kPa, so SandiMin will not guess. {fix}"
        )),
    }
}

fn default_sigma_constraint() -> f64 {
    SIGMA_CONSTRAINT
}

fn default_prefix() -> String {
    // "SM" (SandiMin) since the DEC-082-era rename; earlier projects carry MM_* curves
    // from the old default and keep them - a re-run under the new default writes SM_*
    // beside them rather than silently replacing an MM_* interpretation.
    "SM".into()
}
fn default_true() -> bool {
    true
}

/// Agreement between a solved SandiMin output and a routine-core-analysis measurement, over the
/// plugs that tied to a solved sample. `bias` is the mean signed (model − core), so its sign says
/// which way the model reads. Only ever present when at least one plug matched — an absent fit is
/// reported as such rather than as a zero, which would read as a perfect match.
#[derive(Debug, Clone, Serialize)]
pub struct CoreFit {
    pub n: usize,
    pub rms: f32,
    pub bias: f32,
}

#[derive(Debug, Serialize)]
pub struct SandiminWellResult {
    pub well_id: String,
    pub rows_solved: usize,
    /// AUDIT-2026-08-20 PL-1: of `rows_solved`, how many came from a solve that stopped before it
    /// could prove itself optimal. Counted per well because the cause is the MODEL against THIS
    /// well's live tools - a run of ten wells where one is degenerate needs to name that well.
    pub unconverged: usize,
    pub mean_recon: f32,
    /// Core calibration — RECON says the model reproduces its own input LOGS; these say whether it
    /// reproduces an INDEPENDENT measurement. Core φ is reported against both PHIE and PHIT because
    /// which one a plug should match depends on the drying protocol (oven-dried drives off clay-bound
    /// water → PHIT; humidity-dried retains some → nearer PHIE), so the analyst reads the bracket
    /// rather than being handed one interpretation.
    pub core_phie: Option<CoreFit>,
    pub core_phit: Option<CoreFit>,
    /// Solved grain density vs core ρg — a check on the MINERAL model specifically, and independent
    /// of RHOB when RHOB was not itself an input tool.
    pub core_gd: Option<CoreFit>,
    /// Why the core calibration was not attempted, when it was not. Deliberately not `error`: the
    /// well SOLVED, and only the independent check against core was withheld. Three blank fits
    /// mean "this well has no core" without it, and a cross-datum delivery is the opposite —
    /// core exists and cannot be compared. (`dof_note`'s shape, one level down.)
    pub core_note: Option<String>,
    /// Why the solved grain density was not compared with core grain density, when the well has
    /// such plugs and the model states no grain density (a wet clay/shale, a solid with no
    /// density). The porosity fits stand; only this one comparison was not made.
    pub core_gd_note: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SandiminResult {
    /// SB-SAT-023: which effective back-out Swb rule this run's model applies — recorded because
    /// the solver's construction collapses the first group's two algebraic spellings.
    pub swb_rule: Option<String>,
    pub outputs: Vec<String>,
    pub wells: Vec<SandiminWellResult>,
    /// Model degrees of freedom = (tools + soft constraints + unity) − components. 0 = exactly
    /// determined (residuals are forced to ~0 and can't validate the model); >0 = over-determined,
    /// so RECON/incoherence is a real fit-quality signal.
    pub dof: i64,
    /// Set when `dof == 0` — a heads-up that the reconstruction can't discriminate the model.
    pub dof_note: Option<String>,
    /// DEC-095: set when `ALPHA_MAX` held the diffuse-layer expansion down. The reference spec's
    /// form has no ceiling, so a run that reached ours produced a SMALLER clay-bound water volume
    /// than the spec would, and that departure is stated rather than left in the arithmetic.
    /// (`dof_note`'s shape - the run succeeded, and this qualifies what it means.)
    pub alpha_note: Option<String>,
    /// AUDIT-2026-08-20 PL-1: set when any sample's volumes came from a solve that stopped before
    /// the optimum. Every such iterate is feasible, so nothing downstream can tell it from a
    /// converged one - RECON cannot either, because a degenerate model fits its own logs well by
    /// having too many ways to. Saying it once per run is `alpha_note`'s shape: the cause is the
    /// model, not the depth, so repeating it per sample would print one fact thousands of times.
    pub convergence_note: Option<String>,
    /// Set on a zone run: which zone was solved, and which earlier SandiMin curves were cleared
    /// inside it because this model does not produce them. Absent on a whole-well run.
    pub zone_note: Option<String>,
    /// Set when the fluid responses were computed: which fluids, and what they read at the fixed
    /// formation temperature and pressure. The typed endpoints of those fluids were NOT used for
    /// density, neutron and U, and a result that did not say so would show an endpoints table the
    /// run never read.
    pub fluid_response_note: Option<String>,
    /// Set when the normalised outputs were asked for and no grain density was written: which
    /// component stands in the way, and why. The normalised volumes are written all the same.
    pub grain_density_note: Option<String>,
    pub error: Option<String>,
}

fn fail(msg: &str) -> SandiminResult {
    SandiminResult { swb_rule: None, outputs: vec![], wells: vec![], dof: 0, dof_note: None, alpha_note: None, convergence_note: None, zone_note: None, fluid_response_note: None, grain_density_note: None, error: Some(msg.to_string()) }
}

/// DEC-095: name the diffuse-layer ceiling when it bound. The reference spec's alpha is uncapped
/// (`docs/multimin_ref_spec.md:60`), so a run that reaches `ALPHA_MAX` has departed from the spec and
/// carries LESS clay-bound water than the spec would give it - a difference that shows up only in
/// the answer, never on the log. Said once per run: alpha is salinity-driven and does not vary with
/// formation temperature, so a per-sample message would repeat one fact thousands of times.
fn alpha_ceiling_note(fc: &FluidCalc, cap: f64) -> Option<String> {
    let mut hit: Vec<String> = vec![];
    if fc.alpha_uncapped_u > fc.alpha_u {
        hit.push(format!("formation water would be {:.2} at {:.0} ppm NaCl", fc.alpha_uncapped_u, fc.salinity_w_ppm));
    }
    if fc.alpha_uncapped_x > fc.alpha_x {
        hit.push(format!("mud filtrate would be {:.2} at {:.0} ppm NaCl", fc.alpha_uncapped_x, fc.salinity_mf_ppm));
    }
    if hit.is_empty() {
        return None;
    }
    Some(format!("Diffuse-layer expansion held at ALPHA_MAX {:.2} ({}). The reference spec writes this factor with no ceiling, so this run carries less clay-bound water than the spec would; raise ALPHA_MAX to follow the spec, or leave it and read the bound water as deliberately limited.", cap, hit.join("; ")))
}

/// The solid part of a model, read once from its components (docs/multimin_ref_spec.md
/// section K3).
struct SolidPart {
    /// Every non-fluid component: what a normalised volume is a share of. A wet clay/shale
    /// counts WHOLE, its own water included, exactly as it does in the unity equation - so the
    /// shares are of 1 - PHIE in a wet-clay model and of 1 - PHIT in a dry-clay one, and
    /// neither porosity is the rule.
    solids: Vec<usize>,
    /// Which of the solids are clays.
    clays: Vec<usize>,
    /// The dry density of each solid, in `solids` order - or why no grain density is stated.
    grain: Result<Vec<f64>, String>,
}

fn solid_part(components: &[Component]) -> SolidPart {
    let solids: Vec<usize> =
        components.iter().enumerate().filter(|(_, c)| !c.kind.eq_ignore_ascii_case("fluid")).map(|(i, _)| i).collect();
    let clays = solids.iter().copied().filter(|&i| components[i].kind.eq_ignore_ascii_case("clay")).collect();
    let density = |c: &Component| c.endpoints.get("RHOB").copied().filter(|r| r.is_finite() && *r > 0.0);
    // A grain density is the density of the DRY solids. A wet clay/shale is given by its
    // density as it sits in the ground, water included, and the model holds no dry density
    // for it - so the answer is refused, never worked out from the wet one.
    let grain = if solids.is_empty() {
        Err("the model holds no mineral or clay".to_string())
    } else if let Some(wet) = solids.iter().map(|&i| &components[i]).find(|c| c.wet) {
        Err(format!("{} is a wet clay/shale, given by its density as it sits in the ground; a grain density needs its dry density, which the model does not hold", wet.name))
    } else if let Some(bare) = solids.iter().map(|&i| &components[i]).find(|c| density(c).is_none()) {
        Err(format!("{} has no density response", bare.name))
    } else {
        Ok(solids.iter().filter_map(|&i| density(&components[i])).collect())
    };
    SolidPart { solids, clays, grain }
}

/// One depth of the solid part: each solid's share of the solids (in `solids` order), the
/// clays' share, and the grain density where the model states one. `None` where the rock holds
/// no solid at that depth. A volume below zero counts as zero.
fn normalise_solids(part: &SolidPart, volume: &dyn Fn(usize) -> f64) -> Option<(Vec<f64>, f64, Option<f64>)> {
    let held: Vec<f64> = part.solids.iter().map(|&c| volume(c).max(0.0)).collect();
    let total: f64 = held.iter().sum();
    if !(total > 1e-6) {
        return None;
    }
    let clay: f64 = part.solids.iter().zip(&held).filter(|(c, _)| part.clays.contains(c)).map(|(_, v)| *v).sum();
    let grain = part.grain.as_ref().ok().map(|rho| held.iter().zip(rho).map(|(v, r)| v * r).sum::<f64>() / total);
    Some((held.iter().map(|v| v / total).collect(), clay / total, grain))
}

/// Curve-safe token for a component name: uppercase, non-alphanumeric → '_'.
fn curve_token(name: &str) -> String {
    let t: String = name
        .trim()
        .to_uppercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    t.trim_matches('_').to_string()
}

// ---------------------------------------------------------------------------
// Fluid property calculations (reference fluid formulas / IP)
// ---------------------------------------------------------------------------

/// Arps temperature conversion of a resistivity (°F form). Shared with the
/// precalc Prep module in modules.rs.
pub(crate) fn arps_f(r: f64, from_f: f64, to_f: f64) -> f64 {
    r * (from_f + 6.77) / (to_f + 6.77)
}

/// Equivalent NaCl salinity (ppm) from water resistivity at 75 °F (Bateman-Konen inverse).
fn salinity_ppm(r_sample: f64, t_sample_f: f64) -> f64 {
    let r75 = arps_f(r_sample, t_sample_f, 75.0);
    if r75 <= 0.0124 {
        return 400_000.0; // saturated brine guard
    }
    10f64.powf((3.562 - (r75 - 0.0123).log10()) / 0.955)
}

/// DEC-095: the user's measured salinity if they gave one, otherwise the Bateman-Konen inverse of
/// the resistivity sample. A non-finite or non-positive entry is NOT a measurement and falls back.
fn measured_or_derived(measured: Option<f64>, r_sample: f64, t_sample_f: f64) -> f64 {
    match measured {
        Some(s) if s.is_finite() && s > 0.0 => s,
        _ => salinity_ppm(r_sample, t_sample_f),
    }
}

/// Dual-water diffuse-layer expansion factor: α = sqrt(20455 / S) below 20,455 ppm NaCl, held at
/// `alpha_max`. Returns **(held, unheld)** so a caller can say the ceiling bound: the reference spec
/// writes this factor with no ceiling at all (`docs/multimin_ref_spec.md:60`), so a run that reaches
/// ours has departed from the spec, and a departure nothing reports is a silent one. A ceiling below
/// 1.0 would REDUCE the diffuse layer rather than limit its expansion, which is not what the
/// parameter means, so it falls back to the shipped 5.0 rather than being honoured.
fn alpha_expansion(salinity: f64, alpha_max: f64) -> (f64, f64) {
    if salinity > 0.0 && salinity < 20_455.0 {
        let raw = (20_455.0 / salinity).sqrt();
        let cap = if alpha_max.is_finite() && alpha_max >= 1.0 { alpha_max } else { 5.0 };
        (raw.min(cap), raw)
    } else {
        (1.0, 1.0)
    }
}

pub fn fluid_calc(p: &FluidProps) -> FluidCalc {
    fluid_calc_at(p, p.ftemp_f)
}

/// Fluid quantities at an explicit formation temperature `ftemp_f` (°F). This is `fluid_calc` with the
/// temperature supplied by the caller — when an FTEMP curve drives temperature the T-dependent parts
/// (cw, cmf, cbw and the auto CT/CXO uncertainties) are recomputed per depth. The salinities and the α
/// expansion come from the Rw/Rmf *sample* temperatures, so they do NOT vary with formation temperature
/// and stay identical to `fluid_calc(p)`.
pub fn fluid_calc_at(p: &FluidProps, ftemp_f: f64) -> FluidCalc {
    let w = 0.75 * p.m + 0.25 * p.n;
    let w = if w.is_finite() && w > 0.5 { w } else { 2.0 };
    let cw = 1.0 / arps_f(p.rw, p.rw_temp_f, ftemp_f).max(1e-4);
    // Oil-base mud: no water filtrate invades, so the water in the flushed zone IS the formation
    // water and the filtrate resistivity does not apply. docs/multimin_ref_spec.md section F2
    // records the three statements this follows: RMF is not applicable under oil-base mud, the
    // flushed-zone waters are formation water with alpha from the formation-water salinity, and
    // the CXO uncertainty is a function of RW. Before this the filtrate conductivity was used
    // whatever the mud, so one resistivity read by both zones was explained with two waters.
    let oil_mud = p.mud_type.eq_ignore_ascii_case("OIL");
    let cmf = if oil_mud { cw } else { 1.0 / arps_f(p.rmf, p.rmf_temp_f, ftemp_f).max(1e-4) };
    let t_c = (ftemp_f - 32.0) * 5.0 / 9.0;
    let theory_cbw = |t_c: f64| 0.0007 * (t_c + 8.5) * (t_c + 298.0);
    // DEC-095: a salinity the user MEASURED outranks one back-calculated from Rw. The Bateman-Konen
    // inverse assumes pure NaCl; a water analysis does not have to.
    let sal_w = measured_or_derived(p.salinity_w_ppm, p.rw, p.rw_temp_f);
    let sal_mf = if oil_mud { sal_w } else { measured_or_derived(p.salinity_mf_ppm, p.rmf, p.rmf_temp_f) };
    let (alpha_u, alpha_u_raw) = alpha_expansion(sal_w, p.alpha_max);
    let (alpha_x, alpha_x_raw) = if oil_mud {
        (alpha_u, alpha_u_raw)
    } else {
        alpha_expansion(sal_mf, p.alpha_max)
    };
    // A typed bound-water conductivity is the unflushed zone's, as picked: it already holds
    // whatever expansion that zone has, so it is NOT divided by alpha_u again. The flushed zone
    // takes it in the ratio alpha_u / alpha_x, and it moves with formation temperature the way
    // the theory value does (docs/multimin_ref_spec.md section F4). `cbw` stays the alpha = 1
    // value, so `cbw_u = cbw / alpha_u` holds on both paths.
    let typed_cwb = p.cwb.filter(|v| v.is_finite() && *v > 0.0);
    let cbw = match typed_cwb {
        Some(typed) => {
            let typed_at_f = p.cwb_temp_f.filter(|t| t.is_finite()).unwrap_or(p.ftemp_f);
            let typed_at_c = (typed_at_f - 32.0) * 5.0 / 9.0;
            typed * theory_cbw(t_c) / theory_cbw(typed_at_c) * alpha_u
        }
        None => theory_cbw(t_c),
    };
    FluidCalc {
        w,
        cw,
        cmf,
        cbw,
        cbw_x: cbw / alpha_x,
        cbw_u: cbw / alpha_u,
        alpha_x,
        alpha_u,
        alpha_uncapped_x: alpha_x_raw,
        alpha_uncapped_u: alpha_u_raw,
        salinity_w_ppm: sal_w,
        salinity_mf_ppm: sal_mf,
        u_ct: 0.03 * cw.powf(1.0 / w),
        u_cxo: 0.03 * cmf.powf(1.0 / w),
    }
}

/// Clay-bound-water multiplier k so that v_bw = k · v_dryclay (reference spec 5.03):
/// k = α · 96 · CEC[meq/g] · ρ_clay[g/cc] / (T°C + 298).
fn bndwat_multiplier(cec: f64, rho_gcc: f64, t_c: f64, alpha: f64) -> f64 {
    alpha * 96.0 * cec * rho_gcc / (t_c + 298.0)
}

/// Bound-water multiplier k (v_bw = k · v_dryclay) for one clay under the chosen porosity source.
///   CEC → α·96·CEC·ρ/(T+298)            (salinity/temperature-dependent, reference spec 5.03)
///   WCP → φ_clay/(1−φ_clay)             (geometric; V_wetclay = V_dryclay/(1−φ))
/// The WCP route uses the geometric form only for a *physical* φ. A degenerate φ ≥
/// [`WCP_PHYSICAL_CEILING`] — e.g. Techlog's smectite placeholder φ = 1.0, which Techlog itself
/// consumes only post-solve with a 1e-4 floor, never as an inversion constraint — falls back to the
/// CEC-calibrated multiplier so the two sources *agree* for that clay (smectite CEC=1.0 → k≈0.6)
/// instead of a 0.95-clamped k≈19 that would swamp the BNDWAT constraint.
fn bound_water_multiplier(source: PorositySource, cec: f64, wcp: f64, rho: f64, t_c: f64, alpha: f64) -> f64 {
    let cec_k = if cec > 0.0 { bndwat_multiplier(cec, rho, t_c, alpha) } else { 0.0 };
    match source {
        PorositySource::Cec => cec_k,
        PorositySource::WetClayPorosity => {
            if wcp > 0.0 && wcp < WCP_PHYSICAL_CEILING {
                wcp / (1.0 - wcp)
            } else if wcp >= WCP_PHYSICAL_CEILING {
                cec_k
            } else {
                0.0
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Wet-clay → dry-clay endpoint conversion (from a multimin parameter workbook)
// ---------------------------------------------------------------------------

/// Wet-clay log readings picked in a shale interval, plus the assumed dry-clay
/// density (2.70 marine / 2.78 deltaic in one study).
#[derive(Debug, Clone, Deserialize)]
pub struct WetClayInput {
    pub rhob_wet: f64,
    pub nphi_wet: f64,
    pub gr_wet: f64,
    #[serde(default)]
    pub dt_wet: Option<f64>,
    pub rho_dry: f64,
    /// Current fluid properties — the CEC equivalent uses their T and α_u so the
    /// solver's BNDWAT constraint reproduces the φ_clay bookkeeping exactly.
    #[serde(default)]
    pub fluid: Option<FluidProps>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DryClayCalc {
    /// Clay-bound porosity — the water fraction of the WET clay volume.
    pub phi_clay: f64,
    pub rhob_dry: f64,
    pub nphi_dry: f64,
    pub gr_dry: f64,
    pub dt_dry: Option<f64>,
    /// Bound-water tie for the dry-clay framework: v_bw = cbw_ratio · v_dryclay
    /// (CBW = φ_clay · V_wetclay and V_wetclay = V_dryclay / (1 − φ_clay)).
    pub cbw_ratio: f64,
    /// CEC (meq/g) that makes the solver's Dual-Water BNDWAT constraint enforce
    /// exactly cbw_ratio at the given fluid conditions — set it on the clay
    /// component together with the dry endpoints.
    pub cec_equiv: f64,
}

/// The xlsx conversion, verbatim (water at 1.00 g/cc and 189 µs/ft):
///   φ_clay   = (ρ_dry − ρ_wet) / (ρ_dry − 1.0)
///   NPHI_dry = (NPHI_wet − φ_clay) / (1 − φ_clay)
///   GR_dry   =  GR_wet / (1 − φ_clay)
///   DT_dry   = (DT_wet − 189·φ_clay) / (1 − φ_clay)
/// Deck slide 59 confirms the bookkeeping: bound water is an explicit solved
/// fluid volume (SWB = V_bw / PHIT), which is what cbw_ratio/cec_equiv feed.
pub fn dry_clay_calc(inp: &WetClayInput) -> Result<DryClayCalc, String> {
    const RHO_W: f64 = 1.0;
    const DT_W: f64 = 189.0;
    if !(inp.rhob_wet > RHO_W) {
        return Err("wet-clay RHOB must exceed 1.0 g/cc (the water density)".into());
    }
    if !(inp.rho_dry > inp.rhob_wet) {
        return Err("dry-clay density must exceed the wet-clay RHOB reading".into());
    }
    if !(inp.nphi_wet > 0.0 && inp.nphi_wet <= 1.0) {
        return Err("wet-clay NPHI must be a fraction in (0, 1] v/v — not percent".into());
    }
    if !(inp.gr_wet > 0.0) {
        return Err("wet-clay GR must be positive".into());
    }
    let phi = (inp.rho_dry - inp.rhob_wet) / (inp.rho_dry - RHO_W);
    let dry = 1.0 - phi;
    if let Some(d) = inp.dt_wet {
        if !(d > DT_W * phi) {
            return Err(format!(
                "wet-clay DT must exceed the water term 189·φ_clay = {:.1} µs/ft",
                DT_W * phi
            ));
        }
    }
    let cbw_ratio = phi / dry;
    let (t_c, alpha) = match &inp.fluid {
        Some(p) => ((p.ftemp_f - 32.0) * 5.0 / 9.0, fluid_calc(p).alpha_u),
        None => (25.0, 1.0),
    };
    // Invert bndwat_multiplier (the clay's RHOB endpoint becomes ρ_dry on apply).
    let cec_equiv = cbw_ratio * (t_c + 298.0) / (alpha * 96.0 * inp.rho_dry);
    Ok(DryClayCalc {
        phi_clay: phi,
        rhob_dry: inp.rho_dry,
        nphi_dry: (inp.nphi_wet - phi) / dry,
        gr_dry: inp.gr_wet / dry,
        dt_dry: inp.dt_wet.map(|d| (d - DT_W * phi) / dry),
        cbw_ratio,
        cec_equiv,
    })
}

// ---------------------------------------------------------------------------
// Fluid-property autofill from the precalc module's output curves
// ---------------------------------------------------------------------------

/// Zone-averaged fluid entries read from precalc outputs (FTEMP_F in °F and RMF
/// in ohmm at formation temperature). `None` when the curve has no finite sample
/// in the interval — precalc has not been run, or the zone is empty.
#[derive(Debug, Clone, Serialize)]
pub struct PrecalcFluid {
    pub ftemp_f: Option<f64>,
    pub rmf: Option<f64>,
    pub n_ftemp: usize,
    pub n_rmf: usize,
}

pub fn fluid_from_precalc(
    db: &Mutex<Connection>,
    well_id: &str,
    top: Option<f64>,
    bottom: Option<f64>,
) -> Result<PrecalcFluid, String> {
    let conn = db.lock().unwrap();
    let names = vec!["FTEMP_F".to_string(), "RMF".to_string()];
    let (depth, cols) = fetch_curve_frame(&conn, well_id, &names).map_err(|e| e.to_string())?;
    let in_range = |d: f32| -> bool {
        let d = d as f64;
        top.is_none_or(|t| d >= t) && bottom.is_none_or(|b| d <= b)
    };
    let mean_of = |name: &str| -> (Option<f64>, usize) {
        let col = cols.get(name).expect("requested curve present");
        let mut s = 0.0;
        let mut n = 0usize;
        for (i, v) in col.iter().enumerate() {
            if v.is_finite() && depth[i].is_finite() && in_range(depth[i]) {
                s += *v as f64;
                n += 1;
            }
        }
        (if n > 0 { Some(s / n as f64) } else { None }, n)
    };
    let (ftemp_f, n_ftemp) = mean_of("FTEMP_F");
    let (rmf, n_rmf) = mean_of("RMF");
    Ok(PrecalcFluid { ftemp_f, rmf, n_ftemp, n_rmf })
}

// ---------------------------------------------------------------------------
// Run
// ---------------------------------------------------------------------------

const SIGMA_CONSTRAINT: f64 = 0.01; // nominal Tool-constraint uncertainty

/// Sane per-sample FTEMP window (°F). Outside it a curve value is bad data — null sentinels
/// (−999.25, +999.25), zero fills, etc. — so a per-depth FTEMP that is not finite or falls outside this
/// range reverts to the constant fluid temperature instead of feeding a nonsensical T into the fluid
/// calc. The floor (below freezing) and ceiling (hotter than any real reservoir, ~315 °C) bracket every
/// physical formation temperature while rejecting the common ±999.25 / 9999 fills.
const FTEMP_MIN_F: f64 = 32.0;
const FTEMP_MAX_F: f64 = 600.0;

/// The unit a formation-temperature curve is DECLARED in.
///
/// The fluid calc works in degF, and until this existed the curve's numbers were simply taken as
/// degF whatever they were. The LAS import stores a degF FTEMP in degC, so the most natural curve
/// to pick - the delivered `FTEMP` - arrived 110 where 230 was meant, still inside the sane range
/// above, and moved every temperature-dependent quantity with nothing on the log to show it
/// (measured on a real shaly interval: SWT 0.88 with the fixed temperature, 0.99 with the curve).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FtempUnit {
    DegF,
    DegC,
}

impl FtempUnit {
    fn to_deg_f(self, value: f64) -> f64 {
        match self {
            FtempUnit::DegF => value,
            FtempUnit::DegC => value * 9.0 / 5.0 + 32.0,
        }
    }
}

/// Reads the declared unit of the temperature curve, or refuses by name.
///
/// Only the two spellings this application itself writes are accepted (`degF` / `degC`, any case):
/// precalc declares them, and the import rule converts a curve labelled `DEGF` and relabels it
/// `DEGC`. A bare `F`, `DEG F` or no unit at all is refused rather than guessed - 200 read in the
/// wrong unit is a plausible temperature either way, which is exactly why it cannot be inferred.
fn ftemp_curve_unit(curve: &str, declared: Option<&str>) -> Result<FtempUnit, String> {
    let fix = "Choose a curve declared in degF or degC in FTEMP curve (Precalc writes FTEMP in degC and FTEMP_F in degF), or leave FTEMP curve blank to use the fixed formation temperature";
    match declared.map(str::trim).filter(|unit| !unit.is_empty()) {
        Some(unit) if unit.eq_ignore_ascii_case("degF") => Ok(FtempUnit::DegF),
        Some(unit) if unit.eq_ignore_ascii_case("degC") => Ok(FtempUnit::DegC),
        Some(unit) => Err(format!(
            "temperature curve {curve} is declared in '{unit}' - SandiMin reads temperature in degF or degC only and will not guess what '{unit}' means. {fix}"
        )),
        None => Err(format!(
            "temperature curve {curve} has no declared unit - the same number is a plausible temperature in degF and in degC, so SandiMin will not guess. {fix}"
        )),
    }
}

/// Wet-Clay-Porosity route: the largest φ_clay we treat as a real geometric porosity.
/// Techlog's real clays sit at φ ≤ 0.156; only smectite carries φ = 1.0, and that value
/// is a *post-solve* placeholder (Techlog floors 1−φ at 1e-4 for wet-clay-volume output,
/// never as an inversion constraint). φ ≥ this ceiling means "bound water ≥ dry-clay
/// volume" — not a usable geometric porosity for a solver constraint — so we defer to the
/// CEC-derived multiplier for that clay instead of letting k = φ/(1−φ) approach the pole.
const WCP_PHYSICAL_CEILING: f64 = 0.5;

struct ZoneSets {
    /// Unity coefficients (1 for minerals/clays/U-and-shared fluids, 0 for X fluids).
    unity: Vec<f64>,
    clays: Vec<usize>,
    x_water: Vec<usize>,
    u_water: Vec<usize>,
    x_hc: Vec<usize>,
    u_hc: Vec<usize>,
    x_bw: Vec<usize>,
    u_bw: Vec<usize>,
    x_fluids: Vec<usize>,
    u_fluids: Vec<usize>,
    /// Special fluids. Flushed zone only (a run refuses one anywhere else). They are in
    /// `x_fluids` too: pore volume, and part of the tie between the two zones.
    x_spc: Vec<usize>,
    /// The pore fluids the flushed-zone conductivity equation sees: every flushed fluid EXCEPT a
    /// special one, which adds neither conductivity nor pore volume there (section E3).
    x_cond: Vec<usize>,
    has_split: bool,
}

fn classify(comps: &[Component]) -> ZoneSets {
    let n = comps.len();
    let mut z = ZoneSets {
        unity: vec![0.0; n],
        clays: vec![],
        x_water: vec![],
        u_water: vec![],
        x_hc: vec![],
        u_hc: vec![],
        x_bw: vec![],
        u_bw: vec![],
        x_fluids: vec![],
        u_fluids: vec![],
        x_spc: vec![],
        x_cond: vec![],
        has_split: false,
    };
    for (i, c) in comps.iter().enumerate() {
        let is_fluid = c.kind.eq_ignore_ascii_case("fluid");
        let zone = c.zone.trim().to_uppercase();
        if !is_fluid {
            z.unity[i] = 1.0;
            if c.kind.eq_ignore_ascii_case("clay") {
                z.clays.push(i);
            }
            continue;
        }
        let in_x = zone != "U"; // X or shared
        let in_u = zone != "X"; // U or shared
        if in_u {
            z.unity[i] = 1.0;
            z.u_fluids.push(i);
        }
        if in_x {
            z.x_fluids.push(i);
        }
        let special = c.fluid_type.trim().eq_ignore_ascii_case("special");
        if in_x && !special {
            z.x_cond.push(i);
        }
        match c.fluid_type.trim().to_lowercase().as_str() {
            "special" => {
                if in_x {
                    z.x_spc.push(i);
                }
            }
            "bound_water" => {
                if in_x {
                    z.x_bw.push(i);
                }
                if in_u {
                    z.u_bw.push(i);
                }
            }
            "oil" | "gas" => {
                if in_x {
                    z.x_hc.push(i);
                }
                if in_u {
                    z.u_hc.push(i);
                }
            }
            _ => {
                if in_x {
                    z.x_water.push(i);
                }
                if in_u {
                    z.u_water.push(i);
                }
            }
        }
    }
    // A real X/U split exists only if some fluid is exclusive to each zone.
    let has_x_only = comps.iter().any(|c| c.kind.eq_ignore_ascii_case("fluid") && c.zone.eq_ignore_ascii_case("X"));
    let has_u_only = comps.iter().any(|c| c.kind.eq_ignore_ascii_case("fluid") && c.zone.eq_ignore_ascii_case("U"));
    z.has_split = has_x_only && has_u_only;
    z
}

/// Scale the volumes at `idx` so they sum to `target`, preserving their relative split (even split
/// when they are all ~0). The post-solve Sw models use it to impose Sw·φe on the water set and
/// (1−Sw)·φe on the HC set without changing φe — so PHIE and hard unity stay exactly as solved.
fn set_group(x: &mut [f64], idx: &[usize], target: f64) {
    if idx.is_empty() {
        return;
    }
    let cur: f64 = idx.iter().map(|&c| x[c]).sum();
    if cur > 1e-12 {
        let s = target / cur;
        for &c in idx {
            x[c] *= s;
        }
    } else {
        let each = target / idx.len() as f64;
        for &c in idx {
            x[c] = each;
        }
    }
}

/// Scale a response row by an equation weight (row·w) — one equation's contribution to A.
fn scaled(row: &[f64], w: f64) -> Vec<f64> {
    row.iter().map(|e| e * w).collect()
}

/// What the Indonesia equation needs when it is solved INSIDE the inversion against a wet
/// clay/shale (docs/multimin_ref_spec.md section E2).
#[derive(Debug, Clone, Copy)]
struct IndonesiaWet {
    /// Component index of the one wet clay/shale.
    shale: usize,
    /// Its resistivity, ohm.m.
    rsh: f64,
    /// Shale exponent coefficient: the shale term is Vsh^(1 - k Vsh / 2). k = 1 is the full form.
    k: f64,
    m: f64,
    n: f64,
    a: f64,
}

/// The square root of the conductivity (mho/m) the Indonesia equation predicts for one zone:
///
///   sqrt(C) = [ Vsh^(1 - k Vsh / 2) / sqrt(Rsh) + phi^(m/2) sqrt(Cw / a) ] Sw^(n/2)
///
/// `phi` is the sum of the zone's fluids and `Sw` its waters over that sum (1 where the zone holds
/// no fluid). The square-root form is the one the equation is linear-ish in, and the one the fit
/// is weighted in: the automatic uncertainty is 0.03 sqrt(Cw) on sqrt(C).
fn indonesia_root_c(p: &IndonesiaWet, v: &[f64], zone_fluids: &[usize], zone_waters: &[usize], c_water: f64) -> f64 {
    let vsh = v[p.shale].max(0.0);
    let phi = zone_fluids.iter().map(|&i| v[i]).sum::<f64>().max(0.0);
    let water = zone_waters.iter().map(|&i| v[i]).sum::<f64>().max(0.0);
    let sw = if phi > 1e-12 { (water / phi).min(1.0) } else { 1.0 };
    let shale_term = if vsh > 0.0 { vsh.powf(1.0 - p.k * vsh / 2.0) / p.rsh.sqrt() } else { 0.0 };
    (shale_term + phi.powf(p.m / 2.0) * (c_water / p.a).sqrt()) * sw.powf(p.n / 2.0)
}

/// The conductivity (mho/m) the dual-water equation predicts for one zone
/// (docs/multimin_ref_spec.md section E5):
///
///   C = phit^m Swt^n / a [ Cw + (Swb / Swt)(Cbw - Cw) ]
///     = phit^(m-1) Swt^(n-1) (free Cw + bound Cbw) / a
///
/// `phit` is the zone's pore volume and `Swt` its waters over that. The second line is the first
/// with the saturations written as volumes, which leaves no division by Swt.
///
/// `silent` is a special fluid: a water of ZERO conductivity. It is in `pore`, it counts in Swt,
/// and it adds nothing to the conducting sum (section E3, read off the reference's results).
#[allow(clippy::too_many_arguments)]
fn dual_water_c(m: f64, n: f64, a: f64, v: &[f64], pore: &[usize], free: &[usize], bound: &[usize], silent: &[usize], c_water: f64, c_bound: f64) -> f64 {
    let sum = |idx: &[usize]| idx.iter().map(|&i| v[i]).sum::<f64>().max(0.0);
    let (phit, free, bound) = (sum(pore), sum(free), sum(bound));
    let water = free + bound + sum(silent);
    if !(phit > 1e-12) || !(water > 1e-12) {
        return 0.0;
    }
    let swt = (water / phit).min(1.0);
    phit.powf(m - 1.0) * swt.powf(n - 1.0) * (free * c_water + bound * c_bound) / a
}

/// The equation a conductivity reading is predicted with when it is solved INSIDE the inversion.
#[derive(Debug, Clone, Copy)]
enum CondModel {
    /// A wet clay/shale: the Indonesia equation, fitted in sqrt(C) (section E2).
    Indonesia(IndonesiaWet),
    /// Dry clay and bound water: the dual-water equation, fitted in C^(1/w) (section E5). The
    /// water conductivities and w ride on each reading, because they follow the temperature.
    DualWater { m: f64, n: f64, a: f64 },
}

/// One live conductivity reading for an in-inversion solve, already in the domain it is fitted
/// in: sqrt(C) for Indonesia, C^(1/w) for dual water.
#[derive(Debug, Clone, Copy)]
struct CondReading {
    tool: usize,
    is_ct: bool,
    target: f64,
    weight: f64,
    c_water: f64,
    /// Dual water only: the bound-water conductivity of this reading's zone, and w.
    c_bound: f64,
    w: f64,
}

impl CondReading {
    fn predict(&self, model: &CondModel, zs: &ZoneSets, v: &[f64]) -> f64 {
        match model {
            CondModel::Indonesia(p) => {
                if self.is_ct {
                    indonesia_root_c(p, v, &zs.u_fluids, &zs.u_water, self.c_water)
                } else {
                    indonesia_root_c(p, v, &zs.x_cond, &zs.x_water, self.c_water)
                }
            }
            CondModel::DualWater { m, n, a } => {
                // A special fluid is flushed-zone only, and here it is pore volume: a water that
                // does not conduct. (The Indonesia equation above leaves it out altogether.)
                let none: &[usize] = &[];
                let (pore, free, bound, silent) = if self.is_ct { (&zs.u_fluids, &zs.u_water, &zs.u_bw, none) } else { (&zs.x_fluids, &zs.x_water, &zs.x_bw, zs.x_spc.as_slice()) };
                dual_water_c(*m, *n, *a, v, pore, free, bound, silent, self.c_water, self.c_bound).powf(1.0 / self.w)
            }
        }
    }
}

/// The lithology coefficient K of the neutron excavation effect for a mineral, by its library name
/// (docs/multimin_ref_spec.md section F5). Calcite is 1.046 and every other mineral met in the
/// reference suite's results is 1; both were read off those results, and 1.046 is also the
/// published limestone value (Schlumberger, Log Interpretation Principles/Applications, 1987,
/// pages 5-51 to 5-53). `None` is dolomite: a value is published for it, but no result holds
/// dolomite beside a hydrocarbon to confirm it against, so a run refuses instead of assuming one.
fn excavation_coefficient(name: &str) -> Option<f64> {
    match name.trim().to_uppercase().as_str() {
        "CALCITE" => Some(1.046),
        "DOLOMITE" => None,
        _ => Some(1.0),
    }
}

/// The run-wide half of the excavation effect: which components are the fluids the neutron log
/// reads, which are minerals, and each mineral's lithology coefficient less one.
#[derive(Debug, Clone)]
struct ExcavationLith {
    fluids: Vec<usize>,
    minerals: Vec<usize>,
    excess: Vec<f64>,
}

impl ExcavationLith {
    /// Refuses, by name, a mineral whose coefficient is not confirmed.
    fn of(comps: &[Component], zs: &ZoneSets) -> Result<Self, String> {
        let mut minerals = Vec::new();
        let mut excess = vec![0.0f64; comps.len()];
        for (i, c) in comps.iter().enumerate() {
            if !c.kind.eq_ignore_ascii_case("mineral") {
                continue;
            }
            let Some(k) = excavation_coefficient(&c.name) else {
                return Err(format!("the model holds {} beside a hydrocarbon and Neutron excavation effect is on - the correction needs a lithology coefficient for every mineral, and none is confirmed for {} in this build. Untick Neutron excavation effect to run without the correction", c.name, c.name));
            };
            minerals.push(i);
            excess[i] = k - 1.0;
        }
        Ok(Self { fluids: zs.x_fluids.clone(), minerals, excess })
    }

    /// K at these volumes: one, plus each mineral's excess weighted by its share of the minerals.
    /// Clays and fluids are not counted. With no mineral in the rock it is one.
    fn k(&self, v: &[f64]) -> f64 {
        let all: f64 = self.minerals.iter().map(|&i| v[i]).sum();
        if all > 1e-9 {
            1.0 + self.minerals.iter().map(|&i| self.excess[i] * v[i]).sum::<f64>() / all
        } else {
            1.0
        }
    }
}

/// The neutron log read with the excavation effect (docs/multimin_ref_spec.md section F5):
///
///   N = sum(v HI) - K (2 H + 0.04)(phi - H)
///
/// `phi` is the volume of the fluids the neutron log reads and `H` their hydrogen, sum(v HI). It
/// is the published K (2 phi^2 SwH + 0.04 phi)(1 - SwH) with SwH = H / phi written out, which
/// leaves no division. Nothing is clipped: where the fluids' hydrogen index is above one the term
/// adds, as it does in the reference suite's results.
#[derive(Debug, Clone)]
struct NeutronReading<'a> {
    tool: usize,
    /// Hydrogen index of every component at this depth: the neutron row, unweighted.
    row: Vec<f64>,
    target: f64,
    weight: f64,
    lith: &'a ExcavationLith,
}

impl NeutronReading<'_> {
    /// (phi, H) of the fluids the neutron log reads.
    fn fluids(&self, v: &[f64]) -> (f64, f64) {
        self.lith.fluids.iter().fold((0.0, 0.0), |(phi, h), &i| (phi + v[i], h + v[i] * self.row[i]))
    }

    fn predict(&self, v: &[f64]) -> f64 {
        let linear: f64 = self.row.iter().zip(v).map(|(r, x)| r * x).sum();
        let (phi, h) = self.fluids(v);
        linear - self.lith.k(v) * (2.0 * h + 0.04) * (phi - h)
    }

    /// The slope of [`Self::predict`] in every volume, exact.
    fn gradient(&self, v: &[f64]) -> Vec<f64> {
        let (phi, h) = self.fluids(v);
        let (k, excavated) = (self.lith.k(v), (2.0 * h + 0.04) * (phi - h));
        let mut g = self.row.clone();
        for &i in &self.lith.fluids {
            let hi = self.row[i];
            g[i] -= k * (2.0 * hi * (phi - h) + (2.0 * h + 0.04) * (1.0 - hi));
        }
        let all: f64 = self.lith.minerals.iter().map(|&i| v[i]).sum();
        if all > 1e-9 {
            let weighted: f64 = self.lith.minerals.iter().map(|&i| self.lith.excess[i] * v[i]).sum();
            for &i in &self.lith.minerals {
                g[i] -= excavated * (self.lith.excess[i] * all - weighted) / (all * all);
            }
        }
        g
    }
}

/// The quantity an in-inversion solve minimises: the squared weighted residuals of the linear rows
/// plus those of the conductivity readings, the latter in the domain of their equation, plus that
/// of a neutron log read with the excavation effect. `p` is the equation of `readings` and may be
/// absent only when there are none.
fn reading_misfit(a: &[Vec<f64>], b: &[f64], readings: &[CondReading], p: Option<&CondModel>, neutron: Option<&NeutronReading>, zs: &ZoneSets, v: &[f64]) -> f64 {
    let linear: f64 = a
        .iter()
        .zip(b)
        .map(|(row, rhs)| {
            let d = row.iter().zip(v).map(|(r, x)| r * x).sum::<f64>() - rhs;
            d * d
        })
        .sum();
    let nonlinear: f64 = match p {
        Some(p) => readings
            .iter()
            .map(|r| {
                let d = (r.predict(p, zs, v) - r.target) * r.weight;
                d * d
            })
            .sum(),
        None => 0.0,
    };
    let excavated = neutron.map_or(0.0, |r| {
        let d = (r.predict(v) - r.target) * r.weight;
        d * d
    });
    linear + nonlinear + excavated
}

/// min ||A v - b||^2 + sum_k ((f_k(v) - t_k) w_k)^2 under the same bounds and unity as the linear
/// solve, where each f_k is the response of `p`. Levenberg-Marquardt: the response is replaced
/// by its tangent at the current volumes and the bounded linear problem is solved; a step that does
/// not lower the TRUE misfit is retried closer to the current volumes (a damping row per moving
/// volume) until it does, and a step that does is followed by a longer one. Every iterate comes
/// out of the bounded solve, so bounds and unity hold throughout.
///
/// Neither equation can be made linear. Indonesia: the shale exponent depends on the shale volume
/// and the porosity exponent is below one. Dual water: the pore volume and the total water
/// saturation carry their own exponents. The linear dual-water row is a different mixing law, not
/// this equation in another form - it is where the dual-water search starts.
///
/// A neutron log read with the excavation effect is one more such response (section F5). It can
/// be the only one, in which case `p` is absent and there are no `readings`.
#[allow(clippy::too_many_arguments)]
fn solve_with_readings(
    a: &[Vec<f64>],
    b: &[f64],
    readings: &[CondReading],
    p: Option<&CondModel>,
    neutron: Option<&NeutronReading>,
    zs: &ZoneSets,
    unity_c: Option<&[f64]>,
    lo: &[f64],
    hi: &[f64],
    n: usize,
    start: &[f64],
) -> Option<BoundedSolve> {
    search_with_readings(a, b, readings, p, neutron, zs, unity_c, lo, hi, n, start, SEARCH_STEPS)
}

/// The most steps one search may take before it is reported as not converged.
///
/// Where the logs fit poorly - a shale whose resistivity the model cannot reach - the tangent the
/// search steps along is a poor guide, and each step gains little: the search still closes on its
/// minimum, but slowly. Measured on one field study (docs/multimin_ref_spec.md section H2), the
/// slowest search needed 6,214 steps. At 200 steps one sample in two hundred was cut short, up to
/// 0.003 of a volume away from where it was going. This leaves room above the slowest seen; a
/// search that is still moving here is reported, as before.
const SEARCH_STEPS: usize = 20_000;

/// [`solve_with_readings`] with the step limit given, so a test can show a slow sample for what
/// it is.
#[allow(clippy::too_many_arguments)]
fn search_with_readings(
    a: &[Vec<f64>],
    b: &[f64],
    readings: &[CondReading],
    p: Option<&CondModel>,
    neutron: Option<&NeutronReading>,
    zs: &ZoneSets,
    unity_c: Option<&[f64]>,
    lo: &[f64],
    hi: &[f64],
    n: usize,
    start: &[f64],
    max_steps: usize,
) -> Option<BoundedSolve> {
    let misfit = |v: &[f64]| -> f64 { reading_misfit(a, b, readings, p, neutron, zs, v) };
    let mut v = start.to_vec();
    let mut cost = misfit(&v);
    // Only the fluids, and a wet shale, move the conductivity response, so only they are
    // differentiated, and only they are damped.
    let mut moving: Vec<usize> = match p {
        Some(CondModel::Indonesia(wet)) => vec![wet.shale],
        _ => Vec::new(),
    };
    for &i in zs.u_fluids.iter().chain(&zs.x_fluids) {
        if !moving.contains(&i) {
            moving.push(i);
        }
    }
    const STEP: f64 = 1e-6;
    // The damping is in the units of the rows: a volume held to within about 1/sqrt(damping).
    let mut damping = 0.0f64;
    for _ in 0..max_steps {
        let mut a2 = a.to_vec();
        let mut b2 = b.to_vec();
        // The neutron log's tangent is exact, and it is in every volume: the minerals carry the
        // linear part and the lithology coefficient.
        if let Some(r) = neutron {
            let grad = r.gradient(&v);
            let at_v: f64 = grad.iter().zip(&v).map(|(g, x)| g * x).sum();
            a2.push(grad.iter().map(|g| g * r.weight).collect());
            b2.push((r.target - r.predict(&v) + at_v) * r.weight);
        }
        for r in readings {
            // Conductivity readings come with their equation; without one there are none.
            let Some(p) = p else { break };
            let here = r.predict(p, zs, &v);
            let mut grad = vec![0.0f64; n];
            for &i in &moving {
                // Forward difference, backward at the upper bound: a volume never leaves [0, hi],
                // so the slope is taken on the side the solve can move to.
                let mut probe = v.clone();
                let h = if v[i] + STEP <= hi[i] { STEP } else { -STEP };
                probe[i] += h;
                grad[i] = (r.predict(p, zs, &probe) - here) / h;
            }
            let at_v: f64 = grad.iter().zip(&v).map(|(g, x)| g * x).sum();
            a2.push(grad.iter().map(|g| g * r.weight).collect());
            b2.push((r.target - here + at_v) * r.weight);
        }
        // Try this tangent with more and more damping until the true misfit drops.
        let mut taken: Option<(Vec<f64>, f64)> = None;
        loop {
            let mut a3 = a2.clone();
            let mut b3 = b2.clone();
            if damping > 0.0 {
                let w = damping.sqrt();
                for &i in &moving {
                    let mut row = vec![0.0f64; n];
                    row[i] = w;
                    a3.push(row);
                    b3.push(w * v[i]);
                }
            }
            let step = solve_boxed_lsq(&a3, &b3, unity_c, lo, hi, n)?;
            let c = misfit(&step.v);
            if c < cost {
                taken = Some((step.v, c));
                damping = if damping > 1e-3 { damping / 10.0 } else { 0.0 };
                break;
            }
            damping = if damping > 0.0 { damping * 10.0 } else { 1.0 };
            if damping > 1e12 {
                break;
            }
        }
        match taken {
            // No step, however short, lowers the misfit: this is the minimum the search can reach.
            None => return Some(BoundedSolve { v, converged: true }),
            Some((next, c)) => {
                let moved = next.iter().zip(&v).map(|(x, y)| (x - y).abs()).fold(0.0, f64::max);
                let gained = cost - c;
                v = next;
                cost = c;
                if moved < 1e-9 || gained < 1e-12 * (1.0 + cost) {
                    return Some(BoundedSolve { v, converged: true });
                }
            }
        }
    }
    Some(BoundedSolve { v, converged: false })
}

/// Where the Indonesia search begins: what the linear logs alone say (when they can be solved),
/// an even split of the rock, and an even split with no shale. The first two can both lie in the
/// shaly valley, which is why the third is there.
fn indonesia_starts(a: &[Vec<f64>], b: &[f64], p: &IndonesiaWet, zs: &ZoneSets, unity_c: Option<&[f64]>, hi: &[f64], n: usize) -> Vec<Vec<f64>> {
    let mut starts: Vec<Vec<f64>> = Vec::with_capacity(3);
    if let Some(s) = solve_bounded_lsq(a, b, unity_c, hi, n) {
        starts.push(s.v);
    }
    let members = zs.unity.iter().filter(|c| **c > 0.0).count().max(1);
    starts.push(shared_start(zs, n, p.shale, 1.0 / members as f64));
    starts.push(shared_start(zs, n, p.shale, 0.0));
    starts
}

/// The Indonesia misfit has more than one valley: a shaly answer with no porosity and a clean
/// answer with a lot of it can both be places the search cannot improve on, and which one it
/// reaches depends on where it began. So it is run from each of `starts` and the result with the
/// lowest misfit is kept - the incoherence is the method's own measure of which answer is better.
#[allow(clippy::too_many_arguments)]
fn solve_with_readings_from(
    a: &[Vec<f64>],
    b: &[f64],
    readings: &[CondReading],
    p: Option<&CondModel>,
    neutron: Option<&NeutronReading>,
    zs: &ZoneSets,
    unity_c: Option<&[f64]>,
    lo: &[f64],
    hi: &[f64],
    n: usize,
    starts: &[Vec<f64>],
) -> Option<BoundedSolve> {
    let misfit = |v: &[f64]| -> f64 { reading_misfit(a, b, readings, p, neutron, zs, v) };
    let mut best: Option<(BoundedSolve, f64)> = None;
    for start in starts {
        if let Some(found) = solve_with_readings(a, b, readings, p, neutron, zs, unity_c, lo, hi, n, start) {
            let cost = misfit(&found.v);
            if best.as_ref().is_none_or(|(_, kept)| cost < *kept) {
                best = Some((found, cost));
            }
        }
    }
    best.map(|(found, _)| found)
}

/// A feasible point to start the Indonesia solve from: every volume that counts toward unity gets
/// an equal share, except that `shale_share` of the whole is given to the wet clay/shale first, and
/// each flushed-zone-only fluid gets what makes the two zones hold the same pore volume.
fn shared_start(zs: &ZoneSets, n: usize, shale: usize, shale_share: f64) -> Vec<f64> {
    let others = zs.unity.iter().enumerate().filter(|(i, c)| **c > 0.0 && *i != shale).count().max(1);
    let share = (1.0 - shale_share) / others as f64;
    let mut v: Vec<f64> = zs
        .unity
        .iter()
        .enumerate()
        .map(|(i, c)| if i == shale { shale_share } else if *c > 0.0 { share } else { 0.0 })
        .collect();
    v.resize(n, 0.0);
    let x_only: Vec<usize> = zs.x_fluids.iter().copied().filter(|i| zs.unity[*i] == 0.0).collect();
    if !x_only.is_empty() {
        let u_pore: f64 = zs.u_fluids.iter().map(|&i| v[i]).sum();
        for &i in &x_only {
            v[i] = u_pore / x_only.len() as f64;
        }
    }
    v
}

/// A conductivity tool's response row. CT reads the U (virgin) zone against Cw/Cbw_u; CXO the X
/// (flushed) zone against Cmf/Cbw_x. Water and bound-water components take C^(1/w); everything else is
/// 0. The non-zero PATTERN is temperature-independent (it depends only on which components are water in
/// the zone), so it is validated once; an FTEMP curve only moves the values via a per-sample fluid calc.
fn cond_tool_row(is_ct: bool, fc: &FluidCalc, zs: &ZoneSets, n: usize) -> Vec<f64> {
    let inv_w = 1.0 / fc.w;
    let mut row = vec![0.0f64; n];
    if is_ct {
        for &i in &zs.u_water {
            row[i] = fc.cw.powf(inv_w);
        }
        for &i in &zs.u_bw {
            row[i] = fc.cbw_u.powf(inv_w);
        }
    } else {
        for &i in &zs.x_water {
            row[i] = fc.cmf.powf(inv_w);
        }
        for &i in &zs.x_bw {
            row[i] = fc.cbw_x.powf(inv_w);
        }
    }
    row
}

/// BNDWAT soft-constraint rows (Σ k·v_clay − v_bw = 0), one per bound-water set (X and/or U). The
/// multiplier k = `bound_water_multiplier` depends on t_c (and the salinity-driven, T-independent α);
/// the row SET — which clays contribute — is temperature-independent, so callers build it once for the
/// count/DOF and rebuild only the k values per sample when an FTEMP curve varies t_c.
fn bndwat_soft_rows(
    zs: &ZoneSets,
    comps: &[Component],
    source: PorositySource,
    t_c: f64,
    alpha_x: f64,
    alpha_u: f64,
    n: usize,
) -> Vec<Vec<f64>> {
    let mut bw_sets: Vec<(&Vec<usize>, f64)> = Vec::new();
    if !zs.x_bw.is_empty() && zs.x_bw != zs.u_bw {
        bw_sets.push((&zs.x_bw, alpha_x));
    }
    if !zs.u_bw.is_empty() {
        bw_sets.push((&zs.u_bw, alpha_u));
    }
    let mut out = Vec::new();
    for (bw_idx, alpha) in bw_sets {
        let mut row = vec![0.0f64; n];
        let mut any = false;
        for &ci in &zs.clays {
            let c = &comps[ci];
            let rho = *c.endpoints.get("RHOB").unwrap_or(&2.65);
            let k = bound_water_multiplier(source, c.cec, c.wet_clay_porosity, rho, t_c, alpha);
            if k > 0.0 {
                row[ci] = k;
                any = true;
            }
        }
        if any {
            for &bi in bw_idx {
                row[bi] = -1.0;
            }
            out.push(row);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Core calibration — does the solved model reproduce an independent measurement?
// ---------------------------------------------------------------------------

/// Max |depth difference| for tying a core plug to a log sample, as a PHYSICAL SIZE: one metre of
/// hole, the same convention `facies_tie.rs` uses for the same pairing problem.
///
/// AUDIT-2026-08-20 finding 33, which is finding 16's twin - the doc here used to say "the 1.0 m
/// convention already used in `facies_tie.rs`" and cite a file that has since stopped working that
/// way. Both shipped as a bare `f32` compared against depths in whatever unit the project stores,
/// so a FOOT project tied plugs within 1 ft, under a third of the rock, while the dialog went on
/// printing "within 1 m". Quieter than finding 16 only because nothing is written: a plug that
/// fails to tie is dropped from the core RMS and bias, so the calibration silently answers over
/// fewer plugs than the operator believes it read.
const CORE_MATCH_TOL_METRES: f64 = 1.0;

/// [`CORE_MATCH_TOL_METRES`] restated in the unit a project stores its depths in.
fn core_match_tol_in(unit: crate::units::DepthUnit) -> f32 {
    crate::units::metres_in(CORE_MATCH_TOL_METRES, unit) as f32
}

/// Index of the SOLVED log sample closest to `target` within `tol`, or None.
/// Unsolved samples (NaN) are skipped rather than matched, so a plug either lands on a real
/// solved value or is dropped from the statistic. Linear scan: plug counts are in the tens, and
/// this assumes nothing about the depth grid being ascending.
///
/// `tol` is passed rather than read from a constant so it arrives in the SAME unit as `depth`.
fn nearest_solved(depth: &[f32], model: &[f32], target: f32, tol: f32) -> Option<usize> {
    let mut best: Option<usize> = None;
    for i in 0..depth.len().min(model.len()) {
        if !model[i].is_finite() {
            continue;
        }
        let dd = (depth[i] - target).abs();
        if dd > tol {
            continue;
        }
        if best.map_or(true, |b| dd < (depth[b] - target).abs()) {
            best = Some(i);
        }
    }
    best
}

/// RMS and mean signed error of `model` against core plugs `(depth, value)`, over the plugs that
/// tie to a solved sample. None when nothing matched.
fn core_fit(depth: &[f32], model: &[f32], plugs: &[(f32, f32)], tol: f32) -> Option<CoreFit> {
    let mut n = 0usize;
    let mut sse = 0.0f64;
    let mut sum = 0.0f64;
    for &(d, cv) in plugs {
        let Some(i) = nearest_solved(depth, model, d, tol) else { continue;
        };
        let e = model[i] as f64 - cv as f64;
        sse += e * e;
        sum += e;
        n += 1;
    }
    if n == 0 {
        return None;
    }
    Some(CoreFit { n, rms: (sse / n as f64).sqrt() as f32, bias: (sum / n as f64) as f32 })
}

pub fn run_sandimin(
    db: &Mutex<Connection>,
    req: &SandiminRequest,
    progress: Option<&crate::jobs::JobHandle>,
) -> SandiminResult {
    let n = req.components.len();
    if n < 2 {
        return fail("select at least two components");
    }
    let model = req.sw_model;
    // SB-SAT-026: the registry carries identities the solver does not implement; refuse them by
    // name instead of reaching a post-solve branch that cannot exist.
    if !model.solver_selectable() {
        return fail(&solver_refusal(model));
    }
    // A wet clay/shale changes how the conductivity tools are read: there is no bound-water
    // component for the dual-water forms to act on, and the shale's own conductivity enters through
    // the Indonesia equation, which is then solved inside the inversion rather than applied to the
    // result of a linear one (docs/multimin_ref_spec.md section E2).
    let wet_shales: Vec<usize> = req
        .components
        .iter()
        .enumerate()
        .filter(|(_, c)| c.kind.eq_ignore_ascii_case("clay") && c.wet)
        .map(|(i, _)| i)
        .collect();
    let reads_conductivity = req.tools.iter().any(|t| !t.curve.trim().is_empty() && is_cond_key(&t.key));
    let indonesia_wet: Option<IndonesiaWet> = if wet_shales.is_empty() || !reads_conductivity {
        None
    } else {
        if model != SwModel::Indonesia {
            return fail("the model has a wet clay/shale and a resistivity log, but the saturation equation is not Indonesia - a wet clay/shale carries its bound water inside it, so the dual-water and other equations have no bound water to read. Choose Indonesia in Sw equation, or untick Wet on the clay and add a bound-water component");
        }
        if wet_shales.len() > 1 {
            return fail("the model has more than one wet clay/shale - the Indonesia equation here takes one shale resistivity, and how several shales share one term is not something this run will make up. Keep one wet clay/shale, or untick Wet on the others");
        }
        let shale = &req.components[wet_shales[0]];
        if !(shale.resistivity.is_finite() && shale.resistivity > 0.0) {
            return fail(&format!(
                "wet clay/shale {} has no resistivity - it is the shale term of the Indonesia equation and no value is assumed. Enter it in Shale resistivity (ohm.m) for {}",
                shale.name, shale.name
            ));
        }
        if req.components.iter().any(|c| c.fluid_type.trim().eq_ignore_ascii_case("bound_water")) {
            return fail("the model has a wet clay/shale and a bound-water component - a wet clay/shale already holds its bound water, so the two would count it twice. Remove the bound-water component, or untick Wet on the clay");
        }
        let Some(props) = req.fluid.as_ref() else {
            return fail("CT/CXO selected but fluid properties (Rw, Rmf, temperature, m, n) are missing");
        };
        Some(IndonesiaWet { shale: wet_shales[0], rsh: shale.resistivity, k: props.indonesia_k, m: props.m, n: props.n, a: props.archie_a })
    };
    // Dual water, non-linear: the equation itself is solved inside the inversion (section E5).
    // The linear dual-water model keeps its one-pass row. Archie on total porosity is the same
    // reading with the bound water conducting as the free water (section E6).
    let cond_model: Option<CondModel> = match (&indonesia_wet, req.fluid.as_ref()) {
        (Some(wet), _) => Some(CondModel::Indonesia(*wet)),
        (None, Some(props)) if matches!(model, SwModel::DualWaterNonlinear | SwModel::ArchieTotal) && reads_conductivity => Some(CondModel::DualWater { m: props.m, n: props.n, a: props.archie_a }),
        _ => None,
    };
    let dual_water_inside = matches!(cond_model, Some(CondModel::DualWater { .. }));
    let archie_inside = dual_water_inside && model == SwModel::ArchieTotal;
    // With the Indonesia equation inside the inversion there is nothing left to apply afterwards.
    let post_solve = model.is_post_solve() && indonesia_wet.is_none();
    let tools: Vec<&ToolSpec> = req.tools.iter().filter(|t| !t.curve.trim().is_empty()).collect();
    if tools.is_empty() {
        return fail("select at least one input log");
    }
    if req.apply_well_ids.is_empty() {
        return fail("select at least one well to apply to");
    }

    let has_cond = tools.iter().any(|t| is_cond_key(&t.key));
    let fluid = if has_cond {
        match &req.fluid {
            Some(p) => Some(fluid_calc(p)),
            None => return fail("CT/CXO selected but fluid properties (Rw, Rmf, temperature, m, n) are missing"),
        }
    } else {
        req.fluid.as_ref().map(fluid_calc)
    };
    // DEC-095: computed here, where `fluid` is settled, and carried out on the result.
    let alpha_note = fluid
        .as_ref()
        .zip(req.fluid.as_ref())
        .and_then(|(fc, p)| alpha_ceiling_note(fc, p.alpha_max));

    let zs = classify(&req.components);
    // With the dual-water or Archie equation inside the inversion there is nothing to apply
    // afterwards either, with or without a hydrocarbon: the inversion has already split the pore
    // volume against every log at once and inside every maximum. A saturation recomputed from the
    // resistivity alone would overrule both (docs/multimin_ref_spec.md section E7).
    let post_solve = post_solve && !dual_water_inside;
    if has_cond && zs.x_water.is_empty() && zs.u_water.is_empty() && zs.x_bw.is_empty() && zs.u_bw.is_empty() {
        return fail("CT/CXO selected but no water component is in the model");
    }
    // The neutron excavation effect (section F5). It acts only where the model holds a hydrocarbon
    // the neutron log reads: the reference suite's results show the term in every such model and
    // in no water-only one.
    let excavation_tool = tools.iter().position(|t| t.key.trim().eq_ignore_ascii_case("NPHI"));
    let excavation: Option<ExcavationLith> = if req.neutron_excavation && excavation_tool.is_some() && !zs.x_hc.is_empty() {
        match ExcavationLith::of(&req.components, &zs) {
            Ok(lith) => Some(lith),
            Err(message) => return fail(&message),
        }
    } else {
        None
    };
    // Computed fluid responses (docs/multimin_ref_spec.md section F3): refuse what cannot be
    // computed before any well is read, and keep the fixed-condition values for the result note.
    let seen = seen_fluids(&req.components, zs.has_split);
    let resp_calc: Option<&FluidResponseCalc> = req.fluid_responses.as_ref();
    let mut fluid_response_note: Option<String> = None;
    if let Some(rc) = resp_calc {
        if let Err(message) = check_fluid_response_request(rc, req.fluid.is_some(), &seen) {
            return fail(&message);
        }
        let props = req.fluid.as_ref().unwrap();
        match fluid_response_preview(props, rc, &req.components) {
            Ok(rows) if rows.is_empty() => {
                fluid_response_note = Some("Compute fluid responses was on, but this model has no fluid the density, neutron or U log reads, so nothing was computed.".to_string());
            }
            Ok(rows) => {
                let listed: Vec<String> = rows
                    .iter()
                    .map(|r| format!("{} density {:.3} g/cc, neutron {:.3}, U {:.3}", r.fluid, r.density, r.neutron, r.u))
                    .collect();
                fluid_response_note = Some(format!(
                    "Fluid responses were computed at each depth from temperature and pressure; the typed density, neutron and U endpoints of these fluids were not used. At {:.0} degF and {:.0} psi: {}.",
                    props.ftemp_f, rc.pressure_psi, listed.join("; ")
                ));
            }
            Err(message) => return fail(&message),
        }
    }
    // Which response each tool mixes with, by tool index.
    let resp_slot: Vec<Option<usize>> = tools.iter().map(|t| response_slot(&t.key)).collect();
    // Post-solve shaly-sand Sw (Indonesia/Simandoux): the conductivity tool STAYS in the inversion —
    // dropping it would leave the U-zone water/HC split collinear (both invisible to the nuclear
    // tools) and the solve singular. We keep the well-posed linear solve and only REPLACE the
    // reported Sw with the closed form, reading Rt/Rxo straight from the conductivity tools' columns.
    // Sw redistributes φe into (Sw·φe water, (1−Sw)·φe HC), so a U-zone HC component must be present.
    let ct_tool_idx = tools.iter().position(|t| t.key.trim().eq_ignore_ascii_case("CT"));
    let cxo_tool_idx = tools.iter().position(|t| t.key.trim().eq_ignore_ascii_case("CXO"));
    // A shared-zone (zone "") water/HC sits in BOTH the x_* and u_* sets, so the U then X overrides
    // would scale it twice and corrupt PHIE/SWE/unity. The flushed-zone override therefore runs only
    // when the X and U fluid sets are disjoint (the standard zone-exclusive Sxo/Sw model); a shared
    // fluid means no invasion (Sxo = Sw), so leaving the X split as solved is already correct.
    let post_zones_disjoint = zs.x_water.iter().all(|i| !zs.u_water.contains(i))
        && zs.x_hc.iter().all(|i| !zs.u_hc.contains(i));
    if archie_inside && cxo_tool_idx.is_some() && !zs.x_spc.is_empty() {
        return fail("the model has a special fluid and reads the flushed resistivity (CXO) with the Archie equation - this run has no rule for how a special fluid conducts there and will not make one up. Choose dual_water_nonlinear in Sw equation, where a special fluid is a water that does not conduct, or untick Special Sxo");
    }
    if post_solve {
        if ct_tool_idx.is_none() {
            return fail("the non-linear Sw models need the deep-resistivity tool (CT) — add it");
        }
        if zs.u_water.is_empty() || zs.u_hc.is_empty() {
            return fail(
                "the non-linear Sw models need both a U-zone water and a U-zone hydrocarbon component",
            );
        }
    }

    // Static per-tool data: weights, endpoint rows (conductivity rows built from fluid calc).
    let t_c = req.fluid.as_ref().map(|p| (p.ftemp_f - 32.0) * 5.0 / 9.0).unwrap_or(25.0);
    let mut weights: Vec<f64> = Vec::with_capacity(tools.len());
    let mut rows: Vec<Vec<f64>> = Vec::with_capacity(tools.len());
    let mut tkind: Vec<TKind> = Vec::with_capacity(tools.len());
    for t in &tools {
        let key = t.key.trim().to_uppercase();
        if is_cond_key(&key) && indonesia_wet.is_some() {
            let fc = fluid.as_ref().unwrap();
            let is_ct = key == "CT";
            let zone_empty = if is_ct { zs.u_fluids.is_empty() } else { zs.x_fluids.is_empty() };
            if zone_empty {
                let need = if is_ct { "unflushed-zone (U)" } else { "flushed-zone (X)" };
                return fail(&format!("{key} selected but the model has no {need} fluid for it to read"));
            }
            let c_water = if is_ct { fc.cw } else { fc.cmf };
            let sigma = if t.sigma > 0.0 { t.sigma } else { 0.03 * c_water.sqrt() };
            weights.push(1.0 / sigma.max(1e-9));
            rows.push(vec![0.0f64; n]);
            tkind.push(TKind::Indonesia(is_ct));
        } else if is_cond_key(&key) {
            let fc = fluid.as_ref().unwrap();
            let is_ct = key == "CT";
            let row = cond_tool_row(is_ct, fc, &zs, n);
            // An all-zero conductivity row is the bogus equation 0 = Ct^(1/w): it happens when
            // the model has no water/bound-water in this tool's zone (e.g. CT but only X-zone
            // water). The whole-model no-water case is caught earlier; this catches the
            // per-zone case that slips past it. The pattern is T-independent, so checking it once
            // (here) also covers every per-sample FTEMP rebuild.
            if row.iter().all(|&e| e == 0.0) {
                let need = if is_ct { "U-zone (deep) water or bound-water" } else { "X-zone (flushed) water or bound-water" };
                return fail(&format!(
                    "{key} selected but the model has no {need} component — its response row is all zero"
                ));
            }
            let auto_sigma = if is_ct { fc.u_ct } else { fc.u_cxo };
            let sigma = if t.sigma > 0.0 { t.sigma } else { auto_sigma };
            weights.push(1.0 / sigma.max(1e-9));
            // Inside the inversion the reading has no row of its own; the linear row is rebuilt
            // per depth as the place the search starts from.
            if dual_water_inside {
                rows.push(vec![0.0f64; n]);
                tkind.push(TKind::DualWater(fc.w, is_ct));
            } else {
                rows.push(row);
                tkind.push(TKind::Cond(fc.w, is_ct));
            }
        } else if is_pef_key(&key) {
            // PEF is a PER-ELECTRON index and does NOT mix by volume; only U = Pe·ρe
            // does. Build the mixing row from the U endpoints and convert the measured
            // PEF curve to U per sample (see the sample loop / rho_e).
            if t.sigma <= 0.0 {
                return fail(&format!("tool {key} needs a positive uncertainty"));
            }
            let row: Vec<f64> = req
                .components
                .iter()
                .map(|c| {
                    if c.kind.eq_ignore_ascii_case("fluid") && c.zone.eq_ignore_ascii_case("U") {
                        0.0
                    } else {
                        *c.endpoints.get("U").unwrap_or(&f64::NAN)
                    }
                })
                .collect();
            if row.iter().any(|e| !e.is_finite()) {
                return fail(
                    "PEF selected but a component is missing its U (b/cc) endpoint — PEF is converted to U before mixing",
                );
            }
            weights.push(1.0 / t.sigma); // base; the per-sample weight also divides by ρe
            rows.push(row);
            tkind.push(TKind::Pef(t.sigma));
        } else {
            if t.sigma <= 0.0 {
                return fail(&format!("tool {key} needs a positive uncertainty"));
            }
            let row: Vec<f64> = req
                .components
                .iter()
                .map(|c| {
                    // U-zone-exclusive fluids are invisible to all non-CT tools.
                    if c.kind.eq_ignore_ascii_case("fluid") && c.zone.eq_ignore_ascii_case("U") {
                        0.0
                    } else {
                        *c.endpoints.get(&key).unwrap_or(&f64::NAN)
                    }
                })
                .collect();
            if row.iter().any(|e| !e.is_finite()) {
                return fail(&format!("tool {key} has a missing endpoint — fill the endpoints table"));
            }
            weights.push(1.0 / t.sigma);
            rows.push(row);
            tkind.push(TKind::Plain);
        }
    }

    // Soft constraint rows (built once; appended after the live tool rows each sample). POROSITY is
    // temperature-independent and lives here; BNDWAT (below) depends on t_c, so it is split out so an
    // FTEMP curve can rebuild only its k values per sample without touching this row.
    let mut soft: Vec<(Vec<f64>, f64)> = Vec::new();
    if zs.has_split && req.enforce_porosity {
        let mut row = vec![0.0f64; n];
        for &i in &zs.x_fluids {
            row[i] += 1.0;
        }
        for &i in &zs.u_fluids {
            row[i] -= 1.0;
        }
        soft.push((row, 0.0)); // POROSITY: Σ X fluids − Σ U fluids = 0
    }
    // BNDWAT soft rows at the constant fluid temperature. α is salinity-driven (T-independent); only k
    // moves with t_c. Kept separate from `soft` and appended after it each sample (identical row order
    // to before), so the constant-T solve is byte-for-byte unchanged.
    let (alpha_x_s, alpha_u_s) = fluid.as_ref().map(|f| (f.alpha_x, f.alpha_u)).unwrap_or((1.0, 1.0));
    let bndwat_static: Vec<Vec<f64>> = if !zs.clays.is_empty() && req.enforce_bndwat {
        bndwat_soft_rows(&zs, &req.components, req.porosity_source, t_c, alpha_x_s, alpha_u_s, n)
    } else {
        Vec::new()
    };
    let sigma = if req.sigma_constraint > 0.0 { req.sigma_constraint } else { SIGMA_CONSTRAINT };
    let soft_weight = 1.0 / sigma;

    // The mud rule (used only on a violation re-solve): the row is Σ X waters − Σ U waters.
    //   WATER MUD: the flushed zone cannot hold LESS water than the unflushed zone (row >= 0).
    //   OIL MUD:   it cannot hold MORE (row <= 0) - the mirror, present when a free water phase is
    //              modelled in the flushed zone (docs/multimin_ref_spec.md section E and F2).
    // With no fluid properties the mud is taken as water-base, as before.
    let oil_mud_rule = req.fluid.as_ref().map(|p| p.mud_type.eq_ignore_ascii_case("OIL")).unwrap_or(false);
    let water_mud_row: Option<Vec<f64>> = if zs.has_split
        && req.enforce_water_mud
        && (!oil_mud_rule || !zs.x_water.is_empty())
    {
        let mut row = vec![0.0f64; n];
        // A special fluid is water-based for this rule (section E3).
        for &i in zs.x_water.iter().chain(&zs.x_bw).chain(&zs.x_spc) {
            row[i] += 1.0;
        }
        for &i in zs.u_water.iter().chain(&zs.u_bw) {
            row[i] -= 1.0;
        }
        Some(row)
    } else {
        None
    };

    let hi: Vec<f64> = req.components.iter().map(|c| if c.max_vol > 0.0 { c.max_vol.min(1.0) } else { 1.0 }).collect();
    let unity_c = if req.unity { Some(zs.unity.clone()) } else { None };
    // QUALITY counts equations the way the reference suite does (docs/multimin_ref_spec.md section
    // K2): every live tool, and every tie held as a tool-type constraint - unity, the pore-volume
    // tie, and one bound-water tie for each zone that has bound water. A bound-water volume shared
    // by both zones stands for the reference's two, so it counts twice.
    let quality_ties = req.unity as usize
        + soft.len()
        + if bndwat_static.is_empty() { 0 } else { !zs.x_bw.is_empty() as usize + !zs.u_bw.is_empty() as usize };
    let chi2_95: Vec<f64> = (0..=tools.len() + quality_ties).map(chi_square_95).collect();
    // Minimum volumes (docs/multimin_ref_spec.md section E4). Each refusal names the component
    // and the box to change; nothing is clipped to make a request runnable.
    let lo: Vec<f64> = req.components.iter().map(|c| c.min_vol).collect();
    for (i, c) in req.components.iter().enumerate() {
        if c.min_vol == 0.0 {
            continue;
        }
        if !(c.min_vol.is_finite() && c.min_vol > 0.0) {
            return fail(&format!("{} has a minimum volume of {} - a minimum is a fraction of the rock between 0 and 1. Correct Min for {}, or clear it", c.name, c.min_vol, c.name));
        }
        if c.kind.eq_ignore_ascii_case("fluid") {
            return fail(&format!("{} is a fluid and has a minimum volume - a minimum is held on minerals and clays only, because the saturation equations move the fluids after the solve. Clear Min for {}", c.name, c.name));
        }
        if c.min_vol > hi[i] {
            return fail(&format!("{} has a minimum volume of {} above its maximum of {} - no volume satisfies both. Lower Min or raise Max for {}", c.name, c.min_vol, hi[i], c.name));
        }
        if indonesia_wet.is_some() {
            return fail(&format!("{} has a minimum volume and the model has a wet clay/shale - the wet-shale search starts from points that do not honour a minimum, so this run would not be the answer it claims. Clear Min for {}, or untick Wet on the clay", c.name, c.name));
        }
    }
    if req.unity {
        let held: f64 = lo.iter().zip(&zs.unity).map(|(l, c)| l * c).sum();
        if held >= 1.0 {
            return fail(&format!("the minimum volumes add up to {held:.3} of the rock, which leaves no room for anything else. Lower Min on the minerals"));
        }
    }
    // A special fluid is modelled in the flushed zone only, and it has no computed response and
    // no default: a density tool cannot use one whose density was never typed.
    let density_in_model = tools.iter().any(|t| t.key.trim().eq_ignore_ascii_case("RHOB"));
    for c in req.components.iter().filter(|c| c.kind.eq_ignore_ascii_case("fluid") && c.fluid_type.trim().eq_ignore_ascii_case("special")) {
        if !c.zone.trim().eq_ignore_ascii_case("X") {
            return fail(&format!("{} is a special fluid outside the flushed zone - a special fluid is whole-mud solids that invaded the rock, which is the flushed zone, and what one would do anywhere else has not been established. Use Special Sxo, the flushed-zone special fluid, or remove {}", c.name, c.name));
        }
        let typed = c.endpoints.get("RHOB").copied().unwrap_or(0.0);
        if density_in_model && !(typed.is_finite() && typed > 0.0) {
            return fail(&format!("{} is a special fluid with no density - its responses are never computed, and the density log needs one. Type its RHOB in the endpoints table (barite is the usual special fluid)", c.name));
        }
    }

    // Minimum live tool rows per sample: volumes minus unity/soft-constraint degrees of freedom. The
    // BNDWAT row COUNT is temperature-independent, so `bndwat_static` gives the right count for every
    // sample even when an FTEMP curve later rebuilds its values.
    let n_extra = soft.len() + bndwat_static.len() + usize::from(req.unity);
    let min_tools = n.saturating_sub(n_extra).max(1);
    if tools.len() < min_tools {
        return fail(&format!(
            "need at least {min_tools} input logs to constrain {n} components (have {})",
            tools.len()
        ));
    }
    // Model degrees of freedom with every tool live: equations (tools + soft + unity) − unknowns.
    let dof = tools.len() as i64 + n_extra as i64 - n as i64;
    let dof_note = (dof == 0).then(|| {
        format!(
            "exactly determined: {} equation(s) for {n} component(s), so RECON is forced to ~0 and \
             cannot validate the model — add an input log for a real reconstruction check",
            tools.len() + n_extra
        )
    });
    let recon_qc = req.recon_qc;
    // No grain density is a fact about the MODEL, so it is said once for the run, not per well.
    let grain_density_note = solid_part(&req.components).grain.err().map(|why| {
        let shares = if req.normalized { " The normalised volumes were written." } else { "" };
        format!("Grain density was not written: {why}.{shares}")
    });

    let comp_tokens: Vec<String> = req.components.iter().map(|c| curve_token(&c.name)).collect();
    let vol_names: Vec<String> = comp_tokens.iter().map(|t| format!("VOL_{t}")).collect();
    // Uppercase the output prefix so a re-cased prefix (e.g. "mm" after "MM") can't leave a stale
    // case-shadow row: every computed-curve reader resolves case-insensitively but the delete-then-
    // append writer deletes by exact curve_name. Matches curve_token()'s uppercasing of components.
    let prefix_upper = req.output_prefix.trim().to_uppercase();
    let prefix = if prefix_upper.is_empty() { "SM" } else { prefix_upper.as_str() };
    // A share is named after its component's volume, so it must not land on a name another
    // output already has: a component called "Quartz Norm" beside Quartz, or a prefix of VOL.
    // Both curves would be stored and a reader would get whichever came last.
    {
        let part = solid_part(&req.components);
        let mut taken: Vec<String> = vol_names.clone();
        let mut wanted: Vec<String> = Vec::new();
        if req.normalized {
            wanted.extend(part.solids.iter().map(|&c| format!("{}_NORM", vol_names[c])));
            wanted.push(format!("{prefix}_VSH_NORM"));
        }
        if part.grain.is_ok() {
            wanted.push(format!("{prefix}_RHOG"));
        }
        for name in wanted {
            if taken.iter().any(|other| other.eq_ignore_ascii_case(&name)) {
                let what = if name.ends_with("_RHOG") { "the grain density" } else { "normalised volumes" };
                return fail(&format!("{what} cannot be written: two outputs would both be named {name} - a share is named after its component and the grain density after the prefix, so no component or prefix may produce that name already. Rename the component or change Prefix"));
            }
            taken.push(name);
        }
    }

    let fetch_names: Vec<String> = tools.iter().map(|t| t.curve.trim().to_uppercase()).collect();
    // PEF→U conversion needs the density curve even when RHOB is not itself a tool.
    // Resolve the density source and fetch it alongside (without disturbing tool_cols).
    let density_name: Option<String> = if tkind.iter().any(|k| matches!(k, TKind::Pef(_))) {
        Some(
            tools
                .iter()
                .find(|t| t.key.trim().eq_ignore_ascii_case("RHOB"))
                .map(|t| t.curve.trim().to_uppercase())
                .unwrap_or_else(|| "RHOB".to_string()),
        )
    } else {
        None
    };
    // Optional per-depth formation temperature (°F). When set, the T-dependent fluid calc + t_c are
    // recomputed per sample; a missing curve fetches as all-NaN and every sample falls back to the
    // fixed temperature, so selecting it is harmless if the well lacks it.
    let ftemp_name: Option<String> =
        req.ftemp_curve.as_ref().map(|c| c.trim().to_uppercase()).filter(|c| !c.is_empty());
    let mut all_fetch = fetch_names.clone();
    if let Some(d) = &density_name {
        if !all_fetch.contains(d) {
            all_fetch.push(d.clone());
        }
    }
    if let Some(f) = &ftemp_name {
        if !all_fetch.contains(f) {
            all_fetch.push(f.clone());
        }
    }
    let press_name: Option<String> = resp_calc
        .and_then(|rc| rc.pressure_curve.as_ref())
        .map(|c| c.trim().to_uppercase())
        .filter(|c| !c.is_empty());
    if let Some(f) = &press_name {
        if !all_fetch.contains(f) {
            all_fetch.push(f.clone());
        }
    }

    let mut out_names: Vec<String> = Vec::new();
    // Earlier curves a zone run cleared inside its zone, for the result note.
    let mut zone_cleared: Vec<String> = Vec::new();
    let mut wells: Vec<SandiminWellResult> = Vec::new();

    let n_wells = req.apply_well_ids.len();
    let conn = db.lock().unwrap();
    // AUDIT-2026-08-20 finding 33: the core tie tolerance is one metre of hole, restated in the
    // unit this project stores its depths in before it ever meets a depth.
    let core_tol = core_match_tol_in(
        crate::units::project_depth_unit(&conn).ok().flatten().unwrap_or_default(),
    );
    for (wi, well_id) in req.apply_well_ids.iter().enumerate() {
        // Cooperative cancel + live per-well progress into the Processing panel. The panel polls
        // the (separate) jobs registry, so these updates land even while this holds the DB lock.
        if let Some(p) = progress {
            if p.is_cancelled() {
                break;
            }
            p.set_current(Some(format!("SandiMin: well {}/{}", wi + 1, n_wells)));
            p.start_item(well_id);
        }
        let (depth, cols) = match crate::equations::fetch_curve_frame_from_set(
            &conn, well_id, &all_fetch, req.input_set.as_deref(), None,
        ) {
            Ok(v) => v,
            Err(e) => {
                if let Some(p) = progress {
                    p.finish_item(well_id, crate::jobs::ItemState::Failed, Some(e.to_string()));
                }
                wells.push(SandiminWellResult {
                    well_id: well_id.clone(),
                    rows_solved: 0,
                    unconverged: 0,
                    mean_recon: f32::NAN,
                    core_phie: None,
                    core_phit: None,
                    core_gd: None,
                    core_note: None,
                    core_gd_note: None,
                    error: Some(e.to_string()),
                });
                continue;
            }
        };
        let ns = depth.len();
        // A zone run: which samples this run owns. Everything else is carried over untouched.
        let zone_run: Option<(String, f32, f32, Vec<bool>)> = match req.zone.as_deref().map(str::trim).filter(|z| !z.is_empty()) {
            None => None,
            Some(wanted) => {
                let found = crate::db::list_zones(&conn, well_id)
                    .map_err(|e| e.to_string())
                    .and_then(|zones| {
                        zones.into_iter().find(|z| z.zone_name.trim().eq_ignore_ascii_case(wanted)).ok_or_else(|| {
                            format!(
                                "this well has no zone named '{wanted}' - SandiMin was asked to run on that zone only and will not fall back to the whole well. Choose a zone this well has in Zone, or choose Whole well there"
                            )
                        })
                    });
                match found {
                    Ok(zone) => {
                        let mask: Vec<bool> = depth.iter().map(|d| *d >= zone.top_depth && *d < zone.bottom_depth).collect();
                        Some((zone.zone_name, zone.top_depth, zone.bottom_depth, mask))
                    }
                    Err(message) => {
                        if let Some(p) = progress {
                            p.finish_item(well_id, crate::jobs::ItemState::Failed, Some(message.clone()));
                        }
                        wells.push(SandiminWellResult {
                            well_id: well_id.clone(),
                            rows_solved: 0,
                            unconverged: 0,
                            mean_recon: f32::NAN,
                            core_phie: None,
                            core_phit: None,
                            core_gd: None,
                            core_note: None,
                            core_gd_note: None,
                            error: Some(message),
                        });
                        continue;
                    }
                }
            }
        };
        let tool_cols: Vec<&Vec<f32>> = fetch_names.iter().map(|nm| cols.get(nm).unwrap()).collect();
        let rhob_col: Option<&Vec<f32>> = density_name.as_ref().and_then(|d| cols.get(d));
        let ftemp_col: Option<&Vec<f32>> = ftemp_name.as_ref().and_then(|d| cols.get(d));
        // A curve this well does not carry still falls back to the fixed temperature and needs no
        // unit; one that holds data is read in its declared unit or the well is refused.
        let ftemp_unit: Option<FtempUnit> = match (ftemp_name.as_ref(), ftemp_col) {
            (Some(name), Some(col)) if col.iter().any(|value| value.is_finite()) => {
                let declared = crate::workflow::resolved_module_input_unit(
                    &conn, well_id, name, req.input_set.as_deref(), None,
                );
                match declared.and_then(|unit| ftemp_curve_unit(name, unit.as_deref())) {
                    Ok(unit) => Some(unit),
                    Err(message) => {
                        if let Some(p) = progress {
                            p.finish_item(well_id, crate::jobs::ItemState::Failed, Some(message.clone()));
                        }
                        wells.push(SandiminWellResult {
                            well_id: well_id.clone(),
                            rows_solved: 0,
                            unconverged: 0,
                            mean_recon: f32::NAN,
                            core_phie: None,
                            core_phit: None,
                            core_gd: None,
                            core_note: None,
                            core_gd_note: None,
                            error: Some(message),
                        });
                        continue;
                    }
                }
            }
            _ => None,
        };
        // The pressure curve follows the temperature curve's rule: a well that does not carry it
        // uses the fixed pressure, one that holds data is read in its declared unit or refused.
        let press_col: Option<&Vec<f32>> = press_name.as_ref().and_then(|d| cols.get(d));
        let press_to_psi: Option<(f64, f64)> = match (press_name.as_ref(), press_col) {
            (Some(name), Some(col)) if col.iter().any(|value| value.is_finite()) => {
                let declared = crate::workflow::resolved_module_input_unit(
                    &conn, well_id, name, req.input_set.as_deref(), None,
                );
                match declared.and_then(|unit| pressure_curve_to_psi(name, unit.as_deref())) {
                    Ok(conversion) => Some(conversion),
                    Err(message) => {
                        if let Some(p) = progress {
                            p.finish_item(well_id, crate::jobs::ItemState::Failed, Some(message.clone()));
                        }
                        wells.push(SandiminWellResult {
                            well_id: well_id.clone(),
                            rows_solved: 0,
                            unconverged: 0,
                            mean_recon: f32::NAN,
                            core_phie: None,
                            core_phit: None,
                            core_gd: None,
                            core_note: None,
                            core_gd_note: None,
                            error: Some(message),
                        });
                        continue;
                    }
                }
            }
            _ => None,
        };
        // The last computed responses, reused while temperature and pressure do not move - with no
        // curves that is the whole well.
        let mut resp_cache: Option<(f64, f64, Vec<(usize, [f64; 3])>)> = None;

        let mut vol: Vec<Vec<f32>> = vec![vec![f32::NAN; ns]; n];
        let mut recon = vec![f32::NAN; ns];
        let mut quality = vec![f32::NAN; ns];
        let mut solved = 0usize;
        // PL-1: samples whose volumes came from a solve that never reached the KKT optimum. They
        // are written like any other - they are feasible - and counted so the run can say so.
        let mut unconverged = 0usize;
        let mut recon_sum = 0.0f64;
        // Per-tool reconstruction QC (recon_qc): reconstructed measurement + σ-unit residual.
        let mut tool_rec: Vec<Vec<f32>> = if recon_qc { vec![vec![f32::NAN; ns]; tools.len()] } else { Vec::new() };
        let mut tool_dif: Vec<Vec<f32>> = if recon_qc { vec![vec![f32::NAN; ns]; tools.len()] } else { Vec::new() };

        // SB-SAT-025: the unclipped twins of the saturation curves, filled at the ONE place the
        // post-solve root is clamped so they are the working curves minus exactly that clamp. They
        // stay MISSING at a depth where no closed form was evaluated — a post-solve model with no
        // deep-resistivity reading there falls back to the linear inversion's own split, and there
        // is then no discarded root to report. That absence is itself the honest answer.
        let mut swe_diag = vec![f32::NAN; ns];
        let mut swt_diag = vec![f32::NAN; ns];
        let mut sxot_diag = vec![f32::NAN; ns];
        // A diagnostic is a curve like any other, so a value f32 cannot hold is recorded as MISSING
        // rather than as +∞: an infinity screens past every `is_nan` filter and then poisons the
        // track's statistics and autoscale, which is the same call `sw_indo` makes for `SWE_INDO`.
        // The FINITE out-of-range values are the whole point and pass through untouched.
        let diag = |v: f64| -> f32 {
            let f = v as f32;
            if f.is_finite() {
                f
            } else {
                f32::NAN
            }
        };
        // Bound-water saturation from the solved volumes — v_bw/φt with φt ≡ φe + v_bw, which is
        // SandiMin's own construction, and therefore the same Swb the working `_SWT`/`_SXOT` curves
        // are rebuilt through below. Using the model's own back-out Swb here instead would make the
        // twin differ from its curve by MORE than the clip, which is the one thing it must not do.
        let swb_of = |phie: f64, v_bw: f64| -> f64 {
            let phit = phie + v_bw;
            if phit > 0.0 {
                (v_bw / phit).clamp(0.0, 1.0)
            } else {
                0.0
            }
        };

        for i in 0..ns {
            if zone_run.as_ref().is_some_and(|(_, _, _, mask)| !mask[i]) {
                continue;
            }
            let mut a: Vec<Vec<f64>> = Vec::with_capacity(tools.len() + soft.len());
            let mut b: Vec<f64> = Vec::with_capacity(tools.len() + soft.len());
            let mut live_tools = 0usize;
            // (tool index, measured value in solve domain, weight) for the reconstruction QC.
            let mut live: Vec<(usize, f64, f64)> = Vec::new();
            // Conductivity readings for an in-inversion solve (Indonesia or dual water), and for
            // dual water the linear rows of the same readings: where its search starts.
            let mut cond_readings: Vec<CondReading> = Vec::new();
            let mut linear_start: Vec<(Vec<f64>, f64)> = Vec::new();
            // The neutron log, where it is read with the excavation effect instead of as a row.
            let mut neutron: Option<NeutronReading> = None;
            // Per-sample formation temperature: a finite FTEMP curve value recomputes the T-dependent
            // fluid calc + t_c for this depth (conductivity rows, auto CT/CXO σ, BNDWAT k, Waxman-Smits
            // B). Absent/non-finite ⇒ the constant-T static values, byte-identical to before.
            let ftemp_i: Option<f64> = ftemp_col.zip(ftemp_unit).and_then(|(c, unit)| {
                let tf = unit.to_deg_f(c[i] as f64);
                (tf.is_finite() && tf > FTEMP_MIN_F && tf < FTEMP_MAX_F).then_some(tf)
            });
            let t_c_i = ftemp_i.map(|tf| (tf - 32.0) * 5.0 / 9.0).unwrap_or(t_c);
            let sample_fc: Option<FluidCalc> = match (ftemp_i, req.fluid.as_ref()) {
                (Some(tf), Some(p)) => Some(fluid_calc_at(p, tf)),
                _ => None,
            };
            // Computed fluid responses at this depth's temperature and pressure. A depth where the
            // pressure curve has no usable value takes the fixed pressure, the same fallback the
            // temperature curve has; a depth where a correlation returns no number is left
            // unsolved rather than solved on a mixture of computed and typed endpoints.
            let resp_i: Option<&[(usize, [f64; 3])]> = match (resp_calc, req.fluid.as_ref(), fluid.as_ref()) {
                (Some(rc), Some(props), Some(fixed_fc)) => {
                    let t_f = ftemp_i.unwrap_or(props.ftemp_f);
                    let p_psi = press_col
                        .zip(press_to_psi)
                        .map(|(c, (factor, offset))| c[i] as f64 * factor + offset)
                        .filter(|p| p.is_finite() && *p > 0.0)
                        .unwrap_or(rc.pressure_psi);
                    if !resp_cache.as_ref().is_some_and(|(t, p, _)| *t == t_f && *p == p_psi) {
                        let fc_i = sample_fc.as_ref().unwrap_or(fixed_fc);
                        match fluid_responses_at(rc, fc_i, &seen, t_f, p_psi) {
                            Some(values) => resp_cache = Some((t_f, p_psi, values)),
                            None => continue,
                        }
                    }
                    resp_cache.as_ref().map(|(_, _, values)| values.as_slice())
                }
                _ => None,
            };
            // A tool row with the computed fluid entries written over the typed ones.
            let with_computed = |t: usize| -> Option<Vec<f64>> {
                let slot = resp_slot[t]?;
                let values = resp_i?;
                let mut row = rows[t].clone();
                for (index, r) in values {
                    row[*index] = r[slot];
                }
                Some(row)
            };
            for (t, tcol) in tool_cols.iter().enumerate() {
                let raw = tcol[i] as f64;
                if !raw.is_finite() {
                    continue;
                }
                // Resolve this tool's (solve-domain value, weight, weighted A-row). Conductivity tools
                // rebuild their row/weight from the per-sample fluid calc when an FTEMP curve is active.
                let (v, w, arow): (f64, f64, Vec<f64>) = match tkind[t] {
                    TKind::Plain => {
                        let w = weights[t];
                        let row = with_computed(t);
                        if let (Some(lith), true) = (excavation.as_ref(), excavation_tool == Some(t)) {
                            neutron = Some(NeutronReading { tool: t, row: row.unwrap_or_else(|| rows[t].clone()), target: raw, weight: w, lith });
                            live_tools += 1;
                            continue;
                        }
                        match row {
                            Some(row) => (raw, w, scaled(&row, w)),
                            None => (raw, w, scaled(&rows[t], w)),
                        }
                    }
                    TKind::Cond(w_exp, is_ct) => {
                        // Resistivity (ohmm) → conductivity (mho/m) → ^(1/w) transform.
                        if raw <= 1e-4 {
                            continue;
                        }
                        let v = (1.0 / raw).powf(1.0 / w_exp);
                        match &sample_fc {
                            Some(fc_i) => {
                                let row = cond_tool_row(is_ct, fc_i, &zs, n);
                                let auto = if is_ct { fc_i.u_ct } else { fc_i.u_cxo };
                                let sig = if tools[t].sigma > 0.0 { tools[t].sigma } else { auto };
                                let w = 1.0 / sig.max(1e-9);
                                (v, w, scaled(&row, w))
                            }
                            None => {
                                let w = weights[t];
                                (v, w, scaled(&rows[t], w))
                            }
                        }
                    }
                    TKind::Indonesia(is_ct) => {
                        if raw <= 1e-4 {
                            continue;
                        }
                        let fc_i = sample_fc.as_ref().or(fluid.as_ref()).unwrap();
                        let c_water = if is_ct { fc_i.cw } else { fc_i.cmf };
                        let sig = if tools[t].sigma > 0.0 { tools[t].sigma } else { 0.03 * c_water.sqrt() };
                        cond_readings.push(CondReading {
                            tool: t,
                            is_ct,
                            target: (1.0 / raw).sqrt(),
                            weight: 1.0 / sig.max(1e-9),
                            c_water,
                            c_bound: 0.0,
                            w: 2.0,
                        });
                        live_tools += 1;
                        continue;
                    }
                    TKind::DualWater(w_exp, is_ct) => {
                        if raw <= 1e-4 {
                            continue;
                        }
                        let fc_i = sample_fc.as_ref().or(fluid.as_ref()).unwrap();
                        let (c_water, c_bound, auto) = if is_ct { (fc_i.cw, fc_i.cbw_u, fc_i.u_ct) } else { (fc_i.cmf, fc_i.cbw_x, fc_i.u_cxo) };
                        // Archie on total porosity: every water, bound water included, conducts
                        // as the zone's free water (section E6).
                        let c_bound = if archie_inside { c_water } else { c_bound };
                        let sig = if tools[t].sigma > 0.0 { tools[t].sigma } else { auto };
                        let weight = 1.0 / sig.max(1e-9);
                        let target = (1.0 / raw).powf(1.0 / w_exp);
                        cond_readings.push(CondReading { tool: t, is_ct, target, weight, c_water, c_bound, w: w_exp });
                        linear_start.push((scaled(&cond_tool_row(is_ct, fc_i, &zs, n), weight), target * weight));
                        live_tools += 1;
                        continue;
                    }
                    TKind::Pef(sig) => {
                        // U = Pe·ρe (volumetric); its uncertainty in U space is σ_PEF·ρe.
                        let rhob = match rhob_col.map(|c| c[i] as f64) {
                            Some(rb) if rb.is_finite() && rb > 0.0 => rb,
                            _ => continue,
                        };
                        let re = rho_e(rhob);
                        let w = 1.0 / (sig * re).max(1e-9);
                        match with_computed(t) {
                            Some(row) => (raw * re, w, scaled(&row, w)),
                            None => (raw * re, w, scaled(&rows[t], w)),
                        }
                    }
                };
                a.push(arow);
                b.push(v * w);
                if recon_qc {
                    live.push((t, v, w));
                }
                live_tools += 1;
            }
            if live_tools < min_tools {
                continue;
            }
            let n_tool_rows = a.len();
            for (row, rhs) in &soft {
                a.push(scaled(row, soft_weight));
                b.push(rhs * soft_weight);
            }
            // BNDWAT rows: rebuilt at the per-sample t_c when an FTEMP curve is active, else the static
            // rows. Row COUNT is identical either way, so A/b stay dimensionally consistent (rhs = 0).
            let bndwat_owned;
            let bndwat: &[Vec<f64>] = if ftemp_i.is_some() && !bndwat_static.is_empty() {
                bndwat_owned = bndwat_soft_rows(
                    &zs,
                    &req.components,
                    req.porosity_source,
                    t_c_i,
                    alpha_x_s,
                    alpha_u_s,
                    n,
                );
                &bndwat_owned
            } else {
                &bndwat_static
            };
            for row in bndwat {
                a.push(scaled(row, soft_weight));
                b.push(0.0);
            }

            // One solve of this sample's rows. Without Indonesia readings that is the bounded
            // linear solve; with them it is that solve as the starting point of the Gauss-Newton
            // search, or a neutral feasible point where the linear logs alone cannot be solved.
            let solve_rows = |a: &[Vec<f64>], b: &[f64]| -> Option<BoundedSolve> {
                // Every search starts from linear answers. A neutron log read with the excavation
                // effect has no row in `a`, so its plain volume-times-hydrogen row is put back for
                // the starts only (`a_s`, `b_s`); the search itself reads it through the equation.
                let (a_n, b_n);
                let (a_s, b_s): (&[Vec<f64>], &[f64]) = match &neutron {
                    Some(r) => {
                        let (mut rows_n, mut rhs_n) = (a.to_vec(), b.to_vec());
                        rows_n.push(scaled(&r.row, r.weight));
                        rhs_n.push(r.target * r.weight);
                        (a_n, b_n) = (rows_n, rhs_n);
                        (&a_n, &b_n)
                    }
                    None => (a, b),
                };
                match &cond_model {
                    Some(p @ CondModel::Indonesia(wet)) if !cond_readings.is_empty() => {
                        let starts = indonesia_starts(a_s, b_s, wet, &zs, unity_c.as_deref(), &hi, n);
                        solve_with_readings_from(a, b, &cond_readings, Some(p), neutron.as_ref(), &zs, unity_c.as_deref(), &lo, &hi, n, &starts)
                    }
                    Some(p @ CondModel::DualWater { .. }) if !cond_readings.is_empty() => {
                        // Linear first, then the equation: the search starts from the one-pass
                        // linear dual-water answer, and from what the other logs say alone. Both
                        // come out of the boxed solve, so both honour every bound and minimum.
                        let mut a_lin = a_s.to_vec();
                        let mut b_lin = b_s.to_vec();
                        for (row, rhs) in &linear_start {
                            a_lin.push(row.clone());
                            b_lin.push(*rhs);
                        }
                        let mut starts: Vec<Vec<f64>> = Vec::with_capacity(2);
                        if let Some(found) = solve_boxed_lsq(&a_lin, &b_lin, unity_c.as_deref(), &lo, &hi, n) {
                            starts.push(found.v);
                        }
                        if let Some(found) = solve_boxed_lsq(a_s, b_s, unity_c.as_deref(), &lo, &hi, n) {
                            starts.push(found.v);
                        }
                        solve_with_readings_from(a, b, &cond_readings, Some(p), neutron.as_ref(), &zs, unity_c.as_deref(), &lo, &hi, n, &starts)
                    }
                    // No equation for the conductivity logs, but the neutron log has one: the
                    // linear answer is where its search starts.
                    _ if neutron.is_some() => {
                        let start = solve_boxed_lsq(a_s, b_s, unity_c.as_deref(), &lo, &hi, n)?;
                        solve_with_readings_from(a, b, &[], None, neutron.as_ref(), &zs, unity_c.as_deref(), &lo, &hi, n, &[start.v])
                    }
                    _ => solve_boxed_lsq(a, b, unity_c.as_deref(), &lo, &hi, n),
                }
            };
            let first = match solve_rows(&a, &b) {
                Some(s) => s,
                None => continue,
            };
            let mut x = first.v;
            let mut sample_converged = first.converged;
            // The mud rule: under water-base mud the flushed zone cannot hold less water than the
            // unflushed zone, under oil-base mud it cannot hold more.
            if let Some(wm) = &water_mud_row {
                let s: f64 = wm.iter().zip(&x).map(|(c, v)| c * v).sum();
                if (oil_mud_rule && s > 1e-6) || (!oil_mud_rule && s < -1e-6) {
                    let mut a2 = a.clone();
                    let mut b2 = b.clone();
                    a2.push(wm.iter().map(|e| e * soft_weight).collect());
                    b2.push(0.0);
                    if let Some(s2) = solve_rows(&a2, &b2) {
                        x = s2.v;
                        sample_converged = s2.converged;
                    }
                }
            }
            // PL-1: the re-solve, where it happened, is the one that produced these volumes, so its
            // verdict is the one counted - the sample is tallied once, on the answer being kept.
            if !sample_converged {
                unconverged += 1;
            }

            // Post-solve shaly-sand Sw (Indonesia/Simandoux): the linear inversion above fixed φe and
            // Vsh; now REPLACE the water/HC split with the closed-form Sw. φe is preserved, so PHIE
            // and hard unity are untouched and SWE becomes the model Sw. RECON is computed AFTER this,
            // so for these models it also measures how well the chosen Sw coheres with every tool.
            if post_solve {
                // Per-sample fluid calc under an FTEMP curve, else the constant-T one; the closed-form
                // Sw (Cw/Cbw and, for Waxman-Smits, B(t_c,Rw)) then uses this depth's temperature.
                let fc = sample_fc.as_ref().unwrap_or_else(|| fluid.as_ref().unwrap());
                let fp = req.fluid.as_ref().unwrap();
                let (m_exp, n_exp, a_arch, rsh, phit_sh, ws_b) =
                    (fp.m, fp.n, fp.archie_a, fp.rsh, fp.phit_sh, fp.ws_b);
                let vsh = zs.clays.iter().chain(&zs.u_bw).map(|&c| x[c]).sum::<f64>();
                // Waxman-Smits cation term Σ v_clay·CEC·ρ_clay [meq per unit bulk volume]; divided by
                // the zone's φt inside the arm to give Qv in meq/mL of pore. Zone-independent (clay
                // volumes are shared between the flushed and virgin fluids), so it's computed once.
                let qv_num: f64 = if matches!(model, SwModel::WaxmanSmits) {
                    zs.clays
                        .iter()
                        .map(|&ci| {
                            let c = &req.components[ci];
                            x[ci] * c.cec * *c.endpoints.get("RHOB").unwrap_or(&2.65)
                        })
                        .sum()
                } else {
                    0.0
                };
                let read_res = |idx: Option<usize>| -> Option<f64> {
                    idx.map(|t| tool_cols[t][i] as f64).filter(|v| v.is_finite() && *v > 0.0)
                };
                // Returns the EFFECTIVE water fraction (free water / φe) so the φe redistribution below is
                // one code path for every model. Indonesia/Simandoux read Rw = 1/cw; the dual-water form
                // additionally uses the zone's clay-bound-water conductivity `cwb` and solved v_bw.
                //
                // SB-SAT-025: the value returned is the RAW root — every branch calls its unlimited
                // entry point and the single clamp lives at the call site, so the working curve and
                // the diagnostic twin are the same number with and without one operation applied.
                // Written the other way round (clamp here, recompute the raw value beside it) the
                // two could come to disagree, which is the one thing a diagnostic must not do.
                let sw_of = |rt: f64, phie: f64, cw: f64, cwb: f64, v_bw: f64| -> f64 {
                    match model {
                        SwModel::Indonesia => {
                            sw_indonesia_unlimited(
                                rt,
                                phie,
                                vsh,
                                1.0 / cw.max(1e-9),
                                rsh,
                                m_exp,
                                n_exp,
                                a_arch,
                                fp.indonesia_k,
                            )
                        }
                        SwModel::SimandouxBardonPied => {
                            sw_simandoux_bardon_pied_unlimited(
                                rt,
                                phie,
                                vsh,
                                1.0 / cw.max(1e-9),
                                rsh,
                                m_exp,
                                n_exp,
                                a_arch,
                            )
                        }
                        SwModel::SimandouxModifiedSlb => {
                            sw_simandoux_modified_slb_unlimited(
                                rt,
                                phie,
                                vsh,
                                1.0 / cw.max(1e-9),
                                rsh,
                                m_exp,
                                n_exp,
                                a_arch,
                                fp.simandoux_c,
                            )
                        }
                        SwModel::DualWaterNonlinear => {
                            // Total-basis dual water: bound-water saturation from the solved v_bw, then
                            // convert Swt back to a free-water/φe fraction. φe (= φt − v_bw) is preserved,
                            // so PHIT/PHIE/unity stay as solved and only the water/HC split moves.
                            let phit = phie + v_bw;
                            if !(phit > 1e-9) || !(phie > 1e-9) {
                                return f64::NAN;
                            }
                            let swb = (v_bw / phit).clamp(0.0, 1.0);
                            let swt =
                                sw_dual_nonlinear_unlimited(rt, phit, swb, cw, cwb, m_exp, n_exp, a_arch);
                            if swt.is_nan() {
                                return f64::NAN;
                            }
                            // SB-SAT-023: the shared per-model back-out (first group, where the
                            // construction collapses 1−φe/φt with v_bw/φt).
                            effective_backout_unlimited(model, swt, phie, phit, vsh, phit_sh).0
                        }
                        SwModel::ArchieTotal => {
                            // Clean-sand Archie on total porosity, then free-water/φe (same conversion as
                            // dual water; the total water Swt·φt includes the solved v_bw as bound water).
                            let phit = phie + v_bw;
                            if !(phit > 1e-9) || !(phie > 1e-9) {
                                return f64::NAN;
                            }
                            let swt =
                                sw_archie_unlimited(rt, phit, 1.0 / cw.max(1e-9), m_exp, n_exp, a_arch);
                            if swt.is_nan() {
                                return f64::NAN;
                            }
                            effective_backout_unlimited(model, swt, phie, phit, vsh, phit_sh).0
                        }
                        SwModel::ArchieEffective => {
                            // SB-SAT-002: Archie directly on phie. The result IS the free-water/phie
                            // fraction - bound water never enters the equation, so unlike every other
                            // post-solve branch there is no total->effective conversion to apply, and
                            // applying one here would be the 25-saturation-unit trap the row names.
                            if !(phie > 1e-9) {
                                return f64::NAN;
                            }
                            let swe =
                                sw_archie_unlimited(rt, phie, 1.0 / cw.max(1e-9), m_exp, n_exp, a_arch);
                            if swe.is_nan() {
                                return f64::NAN;
                            }
                            swe
                        }
                        SwModel::SwRtc | SwModel::SwImts | SwModel::SwHeight => f64::NAN,
                        SwModel::Juhasz => {
                            // Normalized Waxman-Smits on total porosity: excess conductivity from the
                            // shale point (Cwsh, QVN=Vsh·φ_sh/φt), then free-water/φe (same split as dual
                            // water — the mineral model owns φe/v_bw; this only remaps conductivity→Swt).
                            let phit = phie + v_bw;
                            if !(phit > 1e-9) || !(phie > 1e-9) {
                                return f64::NAN;
                            }
                            let swt =
                                sw_juhasz_unlimited(rt, phit, vsh, cw, rsh, phit_sh, m_exp, n_exp);
                            if swt.is_nan() {
                                return f64::NAN;
                            }
                            // SB-SAT-023: Juhász's back-out is Qvn from the shale point. The
                            // correct Qvn used to be computed and then OVERRIDDEN by the blanket
                            // porosity-volume conversion — the exact defect the row names.
                            effective_backout_unlimited(model, swt, phie, phit, vsh, phit_sh).0
                        }
                        SwModel::WaxmanSmits => {
                            // Total-porosity B·Qv form: Qv from the solved clay volumes, B from the
                            // Juhász B(T,Rw) fit (Rw = 1/cw at formation T — the filtrate for the X
                            // zone, formation water for the U zone) unless overridden. Same free-water/φe
                            // remap as dual water — this only maps conductivity → Swt.
                            let phit = phie + v_bw;
                            if !(phit > 1e-9) || !(phie > 1e-9) {
                                return f64::NAN;
                            }
                            let qv = qv_num / phit;
                            let b = if ws_b > 0.0 { ws_b } else { waxman_b(t_c_i, 1.0 / cw.max(1e-9)) };
                            let swt = sw_waxman_smits_unlimited(rt, phit, qv, cw, b, m_exp, n_exp);
                            if swt.is_nan() {
                                return f64::NAN;
                            }
                            effective_backout_unlimited(model, swt, phie, phit, vsh, phit_sh).0
                        }
                        SwModel::LinearDw => f64::NAN,
                    }
                };
                // U zone (deep): Rt against Rw.
                let phie_u = zs.u_water.iter().chain(&zs.u_hc).map(|&c| x[c]).sum::<f64>();
                if phie_u > 1e-6 {
                    if let Some(rt) = read_res(ct_tool_idx) {
                        let v_bw_u = zs.u_bw.iter().map(|&c| x[c]).sum::<f64>();
                        let raw = sw_of(rt, phie_u, fc.cw, fc.cbw_u, v_bw_u);
                        if !raw.is_nan() {
                            // THE clip. SB-SAT-025's twin is `raw` — recorded before this line, so
                            // the diagnostic and the working split are one evaluation apart.
                            let sw = raw.clamp(0.0, 1.0);
                            swe_diag[i] = diag(raw);
                            swt_diag[i] = diag(swt_from_swe(raw, swb_of(phie_u, v_bw_u)));
                            set_group(&mut x, &zs.u_water, sw * phie_u);
                            set_group(&mut x, &zs.u_hc, (1.0 - sw) * phie_u);
                        }
                    }
                }
                // X zone (flushed): Rxo against Rmf — only with a real, zone-disjoint X/U split and an
                // X-zone HC (post_zones_disjoint keeps a shared-zone fluid from being scaled twice).
                if zs.has_split && post_zones_disjoint && !zs.x_hc.is_empty() {
                    let phie_x = zs.x_water.iter().chain(&zs.x_hc).map(|&c| x[c]).sum::<f64>();
                    if phie_x > 1e-6 {
                        if let Some(rxo) = read_res(cxo_tool_idx) {
                            let v_bw_x = zs.x_bw.iter().map(|&c| x[c]).sum::<f64>();
                            let raw = sw_of(rxo, phie_x, fc.cmf, fc.cbw_x, v_bw_x);
                            if !raw.is_nan() {
                                let sxo = raw.clamp(0.0, 1.0);
                                // The flushed zone publishes only the TOTAL saturation, so its twin
                                // is the lift of the raw root — the same lift the working `_SXOT`
                                // curve is rebuilt through from the volumes below.
                                sxot_diag[i] = diag(swt_from_swe(raw, swb_of(phie_x, v_bw_x)));
                                set_group(&mut x, &zs.x_water, sxo * phie_x);
                                set_group(&mut x, &zs.x_hc, (1.0 - sxo) * phie_x);
                            }
                        }
                    }
                }
            }

            // Weighted RMS residual over the live tool rows only (σ units).
            let mut sse = 0.0;
            for (row, &bi) in a.iter().zip(&b).take(n_tool_rows) {
                let pred: f64 = row.iter().zip(&x).map(|(ai, xi)| ai * xi).sum();
                let d = pred - bi;
                sse += d * d;
            }
            if let Some(p) = &cond_model {
                for r in &cond_readings {
                    let d = (r.predict(p, &zs, &x) - r.target) * r.weight;
                    sse += d * d;
                }
            }
            if let Some(r) = &neutron {
                let d = (r.predict(&x) - r.target) * r.weight;
                sse += d * d;
            }
            // Tools read through an equation instead of a row.
            let n_read = cond_readings.len() + neutron.is_some() as usize;
            let rerr = (sse / (n_tool_rows + n_read).max(1) as f64).sqrt();
            // The same squared misfit on the reference suite's scale: divided by the value a
            // chi-square variable with (tools + ties - 3) degrees of freedom stays under 95 % of
            // the time. With three equations or fewer there is no such value and no quality.
            let freedom = (n_tool_rows + n_read + quality_ties).saturating_sub(3);
            if freedom >= 1 {
                let limit = chi2_95.get(freedom).copied().unwrap_or_else(|| chi_square_95(freedom));
                quality[i] = (sse / limit).sqrt() as f32;
            }

            for c in 0..n {
                vol[c][i] = x[c] as f32;
            }
            recon[i] = rerr as f32;
            recon_sum += rerr;
            solved += 1;

            // Per-tool reconstruction: rebuild each live tool's reading from the solved volumes. Read
            // from the SAME per-sample A-row the solver fitted (`a[k]` = row·w, `live[k]` in step with
            // it) — not the constant-T static `rows[t]` — so a conductivity row rebuilt at this depth's
            // FTEMP temperature is honoured. `rec_native = (a[k]·x)/w` is the tool's SOLVE-domain value;
            // the σ-unit residual (rec_native − v)·w is exactly that tool's term of RECON. In the
            // constant-T path `a[k] = rows[t]·w`, so this is byte-identical to reconstructing from rows[t].
            if recon_qc {
                let rhob_i = rhob_col.map(|c| c[i] as f64);
                for (k, &(t, v, w)) in live.iter().enumerate() {
                    let pred_scaled: f64 = a[k].iter().zip(&x).map(|(ai, xi)| ai * xi).sum();
                    let rec_native = pred_scaled / w;
                    tool_dif[t][i] = ((rec_native - v) * w) as f32;
                    tool_rec[t][i] = recon_display(&tkind[t], rec_native, rhob_i) as f32;
                }
                if let Some(p) = &cond_model {
                    for r in &cond_readings {
                        let predicted = r.predict(p, &zs, &x);
                        tool_dif[r.tool][i] = ((predicted - r.target) * r.weight) as f32;
                        tool_rec[r.tool][i] = recon_display(&tkind[r.tool], predicted, rhob_i) as f32;
                    }
                }
                if let Some(r) = &neutron {
                    let predicted = r.predict(&x);
                    tool_dif[r.tool][i] = ((predicted - r.target) * r.weight) as f32;
                    tool_rec[r.tool][i] = predicted as f32;
                }
            }
        }

        // Derived output curves from the solved volumes.
        let sum_over = |idx: &[usize], i: usize| -> f32 { idx.iter().map(|&c| vol[c][i]).sum() };
        let make = |f: &dyn Fn(usize) -> f32| -> Vec<f32> {
            (0..ns).map(|i| if vol[0][i].is_finite() { f(i) } else { f32::NAN }).collect()
        };

        // --- Core calibration -------------------------------------------------
        // RECON only says the model reproduces the logs it was fitted to; core plugs are an
        // INDEPENDENT measurement. Plugs sit on their own sparse depths, so each ties to the
        // nearest solved sample within `core_tol`, one metre of hole in the project's own unit.
        // A well with no core (or an all-NULL
        // column) simply leaves these None — nothing is reported as a zero.
        // A refusal is CARRIED, not swallowed into an empty plug list — `unwrap_or_default` made a
        // cross-datum core indistinguishable from a well that was never cored, and the dialog hides
        // the whole core section when every fit is blank, so the reason would have vanished.
        let mut core_note: Option<String> = None;
        let core_plugs = match crate::db::get_core_por_gd(&conn, well_id) {
            Ok(p) => p,
            Err(e) => {
                core_note = Some(e.to_string());
                Vec::new()
            }
        };
        // Validity gates, not just non-null: core φ must be a v/v FRACTION and ρg a rock density.
        // A φ column imported in percent (15.0, not 0.15) or a 999.25-style sentinel would otherwise
        // produce a confidently wrong RMS; dropping it reports "no fit" instead, which is honest.
        let por_plugs: Vec<(f32, f32)> = core_plugs
            .iter()
            .filter(|p| p.depth.is_finite() && p.cpor > 0.0 && p.cpor <= 1.0)
            .map(|p| (p.depth, p.cpor))
            .collect();
        let gd_plugs: Vec<(f32, f32)> = core_plugs
            .iter()
            .filter(|p| p.depth.is_finite() && p.cgd > 1.0 && p.cgd < 6.0)
            .map(|p| (p.depth, p.cgd))
            .collect();
        let mut core_phie = None;
        let mut core_phit = None;
        let mut core_gd = None;

        // Grain density of the solved DRY solids (section K3): routine core analysis measures it
        // on a cleaned, dried plug, so clay-bound water - a fluid component here - is outside the
        // sum and a dry clay enters by the dry density SandiMin carries for it. A model that
        // cannot state a grain density (a wet clay/shale, a solid with no density) is not
        // compared with core at all: a mixture weighted with a wet density is not one.
        let solid = solid_part(&req.components);
        let mut core_gd_note = None;
        if !gd_plugs.is_empty() && solid.grain.is_ok() {
            let gd = make(&|i| normalise_solids(&solid, &|c| vol[c][i] as f64).and_then(|(_, _, grain)| grain).map_or(f32::NAN, |g| g as f32));
            core_gd = core_fit(&depth, &gd, &gd_plugs, core_tol);
        } else if let (false, Err(why)) = (gd_plugs.is_empty(), &solid.grain) {
            core_gd_note = Some(format!("Core grain density was not compared: {why}."));
        }

        let mut curves: Vec<(String, Vec<f32>)> = Vec::with_capacity(n + 10);
        for (name, values) in vol_names.iter().zip(&vol) {
            curves.push((name.clone(), values.clone()));
        }
        let has_u_fluids = !zs.u_fluids.is_empty();
        // A wet clay/shale holds water of its own: volume x its porosity. The fraction counted as
        // bound water joins the bound water, the rest joins the free water and so the effective
        // porosity (docs/multimin_ref_spec.md section E2). Both are zero in a model with no wet
        // clay/shale, which leaves every curve below exactly as it was.
        let shale_bound = |i: usize| -> f32 {
            wet_shales
                .iter()
                .map(|&c| {
                    let comp = &req.components[c];
                    vol[c][i] * (comp.wet_clay_porosity * comp.bound_fraction.clamp(0.0, 1.0)) as f32
                })
                .sum()
        };
        let shale_free = |i: usize| -> f32 {
            wet_shales
                .iter()
                .map(|&c| {
                    let comp = &req.components[c];
                    vol[c][i] * (comp.wet_clay_porosity * (1.0 - comp.bound_fraction.clamp(0.0, 1.0))) as f32
                })
                .sum()
        };
        if has_u_fluids {
            let phie = make(&|i| sum_over(&zs.u_water, i) + sum_over(&zs.u_hc, i) + shale_free(i));
            let phit = make(&|i| {
                sum_over(&zs.u_water, i) + sum_over(&zs.u_hc, i) + sum_over(&zs.u_bw, i) + shale_free(i) + shale_bound(i)
            });
            let swe = make(&|i| {
                let p = sum_over(&zs.u_water, i) + sum_over(&zs.u_hc, i) + shale_free(i);
                if p > 1e-6 { (sum_over(&zs.u_water, i) + shale_free(i)) / p } else { f32::NAN }
            });
            let swt = make(&|i| {
                let p = sum_over(&zs.u_water, i) + sum_over(&zs.u_hc, i) + sum_over(&zs.u_bw, i) + shale_free(i) + shale_bound(i);
                if p > 1e-6 {
                    (sum_over(&zs.u_water, i) + sum_over(&zs.u_bw, i) + shale_free(i) + shale_bound(i)) / p
                } else {
                    f32::NAN
                }
            });
            // Core φ against BOTH porosities — the drying protocol decides which one a plug should
            // match, so report the bracket instead of picking one for the analyst.
            if !por_plugs.is_empty() {
                core_phie = core_fit(&depth, &phie, &por_plugs, core_tol);
                core_phit = core_fit(&depth, &phit, &por_plugs, core_tol);
            }
            let produced: Vec<bool> = swe.iter().map(|value| value.is_finite()).collect();
            let method_flag = saturation_method_flag_curve(&prefix, model, &produced);
            curves.push((format!("{prefix}_PHIE"), phie));
            curves.push((format!("{prefix}_PHIT"), phit));
            curves.push((format!("{prefix}_SWE"), swe));
            curves.push((format!("{prefix}_SWT"), swt));
            // SB-SAT-025: each working curve's unclipped twin, named `SWE_<METHOD>` after the
            // family's shipped convention (`SWT_ARCH`, `SWE_INDO`, `SWE_SIM`). A clipped-only
            // curve cannot tell "the rock is wet" from "the model went out of range", and the
            // reading that separates them is the one the clamp erases.
            if let Some(token) = model.diagnostic_token().filter(|_| post_solve) {
                curves.push((format!("{prefix}_SWE_{token}"), std::mem::take(&mut swe_diag)));
                curves.push((format!("{prefix}_SWT_{token}"), std::mem::take(&mut swt_diag)));
            }
            curves.push(method_flag);
        }
        if zs.has_split {
            let sxot = make(&|i| {
                let shale_water = shale_free(i) + shale_bound(i);
                // A special fluid is flushed pore volume and counts as water here (section E3).
                let p = sum_over(&zs.x_water, i) + sum_over(&zs.x_spc, i) + sum_over(&zs.x_hc, i) + sum_over(&zs.x_bw, i) + shale_water;
                if p > 1e-6 { (sum_over(&zs.x_water, i) + sum_over(&zs.x_spc, i) + sum_over(&zs.x_bw, i) + shale_water) / p } else { f32::NAN }
            });
            curves.push((format!("{prefix}_SXOT"), sxot));
            if let Some(token) = model.diagnostic_token().filter(|_| post_solve) {
                curves.push((format!("{prefix}_SXOT_{token}"), std::mem::take(&mut sxot_diag)));
            }
            if !zs.u_hc.is_empty() || !zs.x_hc.is_empty() {
                let moved = make(&|i| sum_over(&zs.u_hc, i) - sum_over(&zs.x_hc, i));
                curves.push((format!("{prefix}_MOVEDHC"), moved));
            }
        }
        if !zs.clays.is_empty() {
            let vsh = make(&|i| sum_over(&zs.clays, i) + sum_over(&zs.u_bw, i));
            curves.push((format!("{prefix}_VSH"), vsh));
        }
        // The grain density (section K3) in every run whose model can state one; the normalised
        // volumes and the normalised clay when asked for.
        if req.normalized || solid.grain.is_ok() {
            let shares: Vec<Option<(Vec<f64>, f64, Option<f64>)>> =
                (0..ns).map(|i| if vol[0][i].is_finite() { normalise_solids(&solid, &|c| vol[c][i] as f64) } else { None }).collect();
            if req.normalized {
                for (k, &c) in solid.solids.iter().enumerate() {
                    curves.push((format!("{}_NORM", vol_names[c]), shares.iter().map(|s| s.as_ref().map_or(f32::NAN, |s| s.0[k] as f32)).collect()));
                }
                if !solid.clays.is_empty() {
                    curves.push((format!("{prefix}_VSH_NORM"), shares.iter().map(|s| s.as_ref().map_or(f32::NAN, |s| s.1 as f32)).collect()));
                }
            }
            if solid.grain.is_ok() {
                curves.push((format!("{prefix}_RHOG"), shares.iter().map(|s| s.as_ref().and_then(|s| s.2).map_or(f32::NAN, |g| g as f32)).collect()));
            }
        }
        // RECON = the incoherence (σ-weighted RMS residual over live tool rows; Quanti.Elan Eq 79).
        curves.push((format!("{prefix}_RECON"), recon));
        // QUALITY = the same misfit on the chi-square scale (section K2): below 1 the logs are
        // rebuilt within their uncertainties at the 95 % level.
        curves.push((format!("{prefix}_QUALITY"), quality));
        // Per-tool reconstruction QC decomposition (opt-in): rebuilt reading + σ-unit residual.
        if recon_qc {
            for (t, tool) in tools.iter().enumerate() {
                let tag = curve_token(&tool.key);
                curves.push((format!("{prefix}_{tag}_REC"), std::mem::take(&mut tool_rec[t])));
                curves.push((format!("{prefix}_{tag}_DIF"), std::mem::take(&mut tool_dif[t])));
            }
        }

        if out_names.is_empty() {
            out_names = curves.iter().map(|(n, _)| n.clone()).collect();
        }
        // The run's own outputs, before any curve of an earlier run is added below to be cleared.
        // A unit is stated for these only: a curve this run merely cleared keeps the unit the
        // run that produced it stated.
        let produced: Vec<String> = curves.iter().map(|(n, _)| n.to_uppercase()).collect();
        // A zone run rewrites whole curves like any other run - the write discipline is unchanged -
        // but outside the zone each curve carries the value it already had, read back from the
        // current computed store (never from an import that happens to share the mnemonic).
        let mut zone_error: Option<String> = None;
        if let Some((_, _, _, mask)) = &zone_run {
            for (name, values) in curves.iter_mut() {
                match crate::equations::fetch_computed_curve_aligned(&conn, well_id, &name.to_uppercase(), &depth) {
                    Ok(existing) => {
                        for i in 0..ns {
                            if !mask[i] {
                                values[i] = existing[i];
                            }
                        }
                    }
                    Err(e) => zone_error = Some(e.to_string()),
                }
            }
            // A volume or result an EARLIER SandiMin run wrote, and this model does not produce,
            // would otherwise keep its old values inside the zone and sit beside the new answer -
            // a calcite column left over from the previous model under a model with no calcite.
            // Such a curve is cleared INSIDE the zone only and listed in the result.
            match sandimin_curves_of_earlier_runs(&conn, well_id, &prefix) {
                Ok(earlier) => {
                    for name in earlier {
                        if curves.iter().any(|(n, _)| n.eq_ignore_ascii_case(&name)) {
                            continue;
                        }
                        match crate::equations::fetch_computed_curve_aligned(&conn, well_id, &name.to_uppercase(), &depth) {
                            Ok(mut existing) => {
                                let mut touched = false;
                                for i in 0..ns {
                                    if mask[i] && existing[i].is_finite() {
                                        existing[i] = f32::NAN;
                                        touched = true;
                                    }
                                }
                                if touched {
                                    if !zone_cleared.contains(&name) {
                                        zone_cleared.push(name.clone());
                                    }
                                    curves.push((name, existing));
                                }
                            }
                            Err(e) => zone_error = Some(e.to_string()),
                        }
                    }
                }
                Err(e) => zone_error = Some(e),
            }
        }
        // A whole-well run that does not produce a normalised volume, the normalised clay or the
        // grain density an EARLIER run wrote - the box unticked, a component dropped, a clay made
        // wet - must not leave that curve beside its new volumes: shares that no longer match
        // them, a grain density of another model under a note that none was written. Such a
        // curve is cleared over the well. (Plain volumes of a dropped component stay as they
        // always did on a whole-well run; that is a wider question than this output.)
        if zone_run.is_none() {
            match sandimin_curves_of_earlier_runs(&conn, well_id, &prefix) {
                Ok(earlier) => {
                    let rhog = format!("{prefix}_RHOG");
                    for name in earlier {
                        let derived = name.ends_with("_NORM") || name.eq_ignore_ascii_case(&rhog);
                        if derived && !curves.iter().any(|(n, _)| n.eq_ignore_ascii_case(&name)) {
                            curves.push((name, vec![f32::NAN; ns]));
                        }
                    }
                }
                Err(e) => zone_error = Some(e),
            }
        }
        // The names this well's write carries: the run's own outputs plus any earlier curve it
        // cleared - inside the zone on a zone run, over the well for the shares above.
        let well_out_names: Vec<String> = curves.iter().map(|(n, _)| n.clone()).collect();
        let refs: Vec<(&str, &[f32])> = curves.iter().map(|(n, v)| (n.as_str(), v.as_slice())).collect();
        let set_name= req
                .output_set
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(DEFAULT_SANDIMIN_SET);
        let mut inputs = req
            .tools
            .iter()
            .filter(|tool| !tool.curve.trim().is_empty())
            .map(|tool| (well_id.clone(),
            tool.key.clone(), tool.curve.clone()))
            .collect::<Vec<_>>();
        if let Some(curve) = req
            .ftemp_curve
            .as_deref()
            .map(str::trim)
            .filter(|curve| !curve.is_empty())
        {
            inputs.push((well_id.clone(), "FTEMP".into(),
            curve.to_string()));
        }
        let parameters = serde_json::json!({
                "components": req.components,
            "tools": req.tools,
                "output_prefix": prefix,
            "unity": req.unity,
            "fluid": req.fluid.as_ref().map(serde_json::to_value).transpose().ok().flatten().unwrap_or_else(|| serde_json::json!("ABSENT")),
            "ftemp_curve": req.ftemp_curve.clone().unwrap_or_else(|| "ABSENT".into()),
            "recon_qc": req.recon_qc,
            "normalized": req.normalized,
            "grain_density": solid.grain.is_ok(),
                "sw_model": req.sw_model,
            "porosity_source": req.porosity_source,
            "enforce_porosity": req.enforce_porosity,
            "enforce_bndwat": req.enforce_bndwat,
            "enforce_water_mud": req.enforce_water_mud,
            "sigma_constraint": req.sigma_constraint,
            "neutron_excavation": req.neutron_excavation,
            "zone": zone_run.as_ref().map(|(name, _, _, _)| name.clone()).unwrap_or_else(|| "WHOLE_WELL".into()),
        });
        let spec = crate::ancestry::complete_curve_run_spec(
            &conn,
            well_id,
            set_name,
            "sandimin",
            &req.custody,
            &inputs,
            req.input_set.as_deref(),
            parameters,
            match &zone_run {
                Some((name, top, base, _)) => crate::ancestry::AncestryZoneScope::Defined(vec![crate::ancestry::AncestryZone {
                    name: name.clone(),
                    top: *top,
                    base: *base,
                    source: req.custody.source_note.clone(),
                }]),
                None => crate::ancestry::AncestryZoneScope::WholeWell,
            },
            &well_out_names,
        );
        let spec = zone_error.map_or(spec, Err);
        // What each curve of this run is measured in, from the record about to be stored.
        let mut units = spec.as_ref().map(|spec| output_units(&spec.ancestry, &mut |input| recorded_input_unit(&conn, input))).unwrap_or_default();
        units.retain(|(name, _)| produced.contains(name));
        let write_err = spec
            .and_then(|spec| {
                crate::ancestry::create_complete_log_set(&conn, well_id, &spec)
            .map(|(id, _)| id)
            })
            .and_then(|set_id| {
                crate::ancestry::write_computed_curves_with_ancestry(&conn, well_id, &depth, &refs, &set_id)})
            .err();
        // After the write and never in place of it, as for a module run: a unit is a statement
        // about a curve, so failing to record it costs the statement and not the run.
        if write_err.is_none() {
            let _ = crate::db::declare_curve_units(&conn, well_id, &units);
        }
        if write_err.is_none() && has_u_fluids {
            let method_flag_name = format!("{prefix}_SW_METHOD");
            let _ = crate::db::declare_class_curves(
                &conn,
                well_id,
                &[method_flag_name],
                &format!("sandimin:{}", model.id()),
            );
        }
        if let Some(p) = progress {
            // A write failure is Failed; a solve that produced nothing is a Warned caveat; else Ok.
            let (state, msg) = if let Some(e) = &write_err {
                (crate::jobs::ItemState::Failed, Some(e.clone()))
            } else if solved == 0 {
                (crate::jobs::ItemState::Warned, Some("no solvable samples (too few live input logs)".to_string()))
            } else {
                (crate::jobs::ItemState::Ok, None)
            };
            p.finish_item(well_id, state, msg);
        }
        wells.push(SandiminWellResult {
            well_id: well_id.clone(),
            rows_solved: solved,
            unconverged,
            mean_recon: if solved > 0 { (recon_sum / solved as f64) as f32 } else { f32::NAN },
            core_phie,
            core_phit,
            core_gd,
            core_gd_note,
            core_note,
            error: write_err.or_else(|| (solved == 0).then(|| "no solvable samples (too few live input logs)".to_string())),
        });
    }

    let convergence_note = convergence_note(&wells);

    SandiminResult {
        // SB-SAT-023: the applied Swb rule travels with the result, never implicit.
        swb_rule: post_solve.then(|| effective_backout_rule(model).to_string()),
        outputs: out_names,
        wells,
        dof,
        dof_note,
        alpha_note,
        convergence_note,
        fluid_response_note,
        grain_density_note,
        zone_note: req.zone.as_deref().map(str::trim).filter(|z| !z.is_empty()).map(|zone| {
            let mut note = format!(
                "Zone run on '{zone}': only samples inside the zone were solved, and every other sample of each output curve kept the value it already had."
            );
            if !zone_cleared.is_empty() {
                zone_cleared.sort();
                note.push_str(&format!(
                    " Cleared inside the zone, because this model does not produce them: {}.",
                    zone_cleared.join(", ")
                ));
            }
            note
        }),
        error: None,
    }
}

/// The unit of the stored values one recorded input was read from, where that curve states one.
/// A computed input is looked up by its name; an imported one by the curve the record names.
fn recorded_input_unit(conn: &Connection, input: &crate::ancestry::AncestryInput) -> Option<String> {
    let id = input.chosen_curve_id.as_deref()?;
    if id.starts_with("computed:") {
        return crate::db::curve_unit_for(conn, &input.well_id, &input.curve);
    }
    conn.query_row("SELECT unit FROM curve_meta WHERE CAST(curve_id AS VARCHAR) = ?1", duckdb::params![id], |row| row.get::<_, Option<String>>(0))
        .ok()
        .flatten()
        .map(|unit| unit.trim().to_string())
        .filter(|unit| !unit.is_empty())
}

/// The unit of each curve one SandiMin run PRODUCES, read from that run's own record. It is the
/// one statement of these units: the run declares them as it writes, and a project whose curves
/// were written before units were recorded gets them from the same rule when it is opened
/// ([`backfill_output_units`]). Without a unit a plot refuses a curve as a quantity it cannot
/// name, which is what every SandiMin result used to be. `unit_read` says what unit the log
/// behind one recorded input is in ([`recorded_input_unit`]).
///
/// * A volume, a share of the solids, a porosity, a saturation, the clay volume and the moved
///   hydrocarbon are fractions of rock or of pore space: `v/v`.
/// * The misfit, the quality, a tool's residual (it is in that tool's uncertainties) and the
///   saturation-method code have no dimension: `-`.
/// * A rebuilt log is in the unit of the log the run READ for that tool, because the run's own
///   premise is that the endpoints are in that unit; a rebuilt resistivity is a resistivity and a
///   rebuilt PEF is a PEF (`recon_display`). The grain density is the solids' density endpoints
///   weighted by volume, so it is in the density log's unit. Where that log states no unit, or
///   the model reads no density log, the unit is given as empty: not known is not guessed.
///
/// A record also lists curves of EARLIER runs that this run only cleared, and this rule says
/// nothing about most of them: a rebuilt log or a residual of a tool this run does not read, a
/// grain density where the run writes none. A name is read as the run's own output family
/// before it is read as a volume, so a run whose prefix is `VOL` is not all fractions; and an
/// unclipped saturation twin is matched by its whole name, never by how it starts.
pub(crate) fn output_units(run: &crate::ancestry::CurveAncestry, unit_read: &mut dyn FnMut(&crate::ancestry::AncestryInput) -> Option<String>) -> Vec<(String, String)> {
    const FRACTIONS: [&str; 8] = ["PHIE", "PHIT", "SWE", "SWT", "SXOT", "MOVEDHC", "VSH", "VSH_NORM"];
    const TWINS: [&str; 3] = ["SWE_", "SWT_", "SXOT_"];
    let parameter = |name: &str| run.parameters.iter().find(|parameter| parameter.name == name).map(|parameter| &parameter.value);
    let prefix = parameter("output_prefix").and_then(|value| value.as_str()).map(|text| text.trim().to_uppercase()).unwrap_or_default();
    // A run says whether it wrote a grain density. A record from before every run wrote one
    // does not, and there the tick that then governed it is the answer.
    let writes_grain_density = parameter("grain_density").or_else(|| parameter("normalized")).and_then(|value| value.as_bool()).unwrap_or(false);
    let tools: Vec<(String, Option<String>)> =
        run.inputs.iter().map(|input| (curve_token(&input.argument), unit_read(input))).collect();
    let read_in = |tag: &str| tools.iter().find(|(tool, _)| tool == tag).map(|(_, unit)| unit.clone().unwrap_or_default());
    // `<SWE|SWT|SXOT>_<TOKEN>`: the token is one word, as every method's is.
    let is_twin = |rest: &str| TWINS.iter().any(|twin| rest.strip_prefix(twin).is_some_and(|token| !token.is_empty() && token.chars().all(|c| c.is_ascii_alphabetic())));
    let fraction = || Some("v/v".to_string());
    let none = || Some("-".to_string());
    let mut units = Vec::new();
    for output in &run.outputs {
        let name = output.curve.trim().to_uppercase();
        let own = if prefix.is_empty() { None } else { name.strip_prefix(&format!("{prefix}_")) };
        let by_family = own.and_then(|rest| {
            if matches!(rest, "RECON" | "QUALITY" | "SW_METHOD") {
                none()
            } else if rest == "RHOG" {
                writes_grain_density.then(|| read_in("RHOB").unwrap_or_default())
            } else if FRACTIONS.contains(&rest) || is_twin(rest) {
                fraction()
            } else if let Some(read) = rest.strip_suffix("_REC").and_then(|tag| read_in(tag)) {
                Some(read)
            } else if rest.strip_suffix("_DIF").is_some_and(|tag| read_in(tag).is_some()) {
                none()
            } else {
                None
            }
        });
        let unit = by_family.or_else(|| name.starts_with("VOL_").then(|| "v/v".to_string()));
        if let Some(unit) = unit {
            units.push((name, unit));
        }
    }
    units
}

const OUTPUT_UNITS_KEY: &str = "sandimin_output_units";
const OUTPUT_UNITS_DONE: &str = "V1";

/// Gives the SandiMin curves of an existing project their units, once, when it is opened. A
/// project written before a run recorded them holds results no plot can read, and running every
/// zone of every well again to get a label is not a fix.
///
/// Only a curve whose rows the project holds NOW under a SandiMin run is looked at - a restored
/// SandiMin version counts, its record being the restored run's own - and a curve that already
/// has a unit row is left alone. A curve takes the unit [`output_units`] reads from the record
/// of the run that holds its rows. Where that run only cleared the curve (a zone run whose
/// model does not read that tool rewrites the curve under its own name), the unit is taken
/// from the newest earlier SandiMin run of the well that did produce it. A unit no record gives
/// is left out, never recorded as none. Runs are read oldest first, so a run that read another
/// run's output finds that output's unit already stated.
///
/// One transaction: every unit and the mark, or nothing. (A commit for each row took half a
/// minute on a field study.) Returns how many curves were given a unit.
pub(crate) fn backfill_output_units(conn: &Connection) -> Result<usize, String> {
    let text = |error: duckdb::Error| error.to_string();
    conn.execute_batch("CREATE TABLE IF NOT EXISTS project_meta (key VARCHAR PRIMARY KEY, value VARCHAR);").map_err(text)?;
    let done: i64 = conn
        .query_row("SELECT count(*) FROM project_meta WHERE key = ?1", duckdb::params![OUTPUT_UNITS_KEY], |row| row.get(0))
        .map_err(text)?;
    if done > 0 {
        return Ok(0);
    }
    const RUNS: &str = "module IN ('sandimin', 'restore')";
    // One pass over the current store, grouped on the stored columns so that no sample is cast
    // or upper-cased; the run records are read once, afterwards.
    let held: Vec<(String, String, String)> = {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT CAST(well_id AS VARCHAR), CAST(set_id AS VARCHAR), upper(curve_name) FROM (SELECT well_id, set_id, curve_name FROM computed_curves WHERE set_id IN (SELECT set_id FROM log_sets WHERE {RUNS}) GROUP BY 1, 2, 3)"
            ))
            .map_err(text)?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).map_err(text)?;
        rows.collect::<duckdb::Result<Vec<_>>>().map_err(text)?
    };
    let mut names_of: HashMap<(String, String), Vec<String>> = HashMap::new();
    for (well, set, name) in held {
        names_of.entry((well, set)).or_default().push(name);
    }
    // Every SandiMin run of the project, oldest first. A restore carries the record of the run
    // it restored, so it is told from a restore of anything else by the module its record names.
    let records: Vec<(String, String, String)> = {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT CAST(well_id AS VARCHAR), CAST(set_id AS VARCHAR), params_json FROM log_sets WHERE {RUNS} AND params_json IS NOT NULL ORDER BY created_at, version"
            ))
            .map_err(text)?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).map_err(text)?;
        rows.collect::<duckdb::Result<Vec<_>>>().map_err(text)?
    };
    let sandimin_run = |json: &str| crate::ancestry::parse_curve_ancestry(json).ok().filter(|run| run.module == "sandimin");

    crate::db::with_txn(conn, |conn| -> Result<usize, duckdb::Error> {
        let state = |well: &str, name: &str, unit: &str| {
            conn.execute(
                "INSERT INTO curve_unit (well_id, curve_name, unit) VALUES (?1, ?2, ?3) ON CONFLICT (well_id, curve_name) DO NOTHING",
                duckdb::params![well, name, unit.trim()],
            )
        };
        let mut given = 0usize;
        // The runs of a well read the same few logs over and over, so an imported log's unit is
        // looked up once. A computed input is always asked again: its unit may have been stated
        // a moment ago, in this same pass.
        let mut seen: HashMap<String, Option<String>> = HashMap::new();
        let mut unit_read = |input: &crate::ancestry::AncestryInput| -> Option<String> {
            match input.chosen_curve_id.as_deref() {
                Some(id) if !id.starts_with("computed:") => seen.entry(id.to_string()).or_insert_with(|| recorded_input_unit(conn, input)).clone(),
                _ => recorded_input_unit(conn, input),
            }
        };
        // A curve the run that holds it cannot speak for: it only cleared it.
        let mut unexplained: HashMap<String, Vec<String>> = HashMap::new();
        for (well, set, json) in &records {
            let Some(names) = names_of.get(&(well.clone(), set.clone())) else {
                continue;
            };
            // A restore of some other module's version: not a SandiMin curve, not ours to label.
            let Some(run) = sandimin_run(json) else {
                continue;
            };
            let units = output_units(&run, &mut unit_read);
            for name in names {
                match units.iter().find(|(known, _)| known == name) {
                    Some((_, unit)) if !unit.trim().is_empty() => given += state(well, name, unit)?,
                    Some(_) => {}
                    None => unexplained.entry(well.clone()).or_default().push(name.clone()),
                }
            }
        }
        for (well, mut names) in unexplained {
            for (_, _, json) in records.iter().rev().filter(|(of, _, _)| *of == well) {
                if names.is_empty() {
                    break;
                }
                let Some(run) = sandimin_run(json) else {
                    continue;
                };
                for (name, unit) in output_units(&run, &mut unit_read) {
                    if let Some(at) = names.iter().position(|left| *left == name) {
                        names.swap_remove(at);
                        if !unit.trim().is_empty() {
                            given += state(&well, &name, &unit)?;
                        }
                    }
                }
            }
        }
        conn.execute("INSERT INTO project_meta (key, value) VALUES (?1, ?2)", duckdb::params![OUTPUT_UNITS_KEY, OUTPUT_UNITS_DONE])?;
        Ok(given)
    })
    .map_err(text)
}

/// Names of the curves earlier SandiMin runs wrote for this well that belong to the same output
/// family as a run with `prefix`: every `VOL_*` curve (volumes ignore the prefix) and every
/// `<prefix>_*` curve. Read from the log-set record, so a curve of the same name written by
/// anything else is never touched.
fn sandimin_curves_of_earlier_runs(conn: &Connection, well_id: &str, prefix: &str) -> Result<Vec<String>, String> {
    let own = format!("{}_", prefix.trim().to_uppercase());
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT upper(a.curve_name) FROM computed_curves_archive a JOIN log_sets s ON s.set_id = a.set_id WHERE s.well_id = ?1 AND s.module = 'sandimin'",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt.query_map(duckdb::params![well_id], |row| row.get::<_, String>(0)).map_err(|e| e.to_string())?;
    let mut names = Vec::new();
    for row in rows {
        let name = row.map_err(|e| e.to_string())?;
        if name.starts_with("VOL_") || name.starts_with(&own) {
            names.push(name);
        }
    }
    Ok(names)
}

/// AUDIT-2026-08-20 PL-1: say, once for the run, that some volumes came from a search that had not
/// finished. The count is the whole message - one sample in twenty thousand is a curiosity, a fifth
/// of a well is a model that the live tools cannot separate - so it is reported rather than reduced
/// to a yes/no, and the worst well is named because that is where the model has to be looked at.
fn convergence_note(wells: &[SandiminWellResult]) -> Option<String> {
    let bad: usize = wells.iter().map(|w| w.unconverged).sum();
    if bad == 0 {
        return None;
    }
    let solved: usize = wells.iter().map(|w| w.rows_solved).sum();
    let pct = |part: usize, whole: usize| -> f64 {
        if whole == 0 { 0.0 } else { 100.0 * part as f64 / whole as f64 }
    };
    let worst = wells
        .iter()
        .filter(|w| w.unconverged > 0)
        .max_by(|a, b| pct(a.unconverged, a.rows_solved).total_cmp(&pct(b.unconverged, b.rows_solved)));
    let where_ = match worst {
        Some(w) if wells.len() > 1 => {
            format!(" - worst in {} at {:.0}%", w.well_id, pct(w.unconverged, w.rows_solved))
        }
        _ => String::new(),
    };
    Some(format!(
        "{bad} of {solved} solved samples ({:.1}%) came from a solve that stopped before reaching the optimum{where_}. Those volumes are feasible - they honour unity and every Max - but they are not the best fit this model can give, and RECON cannot tell you which ones they are. It is what a model the live input logs cannot separate looks like: drop a component whose response the inputs do not distinguish, or add an input log.",
        pct(bad, solved)
    ))
}

/// Rebuilds a tool's measurement in its DISPLAY domain from the solved native prediction:
/// Plain tools are already physical; a conductivity row predicts C^(1/w) → resistivity = pred^−w;
/// a PEF row predicts U = Pe·ρe → PEF = U/ρe.
fn recon_display(kind: &TKind, native: f64, rhob: Option<f64>) -> f64 {
    match *kind {
        TKind::Plain => native,
        TKind::Cond(w, _) | TKind::DualWater(w, _) => {
            if native > 1e-12 {
                native.powf(-w)
            } else {
                f64::NAN
            }
        }
        // sqrt(C) back to resistivity.
        TKind::Indonesia(_) => {
            if native > 1e-12 {
                native.powi(-2)
            } else {
                f64::NAN
            }
        }
        TKind::Pef(_) => match rhob {
            Some(rb) if rb.is_finite() && rb > 0.0 => native / rho_e(rb),
            _ => f64::NAN,
        },
    }
}

fn is_cond_key(key: &str) -> bool {
    let k = key.trim().to_uppercase();
    k == "CT" || k == "CXO"
}

fn is_pef_key(key: &str) -> bool {
    key.trim().eq_ignore_ascii_case("PEF")
}

/// Litho-Density electron density from bulk density: inverse of ρₐ = 1.0704·ρₑ − 0.1883.
/// Shared with the legacy `multimin` module so both solvers convert Pe↔U with one relation
/// (divergent Pe physics between the two solvers is the hazard this centralises away).
pub(crate) fn rho_e(rhob: f64) -> f64 {
    (rhob + 0.1883) / 1.0704
}

/// Volumetric photoelectric factor U = Pe·ρₑ — the quantity that mixes linearly by
/// volume. Per-electron PEF does NOT, so a measured PEF reading is converted to U here
/// before it enters the linear system. `None` for a non-physical RHOB.
#[allow(dead_code)] // exercised by the pef_converts_to_u_before_mixing test; inline in the hot path
fn pef_to_u(pef: f64, rhob: f64) -> Option<f64> {
    (pef.is_finite() && rhob.is_finite() && rhob > 0.0).then(|| pef * rho_e(rhob))
}

/// How a tool's measurement enters the least-squares system.
#[derive(Clone, Copy)]
enum TKind {
    /// Endpoint response mixes linearly (RHOB, NPHI, DT, GR, U, …).
    Plain,
    /// Resistivity → conductivity^(1/w) transform (CT/CXO); carries w and whether it is the deep
    /// (CT, U-zone) tool — the latter selects the zone/water conductivity when an FTEMP curve rebuilds
    /// the row per sample.
    Cond(f64, bool),
    /// PEF → U = Pe·ρe conversion before mixing; carries the PEF-space σ.
    Pef(f64),
    /// A conductivity tool read through the Indonesia equation inside the inversion (wet
    /// clay/shale models). It has no linear row: its reading goes to `solve_with_readings` in
    /// sqrt(C). Carries whether it is the deep (CT) tool.
    Indonesia(bool),
    /// A conductivity tool read through the dual-water equation inside the inversion, in
    /// C^(1/w). Carries w and whether it is the deep (CT) tool.
    DualWater(f64, bool),
}

// ---------------------------------------------------------------------------
// Solver — bounded (0 ≤ v ≤ hi), optionally equality-constrained (cᵀv = 1)
// active-set least squares.
// ---------------------------------------------------------------------------

/// A^T (A v − b), the gradient of ½‖Av−b‖².
fn grad(a: &[Vec<f64>], b: &[f64], v: &[f64], n: usize) -> Vec<f64> {
    let m = a.len();
    let mut g = vec![0.0; n];
    for i in 0..m {
        let pred: f64 = (0..n).map(|c| a[i][c] * v[c]).sum();
        let r = pred - b[i];
        for (c, gc) in g.iter_mut().enumerate() {
            *gc += a[i][c] * r;
        }
    }
    g
}

#[derive(Clone, Copy, PartialEq)]
enum BState {
    Free,
    AtLo,
    AtHi,
}

/// AUDIT-2026-08-20 PL-1: what a solve returned, and whether it is the ANSWER or merely the last
/// place the search got to. Every iterate the solver holds is feasible - inside the box and on the
/// unity plane - so a run that stops early still hands back volumes that look exactly like an
/// interpretation. Only the KKT exit proves them optimal; the other four (a vertex with nothing
/// left free, a singular sub-solve, a step that pinned nothing, and the iteration budget running
/// out) return a point the search had not finished with. Without this flag those five are one
/// value at the call site, which is the whole finding.
struct BoundedSolve {
    v: Vec<f64>,
    converged: bool,
}

/// min‖Av−b‖² s.t. 0 ≤ v ≤ hi and (optionally) cᵀv = 1.
/// Active-set: solve the KKT system on the free set (fixed components folded into the RHS),
/// line-search from the current feasible point to the first bound crossing, and release
/// bound components whose KKT multiplier has the wrong sign.
fn solve_bounded_lsq(
    a: &[Vec<f64>],
    b: &[f64],
    unity_c: Option<&[f64]>,
    hi: &[f64],
    n: usize,
) -> Option<BoundedSolve> {
    solve_bounded_lsq_within(a, b, unity_c, hi, n, active_set_passes(n))
}

/// min‖Av−b‖² s.t. lo ≤ v ≤ hi and (optionally) cᵀv = 1 - the zero-based problem in another
/// variable. Write v = lo + s·u with s = 1 − cᵀlo, the room the minimums leave on the unity plane
/// (s = 1 without unity). Then cᵀu = 1 and 0 ≤ u ≤ (hi − lo)/s, and the residual is
/// (sA)u − (b − A·lo): exactly what `solve_bounded_lsq` solves. With every minimum at zero this
/// IS that call, so a model without minimums is solved by the same arithmetic as before.
/// The caller refuses a request whose minimums leave no room (s ≤ 0) before any sample is read.
/// The value a chi-square variable with `k` degrees of freedom stays under 95 % of the time.
/// Computed, not tabulated: the series for the regularized lower incomplete gamma function
/// P(k/2, x/2), with ln Gamma(k/2 + 1) climbed from Gamma(1) = 1 or Gamma(1/2) = sqrt(pi), and
/// solved for P = 0.95 by bisection. `k = 0` has no such value.
fn chi_square_95(k: usize) -> f64 {
    if k == 0 {
        return f64::NAN;
    }
    let a = k as f64 / 2.0;
    let (mut ln_gamma, mut t) = if k % 2 == 0 { (0.0, 1.0) } else { (std::f64::consts::PI.sqrt().ln(), 0.5) };
    while t < a + 0.75 {
        ln_gamma += f64::ln(t);
        t += 1.0;
    }
    // ln_gamma is now ln Gamma(a + 1).
    let below = |x: f64| -> f64 {
        let h = x / 2.0;
        if h <= 0.0 {
            return 0.0;
        }
        let (mut term, mut sum) = (1.0f64, 1.0f64);
        for j in 1..2000 {
            term *= h / (a + j as f64);
            sum += term;
            if term < sum * 1e-17 {
                break;
            }
        }
        (a * h.ln() - h - ln_gamma).exp() * sum
    };
    let (mut lo, mut hi) = (0.0f64, k as f64 + 20.0 * (k as f64).sqrt() + 20.0);
    for _ in 0..100 {
        let mid = 0.5 * (lo + hi);
        if below(mid) < 0.95 {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

fn solve_boxed_lsq(
    a: &[Vec<f64>],
    b: &[f64],
    unity_c: Option<&[f64]>,
    lo: &[f64],
    hi: &[f64],
    n: usize,
) -> Option<BoundedSolve> {
    if lo.iter().all(|l| *l == 0.0) {
        return solve_bounded_lsq(a, b, unity_c, hi, n);
    }
    let room = match unity_c {
        Some(c) => 1.0 - c.iter().zip(lo).map(|(c, l)| c * l).sum::<f64>(),
        None => 1.0,
    };
    if !(room > 0.0) {
        return None;
    }
    let scaled: Vec<Vec<f64>> = a.iter().map(|row| row.iter().map(|x| x * room).collect()).collect();
    let moved: Vec<f64> = a.iter().zip(b).map(|(row, bi)| bi - row.iter().zip(lo).map(|(x, l)| x * l).sum::<f64>()).collect();
    let span: Vec<f64> = hi.iter().zip(lo).map(|(h, l)| (h - l) / room).collect();
    let solved = solve_bounded_lsq(&scaled, &moved, unity_c, &span, n)?;
    Some(BoundedSolve { v: solved.v.iter().zip(lo).map(|(u, l)| l + room * u).collect(), converged: solved.converged })
}

/// How many active-set passes a model of `n` components is allowed. Each pass either frees one
/// bound component or pins at least one, so a run of them terminates - unless the model is
/// degenerate enough to cycle, which is the case this budget exists to stop and PL-1's flag exists
/// to report. Named rather than inline so the exhausted branch can be reached from a test on a
/// well-posed problem, instead of only by constructing one that cycles.
fn active_set_passes(n: usize) -> usize {
    8 * n + 12
}

fn solve_bounded_lsq_within(
    a: &[Vec<f64>],
    b: &[f64],
    unity_c: Option<&[f64]>,
    hi: &[f64],
    n: usize,
    max_outer: usize,
) -> Option<BoundedSolve> {
    if a.is_empty() {
        return None;
    }
    // Feasible start: spread the unity budget over the unity components, capped by hi;
    // non-unity (X-zone fluid) components start mid-box.
    let mut v = vec![0.0f64; n];
    match unity_c {
        Some(c) => {
            let k = c.iter().filter(|&&ci| ci != 0.0).count().max(1);
            let mut budget = 1.0f64;
            let share = 1.0 / k as f64;
            for i in 0..n {
                if c[i] != 0.0 {
                    v[i] = share.min(hi[i]);
                    budget -= c[i] * v[i];
                }
            }
            // Distribute any remainder (from hi caps) over uncapped unity components.
            if budget.abs() > 1e-12 {
                for i in 0..n {
                    if c[i] != 0.0 && v[i] < hi[i] {
                        let add = (budget / c[i]).min(hi[i] - v[i]).max(0.0);
                        v[i] += add;
                        budget -= c[i] * add;
                        if budget.abs() < 1e-12 {
                            break;
                        }
                    }
                }
            }
            for i in 0..n {
                if c[i] == 0.0 {
                    v[i] = (0.25f64).min(hi[i]);
                }
            }
        }
        None => {
            for i in 0..n {
                v[i] = (0.25f64).min(hi[i]);
            }
        }
    }

    let mut state = vec![BState::Free; n];
    let mut solved_once = false;

    for _ in 0..max_outer {
        let free: Vec<usize> = (0..n).filter(|&c| state[c] == BState::Free).collect();
        if free.is_empty() {
            // Every component pinned: there is no free set left to test the KKT signs on, so this
            // vertex is where the search ran out of room rather than where it finished.
            return solved_once.then(|| BoundedSolve { v, converged: false });
        }

        // Contribution of components fixed at their upper bound.
        let fixed_hi: Vec<usize> = (0..n).filter(|&c| state[c] == BState::AtHi).collect();
        let m = a.len();
        let k = free.len();
        let with_unity = unity_c.is_some();
        let dim = k + usize::from(with_unity);
        let mut mat = vec![vec![0.0f64; dim]; dim];
        let mut rhs = vec![0.0f64; dim];
        // b' = b − A_H v_H
        let bprime: Vec<f64> = (0..m)
            .map(|i| b[i] - fixed_hi.iter().map(|&c| a[i][c] * hi[c]).sum::<f64>())
            .collect();
        for p in 0..k {
            for q in 0..k {
                let g: f64 = (0..m).map(|i| a[i][free[p]] * a[i][free[q]]).sum();
                mat[p][q] = 2.0 * g;
            }
            rhs[p] = 2.0 * (0..m).map(|i| a[i][free[p]] * bprime[i]).sum::<f64>();
        }
        if let Some(c) = unity_c {
            for p in 0..k {
                mat[p][k] = c[free[p]];
                mat[k][p] = c[free[p]];
            }
            rhs[k] = 1.0 - fixed_hi.iter().map(|&i| c[i] * hi[i]).sum::<f64>();
        }
        let sol = match solve_linear_opt(mat, rhs) {
            Some(s) if s.iter().all(|x| x.is_finite()) => s,
            // Singular free set: two components the live tools cannot tell apart. Whatever the
            // previous iteration reached is kept, but it was never tested against this system.
            _ => return solved_once.then(|| BoundedSolve { v, converged: false }),
        };
        let mut u = vec![0.0f64; n];
        for (idx, &c) in free.iter().enumerate() {
            u[c] = sol[idx];
        }
        for &c in &fixed_hi {
            u[c] = hi[c];
        }
        let mu = if with_unity { sol[k] } else { 0.0 };

        let feasible = free.iter().all(|&c| u[c] >= -1e-12 && u[c] <= hi[c] + 1e-12);
        if feasible {
            for c in 0..n {
                v[c] = u[c].clamp(0.0, hi[c]);
            }
            solved_once = true;
            // KKT sign check on bound components: at-lo needs 2g+μc ≥ 0, at-hi needs ≤ 0.
            let g = grad(a, b, &v, n);
            let cvec = unity_c;
            let mut release = None;
            let mut worst = 1e-9;
            for c in 0..n {
                let cc = cvec.map(|cv| cv[c]).unwrap_or(0.0);
                let kkt = 2.0 * g[c] + mu * cc;
                match state[c] {
                    BState::AtLo if -kkt > worst => {
                        worst = -kkt;
                        release = Some(c);
                    }
                    BState::AtHi if kkt > worst => {
                        worst = kkt;
                        release = Some(c);
                    }
                    _ => {}
                }
            }
            match release {
                Some(c) => state[c] = BState::Free,
                // The one exit that proves anything: feasible, and no bound component wants to
                // move. This is the constrained least-squares optimum.
                None => return Some(BoundedSolve { v, converged: true }),
            }
        } else {
            // Step from feasible v toward u until the first free component hits a bound.
            let mut alpha: f64 = 1.0;
            for &c in &free {
                let d = u[c] - v[c];
                if d < -1e-18 && u[c] < 0.0 {
                    alpha = alpha.min(v[c] / -d);
                } else if d > 1e-18 && u[c] > hi[c] {
                    alpha = alpha.min((hi[c] - v[c]) / d);
                }
            }
            let mut any_fixed = false;
            for c in 0..n {
                v[c] += alpha * (u[c] - v[c]);
            }
            for &c in &free {
                if v[c] <= 1e-10 {
                    v[c] = 0.0;
                    state[c] = BState::AtLo;
                    any_fixed = true;
                } else if v[c] >= hi[c] - 1e-10 {
                    v[c] = hi[c];
                    state[c] = BState::AtHi;
                    any_fixed = true;
                }
            }
            if !any_fixed {
                // The step left the box but pinned nothing: the active set cannot change, so the
                // next iteration would repeat this one. Stop rather than spin.
                return solved_once.then(|| BoundedSolve { v, converged: false });
            }
        }
    }
    // Iteration budget spent. `v` is the last feasible point the search accepted, which is an
    // answer only in the sense that it is in the right shape.
    solved_once.then(|| BoundedSolve { v, converged: false })
}

/// Gaussian elimination with partial pivoting. Returns None for a singular system.
fn solve_linear_opt(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Option<Vec<f64>> {
    let k = b.len();
    for col in 0..k {
        let mut pivot = col;
        for r in (col + 1)..k {
            if a[r][col].abs() > a[pivot][col].abs() {
                pivot = r;
            }
        }
        if a[pivot][col].abs() < 1e-15 {
            return None;
        }
        a.swap(col, pivot);
        b.swap(col, pivot);
        for r in (col + 1)..k {
            let f = a[r][col] / a[col][col];
            for c in col..k {
                a[r][c] -= f * a[col][c];
            }
            b[r] -= f * b[col];
        }
    }
    let mut x = vec![0.0; k];
    for col in (0..k).rev() {
        let mut s = b[col];
        for c in (col + 1)..k {
            s -= a[col][c] * x[c];
        }
        x[col] = s / a[col][col];
    }
    Some(x)
}

// ---------------------------------------------------------------------------
// Endpoint library — Jauhar's default component library (owner adjudication
// DEC-078, 2026-08-19; custody history is recorded in docs/IP_PROVENANCE.md
// §2.2 and docs/takeover/DECISIONS.md — it is deliberately not restated here).
// Every value carries per-value provenance via `LibRow::src`: values the
// Schlumberger Log Interpretation Charts (2013 ed.) state in print are cited
// to their page; every other value is the owner's default. Values were
// verified against the book page by page on 2026-08-19 — a citation code may
// only be used where the printed page states the library's exact number.
// Display units: RHOB g/cc, NPHI v/v, DT us/ft, GR API, PEF b/e, U b/cc,
// THOR ppm, POTA %, URAN ppm, VP km/s, VS km/s, EPT ns/m, EATT dB/m, SIGMA c.u.
// CT/CXO endpoints are computed from the fluid properties at run time.
// ---------------------------------------------------------------------------

#[allow(dead_code)] // canonical tool-key ordering, referenced by docs/spec + future validation
pub const TOOL_KEYS: [&str; 14] =
    ["RHOB", "NPHI", "DT", "GR", "PEF", "U", "THOR", "POTA", "URAN", "VP", "VS", "EPT", "EATT", "SIGMA"];

struct LibRow {
    name: &'static str,
    kind: &'static str,
    zone: &'static str,
    fluid_type: &'static str,
    cec: f64,
    /// Wet-clay total porosity φ_clay (clays; the Wet-Clay-Porosity bound-water source).
    /// Owner default per DEC-078; custody history in docs/IP_PROVENANCE.md §2.2. 0 for non-clays.
    wcp: f64,
    max_vol: f64,
    /// [RHOB, NPHI, DT, GR, PEF, U, THOR, POTA, URAN, EPT, SIGMA]  (VP/VS derived from DT)
    v: [f64; 11],
    /// Per-value provenance code, one ASCII char per `v` slot (same order):
    /// `B` = stated in Schlumberger Log Interpretation Charts (2013), Appendix B pp. 279–280;
    /// `C` = stated in Appendix C p. 281; `A` = Appendix B states it as an approximate value;
    /// `W` = carried from chart Por-1 p. 212's stated fluid velocity (5,300 ft/s = 188.7 µs/ft);
    /// `J` = Jauhar's default (owner adjudication DEC-078) — the book does not state this number.
    /// `N` = no default at all: the slot is empty and the model types it (the special fluid).
    /// A `B`/`C` code is only legal where the printed page states the exact library value; the
    /// owned test pins the complete matrix and spot-checks cited cells against the printed numbers.
    src: &'static str,
}

const fn m(name: &'static str, v: [f64; 11], src: &'static str) -> LibRow {
    LibRow { name, kind: "mineral", zone: "", fluid_type: "", cec: 0.0, wcp: 0.0, max_vol: 1.0, v, src }
}
const fn clay(name: &'static str, cec: f64, wcp: f64, v: [f64; 11], src: &'static str) -> LibRow {
    LibRow { name, kind: "clay", zone: "", fluid_type: "", cec, wcp, max_vol: 1.0, v, src }
}
const fn fl(name: &'static str, zone: &'static str, fluid_type: &'static str, v: [f64; 11], src: &'static str) -> LibRow {
    LibRow { name, kind: "fluid", zone, fluid_type, cec: 0.0, wcp: 0.0, max_vol: 0.5, v, src }
}

/// Expand a [`LibRow::src`] code into the full machine-readable source string (SB-MIN-009).
const SRC_APPENDIX_B: &str =
    "Schlumberger Log Interpretation Charts (2013 ed.), Appendix B Logging Tool Response in Sedimentary Minerals, pp. 279-280";
const SRC_APPENDIX_C: &str =
    "Schlumberger Log Interpretation Charts (2013 ed.), Appendix C Acoustic Characteristics of Common Formations and Fluids, p. 281";
const SRC_APPENDIX_B_APPROX: &str =
    "Schlumberger Log Interpretation Charts (2013 ed.), Appendix B pp. 279-280, stated as an approximate value";
const SRC_POR1_FLUID: &str =
    "Schlumberger Log Interpretation Charts (2013 ed.), chart Por-1 p. 212 stated fluid velocity 5,300 ft/s (= 188.7 us/ft, carried as 189)";
const SRC_OWNER: &str =
    "Jauhar default endpoint library, owner adjudication DEC-078 (2026-08-19); docs/takeover/DECISIONS.md";
const SRC_NONE: &str =
    "No default: a special fluid's responses are typed for the model that uses it (docs/multimin_ref_spec.md section E3)";
const SRC_DERIVED_FROM_DT: &str =
    "derived at library build: VP = 304.8/DT, VS = VP/1.7 for non-fluids (0 for fluids); provenance follows DT";

fn endpoint_source_text(code: u8) -> &'static str {
    match code {
        b'B' => SRC_APPENDIX_B,
        b'C' => SRC_APPENDIX_C,
        b'A' => SRC_APPENDIX_B_APPROX,
        b'W' => SRC_POR1_FLUID,
        b'N' => SRC_NONE,
        _ => SRC_OWNER,
    }
}

/// Jauhar's default component library (owner adjudication DEC-078), in the dropdown order of
/// his screenshot. Values are unchanged by the custody work; each row's `src` string records,
/// slot by slot, whether the 2013 chartbook states the number in print or the value is his own.
#[rustfmt::skip]
const LIB: &[LibRow] = &[
    //                       RHOB   NPHI    DT     GR    PEF     U    THOR  POTA  URAN   EPT  SIGMA
    m("Calcite",           [2.71,  0.000,  47.5, 11.0,  5.08, 13.8,  0.0,  0.00,  1.4,  9.1,  7.4], "BBJJJBJJJBJ"),
    m("Quartz",            [2.65, -0.050,  55.5,  1.0,  1.81,  4.8,  0.0,  0.00,  0.1,  7.2,  4.7], "JJJJJBJJJBJ"),
    m("Dolomite",          [2.85,  0.025,  43.5,  8.0,  3.14,  9.0,  0.1,  0.00,  0.9,  8.7,  6.9], "BJCJJBJJJBJ"),
    m("Orthoclase",        [2.57, -0.010,  69.0,171.0,  2.86,  8.7,  1.1, 10.21,  0.4,  7.6, 15.3], "JJBJJJJJJJJ"),
    m("Albite",            [2.60, -0.005,  49.0,  8.0,  1.68,  5.6,  0.0,  0.50,  0.0,  7.6, 11.4], "JJBJJJJJJJJ"),
    m("Anhydrite",         [2.98, -0.020,  50.0,  5.0,  5.05, 14.95, 0.2,  0.00,  0.4,  8.4, 12.0], "BBBJJJJJJBB"),
    m("Halite",            [2.04, -0.030,  67.0,  5.0,  4.65,  9.7,  0.2,  0.00,  0.0,  8.2,750.0], "BBBJJJJJJJJ"),
    m("Gypsum",            [2.35,  0.540,  52.0,  5.0,  3.99,  9.46, 0.0,  0.00,  0.3,  6.8, 20.0], "BJBJJJJJJBJ"),
    m("Pyrite",            [4.99,  0.000,  39.2,  5.0, 16.97, 82.0,  0.0,  0.00,  0.0,  0.0, 90.0], "BJBJJJJJJJB"),
    m("Siderite",          [3.88,  0.180,  44.0,  6.0, 14.70, 72.0,  0.4,  0.00,  0.5,  8.9, 54.2], "JJJJJJJJJJJ"),
    m("Muscovite",         [2.85,  0.240,  49.0,130.0,  2.40, 11.5,  0.0,  7.80,  0.7,  8.9, 95.3], "JJBJBJJJJJJ"),
    m("Biotite",           [3.04,  0.130,  50.8,127.0,  6.27, 21.6,  1.5,  7.20,  0.7,  7.8, 54.1], "JJBJJJJJJJJ"),
    clay("Glauconite", 0.20, 0.156, [2.96, 0.410,  49.4,150.0,  5.32, 16.5,  2.8,  5.60,  5.1, 12.0, 89.6], "JJJJJJJJJJJ"),
    clay("Kaolinite",  0.10, 0.058, [2.62, 0.451,  85.3,104.0,  1.83,  5.38,18.9,  0.08,  3.1,  8.0, 20.1], "BJJJJJJJJAJ"),
    clay("Chlorite",   0.15, 0.101, [2.81, 0.520,  85.3, 56.0,  6.30, 21.7, 11.0,  0.67,  3.5,  8.0, 43.7], "JBJJBJJJJAJ"),
    clay("Illite",     0.25, 0.104, [2.78, 0.247,  85.3,160.0,  4.00, 11.12,12.3,  4.48,  4.8,  8.0, 40.6], "JJJJJJJJJAJ"),
    clay("Montmorillonite",1.0, 1.0,[2.63,0.218, 85.3,168.0,  2.70,  7.61,20.6,  0.58,  7.1,  8.0, 20.2], "JJJJJJJJJAJ"),
    clay("Clay",       0.00, 0.120, [2.65, 0.350, 100.0,152.0,  3.50, 10.0,  6.0,  2.00, 12.0,  8.0, 30.0], "JJJJJJJJJJJ"),
    m("Coal",              [1.19,  0.520, 160.0, 10.0,  0.20,  0.24, 0.0,  0.00,  0.0,  0.0,  0.0], "BBBJBBJJJJJ"),
    m("Kerogen",           [1.10,  0.600, 150.0,100.0,  0.24,  0.26, 0.0,  0.00, 10.0,  0.0,  0.0], "JJJJJJJJJJJ"),
    fl("Water Sxo", "X", "water",       [1.00, 1.00, 189.0, 0.0, 0.36, 0.40, 0.0, 0.0, 0.0, 29.0, 50.0], "JJWJJJJJJJJ"),
    fl("Water Sw",  "U", "water",       [1.00, 1.00, 189.0, 0.0, 0.36, 0.40, 0.0, 0.0, 0.0, 29.0, 50.0], "JJWJJJJJJJJ"),
    fl("BoundWater", "", "bound_water", [1.00, 1.00, 189.0, 0.0, 0.36, 0.39, 0.0, 0.0, 0.0, 30.0, 50.0], "JJWJJJJJJJJ"),
    fl("Oil Sxo",   "X", "oil",         [0.80, 1.00, 189.0, 0.0, 0.12, 0.11, 0.0, 0.0, 0.0,  5.0, 21.0], "JJJJJJJJJJJ"),
    fl("Oil Sw",    "U", "oil",         [0.80, 1.00, 189.0, 0.0, 0.12, 0.11, 0.0, 0.0, 0.0,  5.0, 21.0], "JJJJJJJJJJJ"),
    fl("Gas Sxo",   "X", "gas",         [0.20, 0.44, 250.0, 0.0, 0.09, 0.02, 0.0, 0.0, 0.0,  3.3,  5.0], "JJJJJJJJJJJ"),
    fl("Gas Sw",    "U", "gas",         [0.20, 0.44, 250.0, 0.0, 0.09, 0.02, 0.0, 0.0, 0.0,  3.3,  5.0], "JJJJJJJJJJJ"),
    // Pore space filled with mud solids, in the flushed zone. EVERY slot is empty on purpose: no
    // response is shipped for it, the model types them, and a run refuses a density log without one.
    fl("Special Sxo", "X", "special",   [0.00, 0.00,   0.0, 0.0, 0.00, 0.00, 0.0, 0.0, 0.0,  0.0,  0.0], "NNNNNNNNNNN"),
];

pub fn sandimin_library() -> Vec<Component> {
    LIB.iter()
        .map(|r| {
            let mut endpoints: HashMap<String, f64> = HashMap::new();
            let mut endpoint_sources: HashMap<String, String> = HashMap::new();
            let [rhob, nphi, dt, gr, pef, u, thor, pota, uran, ept, sigma] = r.v;
            let is_fluid = r.kind == "fluid";
            let vp = if dt > 0.0 { 304.8 / dt } else { 0.0 };
            let vs = if is_fluid { 0.0 } else { vp / 1.7 };
            for (k, val) in [
                ("RHOB", rhob),
                ("NPHI", nphi),
                ("DT", dt),
                ("GR", gr),
                ("PEF", pef),
                ("U", u),
                ("THOR", thor),
                ("POTA", pota),
                ("URAN", uran),
                ("VP", (vp * 100.0).round() / 100.0),
                ("VS", (vs * 100.0).round() / 100.0),
                ("EPT", ept),
                ("EATT", 0.0),
                ("SIGMA", sigma),
            ] {
                endpoints.insert(k.to_string(), val);
            }
            // Per-value provenance (SB-MIN-009): the 11 stored slots expand their row code;
            // VP/VS record the derivation; EATT's structural zero and the two row scalars
            // (CEC, WCP) are the owner's defaults per DEC-078.
            let codes = r.src.as_bytes();
            debug_assert_eq!(codes.len(), 11, "one provenance code per stored slot");
            for (slot, k) in ["RHOB", "NPHI", "DT", "GR", "PEF", "U", "THOR", "POTA", "URAN", "EPT", "SIGMA"]
                .iter()
                .enumerate()
            {
                endpoint_sources
                    .insert(k.to_string(), endpoint_source_text(codes[slot]).to_string());
            }
            for k in ["VP", "VS"] {
                endpoint_sources.insert(k.to_string(), SRC_DERIVED_FROM_DT.to_string());
            }
            for k in ["EATT", "CEC", "WCP"] {
                endpoint_sources.insert(k.to_string(), SRC_OWNER.to_string());
            }
            Component {
                name: r.name.to_string(),
                kind: r.kind.to_string(),
                zone: r.zone.to_string(),
                fluid_type: r.fluid_type.to_string(),
                endpoints,
                endpoint_sources,
                cec: r.cec,
                wet_clay_porosity: r.wcp,
                max_vol: r.max_vol,
                min_vol: 0.0,
                wet: false,
                resistivity: 0.0,
                bound_fraction: 1.0,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AUDIT-2026-08-20 finding 81. The list the dialog OFFERS used to re-encode selectability as
    /// string literals, while `run_sandimin` enforces `SwModel::solver_selectable`. Two encodings
    /// of one rule can only ever agree by luck: a twelfth registry identity marked non-selectable
    /// would still have been offered, and the run would then refuse it - an option the user can
    /// pick and the solver will not compute. Both sides, so neither an offer-everything nor an
    /// offer-nothing implementation passes.
    #[test]
    fn the_models_the_dialog_offers_are_exactly_the_ones_the_solver_will_run() {
        let offered: Vec<&str> = solver_selectable_models().iter().map(|choice| choice.id).collect();
        let catalog = sw_model_catalog();
        for choice in &catalog {
            let refusal = run_sandimin_selectability_probe(choice.model);
            if choice.model.solver_selectable() {
                assert!(
                    offered.contains(&choice.id),
                    "{} is a solver model but the dialog does not offer it",
                    choice.id
                );
                assert!(refusal.is_empty(), "{} is offered and must not be refused", choice.id);
            } else {
                assert!(
                    !offered.contains(&choice.id),
                    "{} is offered but the solver refuses it by name",
                    choice.id
                );
                assert!(
                    refusal.contains(choice.id),
                    "{} is withheld and its refusal must name it",
                    choice.id
                );
            }
        }
        // Neither branch above may be the empty one, or the loop passes without proving anything:
        // the registry deliberately carries MORE identities than the solver computes.
        assert!(!offered.is_empty(), "the dialog must offer the models the solver does compute");
        assert!(
            offered.len() < catalog.len(),
            "the registry carries identities other modules own; offering all of them is the bug"
        );
    }

    fn lib_get(name: &str) -> Component {
        sandimin_library().into_iter().find(|c| c.name == name).unwrap()
    }

    /// CORRECTNESS — SB-MIN-T09, discharged for SB-CORE-005 under DEC-078 (2026-08-19):
    /// the endpoint library is Jauhar's default library, and every value carries a
    /// machine-readable source. A chartbook citation is only legal where the printed page
    /// states the library's exact number — verified page by page against the owner's copy
    /// of the 2013 edition on 2026-08-19 (Appendix B pp. 279-280, Appendix C p. 281,
    /// chart Por-1 p. 212). The complete 27-row provenance matrix is pinned by
    /// set-equality, so a silent reclassification in either direction fails here by name;
    /// custody history stays recorded in docs/IP_PROVENANCE.md §2.2, never in shipped
    /// source strings.
    #[test]
    fn every_shipped_endpoint_value_carries_a_source_and_a_chartbook_citation_appears_only_where_the_printed_page_states_the_value(
    ) {
        // A — completeness: every endpoint of every component has a non-empty source,
        // and the two row scalars carry their own entries.
        for component in sandimin_library() {
            for key in component.endpoints.keys() {
                let source = component.endpoint_sources.get(key).map(String::as_str).unwrap_or("");
                assert!(
                    !source.trim().is_empty(),
                    "{}.{key} ships without a source",
                    component.name
                );
            }
            for scalar in ["CEC", "WCP"] {
                assert!(
                    component
                        .endpoint_sources
                        .get(scalar)
                        .is_some_and(|source| !source.trim().is_empty()),
                    "{}.{scalar} ships without a source",
                    component.name
                );
            }
        }

        // B — the complete provenance matrix, pinned by set-equality. One line per row,
        // one code per stored slot (RHOB NPHI DT GR PEF U THOR POTA URAN EPT SIGMA).
        let expected: std::collections::BTreeMap<&str, &str> = [
            ("Calcite", "BBJJJBJJJBJ"),
            ("Quartz", "JJJJJBJJJBJ"),
            ("Dolomite", "BJCJJBJJJBJ"),
            ("Orthoclase", "JJBJJJJJJJJ"),
            ("Albite", "JJBJJJJJJJJ"),
            ("Anhydrite", "BBBJJJJJJBB"),
            ("Halite", "BBBJJJJJJJJ"),
            ("Gypsum", "BJBJJJJJJBJ"),
            ("Pyrite", "BJBJJJJJJJB"),
            ("Siderite", "JJJJJJJJJJJ"),
            ("Muscovite", "JJBJBJJJJJJ"),
            ("Biotite", "JJBJJJJJJJJ"),
            ("Glauconite", "JJJJJJJJJJJ"),
            ("Kaolinite", "BJJJJJJJJAJ"),
            ("Chlorite", "JBJJBJJJJAJ"),
            ("Illite", "JJJJJJJJJAJ"),
            ("Montmorillonite", "JJJJJJJJJAJ"),
            ("Clay", "JJJJJJJJJJJ"),
            ("Coal", "BBBJBBJJJJJ"),
            ("Kerogen", "JJJJJJJJJJJ"),
            ("Water Sxo", "JJWJJJJJJJJ"),
            ("Water Sw", "JJWJJJJJJJJ"),
            ("BoundWater", "JJWJJJJJJJJ"),
            ("Oil Sxo", "JJJJJJJJJJJ"),
            ("Oil Sw", "JJJJJJJJJJJ"),
            ("Gas Sxo", "JJJJJJJJJJJ"),
            ("Gas Sw", "JJJJJJJJJJJ"),
            ("Special Sxo", "NNNNNNNNNNN"),
        ]
        .into_iter()
        .collect();
        let actual: std::collections::BTreeMap<&str, &str> =
            LIB.iter().map(|row| (row.name, row.src)).collect();
        assert_eq!(actual, expected, "the shipped provenance matrix moved");

        // C — a citation code means the printed page states the exact library number.
        // Coal is the book's Lignite row; Dolomite's DT is Appendix C; the water rows'
        // 189 us/ft carries Por-1's stated 5,300 ft/s.
        let coal = lib_get("Coal");
        for (key, printed) in
            [("RHOB", 1.19), ("NPHI", 0.52), ("DT", 160.0), ("PEF", 0.20), ("U", 0.24)]
        {
            assert_eq!(coal.endpoints[key], printed, "Coal.{key} drifted from the printed value");
            assert!(
                coal.endpoint_sources[key].contains("Appendix B"),
                "Coal.{key} lost its citation: {}",
                coal.endpoint_sources[key]
            );
        }
        let dolomite = lib_get("Dolomite");
        assert_eq!(dolomite.endpoints["DT"], 43.5);
        assert!(dolomite.endpoint_sources["DT"].contains("Appendix C"));
        let anhydrite = lib_get("Anhydrite");
        assert_eq!(anhydrite.endpoints["SIGMA"], 12.0);
        assert!(anhydrite.endpoint_sources["SIGMA"].contains("Appendix B"));
        let water = lib_get("Water Sxo");
        assert_eq!(water.endpoints["DT"], 189.0);
        assert!(
            water.endpoint_sources["DT"].contains("Por-1")
                && water.endpoint_sources["DT"].contains("5,300"),
            "the water slowness must cite the chart's stated velocity: {}",
            water.endpoint_sources["DT"]
        );
        let illite = lib_get("Illite");
        assert_eq!(illite.endpoints["EPT"], 8.0);
        assert!(
            illite.endpoint_sources["EPT"].contains("approximate"),
            "a value the book states only approximately must say so: {}",
            illite.endpoint_sources["EPT"]
        );

        // D — near-miss values stay the owner's: the book prints 5.1 / 2.64 / 754 where
        // the library carries 5.08 / 2.65 / 750, so citing it would be false custody.
        for (name, key) in [("Calcite", "PEF"), ("Quartz", "RHOB"), ("Halite", "SIGMA")] {
            let source = &lib_get(name).endpoint_sources[key];
            assert!(
                source.contains("DEC-078") && !source.contains("Appendix"),
                "{name}.{key} must stay owner-attributed, not book-cited: {source}"
            );
        }

        // E — derived slots record their derivation and follow DT.
        assert!(lib_get("Quartz").endpoint_sources["VP"].contains("follows DT"));
    }

    /// Weighted rows for a set of components over plain (non-conductivity) tools.
    fn weighted(comps: &[&Component], keys: &[&str], sigmas: &[f64], meas: &[f64]) -> (Vec<Vec<f64>>, Vec<f64>) {
        let mut a = Vec::new();
        let mut b = Vec::new();
        for (t, key) in keys.iter().enumerate() {
            let w = 1.0 / sigmas[t];
            let row: Vec<f64> = comps
                .iter()
                .map(|c| {
                    if c.kind == "fluid" && c.zone == "U" {
                        0.0
                    } else {
                        c.endpoints[&key.to_string()] * w
                    }
                })
                .collect();
            a.push(row);
            b.push(meas[t] * w);
        }
        (a, b)
    }

    fn unity_of(comps: &[&Component]) -> Vec<f64> {
        comps
            .iter()
            .map(|c| if c.kind == "fluid" && c.zone == "X" { 0.0 } else { 1.0 })
            .collect()
    }

    /// T-ADV-17. The Output prefix is free text, so nothing stops a re-run being typed `mm` after
    /// the first was `MM`. Both halves of the fix are exercised together, because either one
    /// alone leaves the bug: `run_sandimin` upper-cases the prefix (`sandimin.rs:1202`) and the
    /// computed-curve write DELETEs on `upper(curve_name)` (`equations.rs:623`).
    ///
    /// Without them a re-run writes `mm_PHIE` beside the untouched `MM_PHIE`. Readers resolve
    /// curve names case-insensitively, so the stale row can win: a plot, a module input or a
    /// report reads the FIRST run's answer while the catalog shows a fresh run at a bumped
    /// version. Nothing about that looks wrong, which is why the second run's numbers have to be
    /// genuinely different here — a re-run producing the same values could not tell a live row
    /// from a shadow.
    #[test]
    fn a_re_run_under_a_lowercase_prefix_leaves_no_shadow_rows() {
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let wid = uuid::Uuid::new_v4();
        crate::db::insert_well(&conn, wid, "SANDI-MM17", None, None, None).unwrap();
        let ids = wid.to_string();

        // Same forward-modelled quartz/illite/water well the recon test uses.
        let q = lib_get("Quartz");
        let ill = lib_get("Illite");
        let mut wat = lib_get("Water Sxo");
        wat.zone = String::new();
        let ep = |c: &Component, k: &str| c.endpoints[k];
        let n = 16usize;
        let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
        let (mut gr, mut nphi, mut rhob, mut dt) = (vec![], vec![], vec![], vec![]);
        for i in 0..n {
            let t = i as f64 / (n - 1) as f64;
            let (vi, vw) = (0.10 + 0.25 * t, 0.10 + 0.15 * t);
            let vq = (1.0 - vi - vw).max(0.0);
            let s = vq + vi + vw;
            let (vq, vi, vw) = (vq / s, vi / s, vw / s);
            let mix = |k: &str| vq * ep(&q, k) + vi * ep(&ill, k) + vw * ep(&wat, k);
            gr.push(mix("GR") as f32);
            nphi.push(mix("NPHI") as f32);
            rhob.push(mix("RHOB") as f32);
            dt.push(mix("DT") as f32);
        }
        crate::db::insert_standard_curves_as_opened_project(
            &conn, wid, depth.clone(), gr, vec![2.0f32; n], nphi, rhob, dt, vec![f32::NAN; n],
        )
        .unwrap();
        let db = Mutex::new(conn);

        let run = |prefix: &str, comps: Vec<Component>| -> SandiminResult {
            run_sandimin(
                &db,
                &SandiminRequest {
                    input_set: None,
                    output_set: None,
                    custody: crate::workflow::test_run_custody(),
                    components: comps,
                    tools: vec![
                        ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.03 },
                        ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.03 },
                        ToolSpec { key: "DT".into(), curve: "DT".into(), sigma: 2.0 },
                        ToolSpec { key: "GR".into(), curve: "GR".into(), sigma: 6.0 },
                    ],
                    apply_well_ids: vec![ids.clone()],
                    output_prefix: prefix.into(),
                    unity: true,
                    fluid: None,
                    ftemp_curve: None,
                    recon_qc: false,
                    normalized: false,
                    sw_model: SwModel::LinearDw,
                    porosity_source: PorositySource::Cec,
                    enforce_porosity: true,
                    enforce_bndwat: true,
                    enforce_water_mud: true,
                    sigma_constraint: 0.01,
                    zone: None,
                    fluid_responses: None,
                    neutron_excavation: false,
                },
                None,
            )
        };
        let phie = || -> Vec<f32> {
            let c = db.lock().unwrap();
            fetch_curve_frame(&c, &ids, &["MM_PHIE".to_string()]).unwrap().1["MM_PHIE"].clone()
        };
        let mean = |v: &[f32]| {
            let f: Vec<f32> = v.iter().copied().filter(|x| x.is_finite()).collect();
            f.iter().sum::<f32>() / f.len().max(1) as f32
        };

        // First run, prefix typed as MM.
        let first = run("MM", vec![q.clone(), ill.clone(), wat.clone()]);
        assert!(first.error.is_none(), "err={:?}", first.error);
        let first_phie = mean(&phie());
        assert!(first_phie.is_finite() && first_phie > 0.0, "first run produced no porosity");

        // Re-run with a LOWERCASE prefix and a changed endpoint, so the answer really moves.
        let mut ill_wet = ill.clone();
        *ill_wet.endpoints.get_mut("NPHI").unwrap() += 0.10;
        let second = run("mm", vec![q, ill_wet, wat]);
        assert!(second.error.is_none(), "err={:?}", second.error);

        // The outputs are named in UPPERCASE — the prefix was canonicalized, not taken as typed.
        assert!(
            second.outputs.iter().any(|o| o == "MM_PHIE"),
            "a lowercase prefix must still write MM_*: {:?}",
            second.outputs
        );
        assert!(
            !second.outputs.iter().any(|o| o.starts_with("mm_")),
            "no output may carry the typed casing: {:?}",
            second.outputs
        );

        {
            let c = db.lock().unwrap();
            // Not one lowercase row anywhere — the DELETE reclaimed by upper(), and the write
            // stored the canonical name.
            let lower: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM computed_curves WHERE well_id = ?1 AND curve_name LIKE 'mm!_%' ESCAPE '!'",
                    duckdb::params![&ids],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(lower, 0, "a lowercase shadow curve survived the re-run");

            // Exactly one row per depth for the curve a reader would ask for. Two rows at one
            // depth is the shadow, and a case-insensitive reader can return either.
            let dupes: i64 = c
                .query_row(
                    "SELECT COALESCE(MAX(k), 0) FROM (
                       SELECT COUNT(*) AS k FROM computed_curves
                       WHERE well_id = ?1 AND upper(curve_name) = 'MM_PHIE' GROUP BY depth)",
                    duckdb::params![&ids],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(dupes, 1, "MM_PHIE has more than one row at some depth");
        }

        // And what a reader gets is the SECOND run's answer, not the first's.
        let second_phie = mean(&phie());
        assert!(
            (second_phie - first_phie).abs() > 1e-4,
            "the fixture must move between runs or this proves nothing: {first_phie} then {second_phie}"
        );
        let live = second.wells[0].mean_recon;
        assert!(live.is_finite(), "the re-run reported no reconstruction");
    }

    #[test]
    fn recon_qc_emits_per_tool_curves_and_flags_endpoint_error() {
        // Forward-model a 24-sample quartz/illite/water well from the library's own endpoints, so a
        // clean solve reconstructs the logs exactly (incoherence ~0) and a wrong endpoint inflates it.
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let wid = uuid::Uuid::new_v4();
        crate::db::insert_well(&conn, wid, "MM-RECON", None, None, None).unwrap();
        let ids = wid.to_string();
        let q = lib_get("Quartz");
        let ill = lib_get("Illite");
        let mut wat = lib_get("Water Sxo");
        wat.zone = String::new(); // shared water: in unity + seen by every tool
        let ep = |c: &Component, k: &str| c.endpoints[k];
        let n = 24usize;
        let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
        let (mut gr, mut nphi, mut rhob, mut dt) = (vec![], vec![], vec![], vec![]);
        for i in 0..n {
            let t = i as f64 / (n - 1) as f64;
            let vi = 0.05 + 0.35 * (t * 3.14).sin().powi(2);
            let vw = 0.05 + 0.20 * t;
            let vq = (1.0 - vi - vw).max(0.0);
            let s = vq + vi + vw;
            let (vq, vi, vw) = (vq / s, vi / s, vw / s);
            let mix = |k: &str| vq * ep(&q, k) + vi * ep(&ill, k) + vw * ep(&wat, k);
            gr.push(mix("GR") as f32);
            nphi.push(mix("NPHI") as f32);
            rhob.push(mix("RHOB") as f32);
            dt.push(mix("DT") as f32);
        }
        crate::db::insert_standard_curves_as_opened_project(
            &conn, wid, depth.clone(), gr, vec![2.0f32; n], nphi, rhob.clone(), dt, vec![f32::NAN; n],
        )
        .unwrap();
        let db = Mutex::new(conn);

        let tools = || {
            vec![
                ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.03 },
                ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.03 },
                ToolSpec { key: "DT".into(), curve: "DT".into(), sigma: 2.0 },
                ToolSpec { key: "GR".into(), curve: "GR".into(), sigma: 6.0 },
            ]
        };
        let run = |comps: Vec<Component>, prefix: &str| -> SandiminResult {
            run_sandimin(
                &db,
                &SandiminRequest {
                    input_set: None,
                    output_set: None,
                    custody: crate::workflow::test_run_custody(),
                    components: comps,
                    tools: tools(),
                    apply_well_ids: vec![ids.clone()],
                    output_prefix: prefix.into(),
                    unity: true,
                    fluid: None,
                    ftemp_curve: None,
                    recon_qc: true,
                    normalized: false,
                    sw_model: SwModel::LinearDw,
                    porosity_source: PorositySource::Cec,
                    enforce_porosity: true,
                    enforce_bndwat: true,
                    enforce_water_mud: true,
                    sigma_constraint: 0.01,
                    zone: None,
                    fluid_responses: None,
                    neutron_excavation: false,
                },
                None,
            )
        };
        let read = |names: &[&str]| -> HashMap<String, Vec<f32>> {
            let c = db.lock().unwrap();
            fetch_curve_frame(&c, &ids, &names.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap().1
        };
        let rms = |v: &[f32]| {
            let fin: Vec<f32> = v.iter().copied().filter(|x| x.is_finite()).collect();
            (fin.iter().map(|x| x * x).sum::<f32>() / fin.len().max(1) as f32).sqrt()
        };

        // Clean model: 4 tools + unity − 3 components = 2 DOF, so RECON is a real signal.
        let clean = run(vec![q.clone(), ill.clone(), wat.clone()], "MM");
        assert!(clean.error.is_none(), "err={:?}", clean.error);
        assert_eq!(clean.dof, 2, "dof = 4 tools + unity − 3 comps");
        assert!(clean.dof_note.is_none());
        let mean_clean = clean.wells[0].mean_recon;
        assert!(mean_clean < 0.1, "a perfect forward model should reconstruct exactly, incoherence={mean_clean}");
        for name in ["MM_RHOB_REC", "MM_RHOB_DIF", "MM_NPHI_REC", "MM_DT_REC", "MM_GR_REC"] {
            assert!(clean.outputs.iter().any(|o| o == name), "missing output {name}; got {:?}", clean.outputs);
        }
        // Reconstructed RHOB recovers the measured RHOB.
        let cols = read(&["MM_RHOB_REC"]);
        let maxdiff = cols["MM_RHOB_REC"]
            .iter()
            .zip(&rhob)
            .filter(|(r, _)| r.is_finite())
            .map(|(r, m)| (r - m).abs())
            .fold(0.0f32, f32::max);
        assert!(maxdiff < 0.02, "reconstructed RHOB should match measured, max diff {maxdiff}");

        // Inject a wrong illite density (+0.4 g/cc) → incoherence rises and the density residual is real.
        let mut ill_bad = ill.clone();
        *ill_bad.endpoints.get_mut("RHOB").unwrap() += 0.4;
        let bad = run(vec![q.clone(), ill_bad, wat.clone()], "MB");
        assert!(bad.error.is_none(), "err={:?}", bad.error);
        let mean_bad = bad.wells[0].mean_recon;
        assert!(
            mean_bad > mean_clean * 3.0 + 0.1,
            "an endpoint error should inflate incoherence: clean {mean_clean}, bad {mean_bad}"
        );
        assert!(rms(&read(&["MB_RHOB_DIF"])["MB_RHOB_DIF"]) > 0.1, "the density misfit should show in MB_RHOB_DIF");
    }

    /// AUDIT-2026-08-20 PL-1. `solve_bounded_lsq` has five ways out, and four of them hand back an
    /// iterate the search had not finished with: a vertex with nothing free left, a singular
    /// sub-solve, a step that pinned nothing, and the pass budget running out. Every one of those
    /// points is FEASIBLE - it honours the box and sits on the unity plane - so downstream it is
    /// shaped exactly like an answer, RECON cannot separate it from one, and before this the
    /// caller saw a single `Some` for all five.
    ///
    /// A 200,000-model sweep over random response matrices found ZERO of these in production
    /// shape: a degenerate model goes singular on pass one, before `solved_once` is ever set, so
    /// it returns `None` and the sample is skipped. The hungriest problem in that sweep converged
    /// in 15 passes against a budget of `8n+12`. So this pins a failure mode that has not been
    /// observed, and the flag is what would let it be seen if it ever happened.
    ///
    /// The unfinished search is produced by CUTTING THE BUDGET rather than by fabricating a model
    /// that cycles - same model, same data, one pass short - so what is measured is the reporting
    /// and not two different problems. The minimum budget is searched for rather than written
    /// down, so a solver change that made this model converge sooner cannot leave the test quietly
    /// comparing a solve against itself: it fails on the `> 1` assertion instead.
    ///
    /// Pinned from both sides, because either half alone has a lazy implementation that passes it.
    /// A flag hard-wired to `false` satisfies "the stopped search is reported" and would condemn
    /// every good run; one hard-wired to `true` satisfies "a finished search stays silent" and
    /// restores the finding exactly.
    #[test]
    fn a_solve_that_stopped_early_is_reported_and_a_finished_one_is_not() {
        // RHOB / NPHI / U against quartz, illite, kaolinite, calcite, water and gas, with Max caps
        // that bind. These are endpoint-SHAPED numbers picked to make the active set do work; the
        // subject here is the solver's bookkeeping, not the mineral physics, and nothing in this
        // test is a citable default.
        let a = vec![
            vec![2.65, 2.75, 2.60, 2.71, 1.00, 0.20],
            vec![-0.02, 0.30, 0.37, 0.00, 1.00, 0.05],
            vec![4.79, 8.60, 4.40, 13.80, 0.40, 0.10],
        ];
        let b = vec![2.20, 0.18, 4.20];
        let unity = vec![1.0; 6];
        let hi = vec![1.0, 0.15, 0.10, 0.20, 0.50, 0.50];
        let feasible = |v: &[f64], label: &str| {
            let sum: f64 = v.iter().sum();
            assert!((sum - 1.0).abs() < 1e-9, "{label}: unity must hold, got {sum}");
            assert!(
                v.iter().zip(&hi).all(|(x, h)| *x >= -1e-9 && x <= h),
                "{label}: every component inside its box, got {v:?}"
            );
        };

        let full = solve_bounded_lsq(&a, &b, Some(&unity), &hi, 6).expect("the model is solvable");
        assert!(full.converged, "a solvable model on the full budget reaches the KKT optimum");
        feasible(&full.v, "converged");

        // The smallest budget this model converges on. Cutting one pass off it is the whole seam.
        let min_pass = (1..=active_set_passes(6))
            .find(|&p| {
                solve_bounded_lsq_within(&a, &b, Some(&unity), &hi, 6, p)
                    .is_some_and(|s| s.converged)
            })
            .expect("some budget converges - the full one just did");
        assert!(
            min_pass > 1,
            "this fixture must need more than one pass, or the cut below compares a solve to itself"
        );

        let cut = solve_bounded_lsq_within(&a, &b, Some(&unity), &hi, 6, min_pass - 1)
            .expect("a stopped search still returns its last feasible point");
        assert!(!cut.converged, "a search one pass short cannot prove optimality and must not claim to");
        // The hazard restated as an assertion: the unfinished point passes every check a reader
        // could apply to it, which is exactly why the flag has to travel separately.
        feasible(&cut.v, "unconverged");

        // And the run says so, once, with the count - because the count IS the message. One sample
        // in twenty thousand is a curiosity; a tenth of a well is a model to go and look at.
        let well = |id: &str, solved: usize, bad: usize| SandiminWellResult {
            well_id: id.to_string(),
            rows_solved: solved,
            unconverged: bad,
            mean_recon: 0.5,
            core_phie: None,
            core_phit: None,
            core_gd: None,
            core_note: None,
            core_gd_note: None,
            error: None,
        };
        let note = convergence_note(&[well("SANDI-1", 900, 90), well("SANDI-2", 100, 1)])
            .expect("a run holding unconverged samples must say so");
        assert!(note.contains("91 of 1000"), "the note carries the real count: {note}");
        assert!(note.contains("SANDI-1"), "and names the worst well by share, not by size: {note}");
        assert!(
            note.contains("drop a component") || note.contains("add an input log"),
            "and says what to do about it: {note}"
        );
        assert!(
            convergence_note(&[well("SANDI-1", 900, 0), well("SANDI-2", 100, 0)]).is_none(),
            "a run where every search finished must stay silent"
        );
    }

    #[test]
    fn dof_note_set_when_exactly_determined() {
        // 3 components, 2 tools + unity = 3 equations → dof 0 → a note, and RECON ~0 regardless.
        let q = lib_get("Quartz");
        let ill = lib_get("Illite");
        let mut wat = lib_get("Water Sxo");
        wat.zone = String::new();
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let wid = uuid::Uuid::new_v4();
        crate::db::insert_well(&conn, wid, "MM-DOF", None, None, None).unwrap();
        let n = 6usize;
        let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
        crate::db::insert_standard_curves_as_opened_project(
            &conn, wid, depth, vec![40.0; n], vec![2.0; n], vec![0.2; n], vec![2.45; n], vec![80.0; n], vec![f32::NAN; n],
        )
        .unwrap();
        let db = Mutex::new(conn);
        let res = run_sandimin(
            &db,
            &SandiminRequest {
                input_set: None,
                output_set: None,
                custody: crate::workflow::test_run_custody(),
                components: vec![q, ill, wat],
                tools: vec![
                    ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.03 },
                    ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.03 },
                ],
                apply_well_ids: vec![wid.to_string()],
                output_prefix: "MM".into(),
                unity: true,
                fluid: None,
                ftemp_curve: None,
                recon_qc: false,
                normalized: false,
                sw_model: SwModel::LinearDw,
                porosity_source: PorositySource::Cec,
                enforce_porosity: true,
                enforce_bndwat: true,
                enforce_water_mud: true,
                sigma_constraint: 0.01,
                zone: None,
                fluid_responses: None,
                neutron_excavation: false,
            },
            None,
        );
        assert!(res.error.is_none(), "err={:?}", res.error);
        assert_eq!(res.dof, 0);
        assert!(res.dof_note.is_some(), "exactly-determined model should carry a dof note");
    }

    /// T-RT-18, carried onto the module that actually ships.
    ///
    /// The audit's legacy-multimin finding was that RECON_ERR reads ~0 whenever the system is
    /// exactly determined — the everyday no-PEF case — so a mis-parameterised model passes QC
    /// while its volumes are wrong. Legacy `multimin` is retired and blocked, so that instance is
    /// gone; the question that survives is whether SandiMin inherited it.
    ///
    /// It did — it cannot not, it is linear algebra: with as many equations as components the
    /// solve reproduces the measurements exactly whatever the endpoints are, so the residual
    /// carries no information about them. What SandiMin adds is that it SAYS so, via `dof_note`.
    /// `dof_note_set_when_exactly_determined` already checks the note appears. What was never
    /// asserted is the reason it has to be there, which is the whole of T-RT-18: the model is
    /// wrong, the volumes move, and RECON does not budge.
    ///
    /// The over-determined control is what makes this a statement about the DOF rather than about
    /// this particular endpoint — `recon_qc_emits_per_tool_curves_and_flags_endpoint_error` shows
    /// the same +0.4 g/cc error is caught loudly at dof 2.
    #[test]
    fn an_exactly_determined_model_hides_a_wrong_endpoint_and_only_the_dof_note_says_so() {
        let q = lib_get("Quartz");
        let ill = lib_get("Illite");
        let mut wat = lib_get("Water Sxo");
        wat.zone = String::new();

        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let wid = uuid::Uuid::new_v4();
        crate::db::insert_well(&conn, wid, "MM-BLIND", None, None, None).unwrap();
        let n = 8usize;
        let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
        crate::db::insert_standard_curves_as_opened_project(
            &conn, wid, depth, vec![40.0; n], vec![2.0; n], vec![0.2; n], vec![2.45; n], vec![80.0; n],
            vec![f32::NAN; n],
        )
        .unwrap();
        let db = Mutex::new(conn);

        // Two tools + unity against three components = exactly determined. This is the ordinary
        // one-log-missing case the audit named, not a contrived one.
        let square = || vec![
            ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.03 },
            ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.03 },
        ];
        let over = || {
            let mut t = square();
            t.push(ToolSpec { key: "DT".into(), curve: "DT".into(), sigma: 2.0 });
            t.push(ToolSpec { key: "GR".into(), curve: "GR".into(), sigma: 6.0 });
            t
        };
        let run = |comps: Vec<Component>, tools: Vec<ToolSpec>, prefix: &str| -> SandiminResult {
            run_sandimin(
                &db,
                &SandiminRequest {
                    input_set: None,
                    output_set: None,
                    custody: crate::workflow::test_run_custody(),
                    components: comps,
                    tools,
                    apply_well_ids: vec![wid.to_string()],
                    output_prefix: prefix.into(),
                    unity: true,
                    fluid: None,
                    ftemp_curve: None,
                    recon_qc: false,
                    normalized: false,
                    sw_model: SwModel::LinearDw,
                    porosity_source: PorositySource::Cec,
                    enforce_porosity: true,
                    enforce_bndwat: true,
                    enforce_water_mud: true,
                    sigma_constraint: 0.01,
                    zone: None,
                    fluid_responses: None,
                    neutron_excavation: false,
                },
                None,
            )
        };
        let mean_vol = |name: &str| -> f64 {
            let c = db.lock().unwrap();
            let cols = fetch_curve_frame(&c, &wid.to_string(), &[name.to_string()]).unwrap().1;
            let fin: Vec<f32> = cols[name].iter().copied().filter(|v| v.is_finite()).collect();
            assert!(!fin.is_empty(), "{name} produced no finite samples");
            fin.iter().map(|v| *v as f64).sum::<f64>() / fin.len() as f64
        };

        // The same endpoint error the over-determined test uses: illite 0.4 g/cc too dense.
        let mut ill_bad = ill.clone();
        *ill_bad.endpoints.get_mut("RHOB").unwrap() += 0.4;

        // --- Exactly determined: the model is wrong and the QC cannot tell. ---
        let good = run(vec![q.clone(), ill.clone(), wat.clone()], square(), "SG");
        assert!(good.error.is_none(), "err={:?}", good.error);
        assert_eq!(good.dof, 0);
        let vol_good = mean_vol("VOL_ILLITE");

        let bad = run(vec![q.clone(), ill_bad.clone(), wat.clone()], square(), "SB");
        assert!(bad.error.is_none(), "err={:?}", bad.error);
        assert_eq!(bad.dof, 0);
        let vol_bad = mean_vol("VOL_ILLITE");

        // The answer moved — this is a materially different clay volume.
        let moved = (vol_bad - vol_good).abs();
        assert!(
            moved > 0.02,
            "the wrong endpoint must actually change the answer, else the test proves nothing: \
             {vol_good} vs {vol_bad}"
        );

        // The QC did not. Both reconstructions are essentially perfect because the system is
        // square, so RECON is describing the arithmetic rather than the model.
        for (label, res) in [("correct", &good), ("wrong endpoint", &bad)] {
            let recon = res.wells[0].mean_recon;
            assert!(
                recon < 0.1,
                "{label}: an exactly-determined solve reconstructs its inputs regardless, recon={recon}"
            );
        }

        // The note is the ONLY thing standing between the user and a silently-perfect QC.
        assert!(bad.dof_note.is_some(), "the dof note must be present — nothing else flags this");
        let note = bad.dof_note.clone().unwrap();
        assert!(
            note.contains("RECON") && note.to_lowercase().contains("add an input log"),
            "the note must name RECON and say what to do about it: {note}"
        );

        // --- Control: add two tools and the reconstruction starts carrying information. ---
        let over_good = run(vec![q.clone(), ill, wat.clone()], over(), "OG");
        let over_bad = run(vec![q, ill_bad, wat], over(), "OB");
        assert_eq!(over_good.dof, 2);
        assert!(over_good.dof_note.is_none(), "an over-determined model needs no warning");
        let (rg, rb) = (over_good.wells[0].mean_recon, over_bad.wells[0].mean_recon);

        // The sharpest statement of the finding, and it needs no endpoint error at all: same well,
        // same logs, same components, CORRECT endpoints throughout — the square solve reports
        // essentially zero incoherence and the over-determined one reports a real number. The
        // difference is not the model, it is whether anything was left over to check it with.
        let square_recon = good.wells[0].mean_recon;
        assert!(
            rg > square_recon + 0.3,
            "identical model and logs: square reports {square_recon}, over-determined reports {rg} — \
             the square figure is arithmetic, not fit quality"
        );
        // And only with those degrees of freedom does the endpoint error move the number.
        assert!(rb > rg * 1.5, "the endpoint error must show once RECON can see it: {rg} -> {rb}");
    }

    #[test]
    fn recovers_known_three_mineral_mix() {
        let (q, ill) = (lib_get("Quartz"), lib_get("Illite"));
        // Zone-less variant of water so it appears in unity and all tools.
        let mut wat = lib_get("Water Sxo");
        wat.zone = "".into();
        let comps = [&q, &ill, &wat];
        let truth = [0.55, 0.15, 0.30];
        let keys = ["RHOB", "NPHI", "DT", "GR"];
        let meas: Vec<f64> = keys
            .iter()
            .map(|k| comps.iter().zip(truth).map(|(c, v)| c.endpoints[&k.to_string()] * v).sum::<f64>())
            .collect();
        let sig = [0.03, 0.03, 5.0, 15.0];
        let (a, b) = weighted(&comps, &keys, &sig, &meas);
        let hi = vec![1.0; 3];
        let v = solve_bounded_lsq(&a, &b, Some(&unity_of(&comps)), &hi, 3).unwrap().v;
        for (got, want) in v.iter().zip(truth) {
            assert!((got - want).abs() < 0.02, "got {v:?}, want {truth:?}");
        }
    }

    #[test]
    fn unity_is_exact_and_bounds_hold() {
        let (q, ill) = (lib_get("Quartz"), lib_get("Illite"));
        let mut wat = lib_get("Water Sxo");
        wat.zone = "".into();
        let comps = [&q, &ill, &wat];
        let keys = ["RHOB", "NPHI", "DT", "GR"];
        let sig = [0.03, 0.03, 5.0, 15.0];
        let (a, b) = weighted(&comps, &keys, &sig, &[2.40, 0.20, 80.0, 60.0]);
        let hi = vec![1.0, 1.0, 0.25]; // cap water below its natural solution
        let v = solve_bounded_lsq(&a, &b, Some(&unity_of(&comps)), &hi, 3).unwrap().v;
        let sum: f64 = v.iter().sum();
        assert!((sum - 1.0).abs() < 1e-6, "unity violated: {sum}");
        assert!(v[2] <= 0.25 + 1e-9, "upper bound violated: {v:?}");
        assert!(v.iter().all(|&x| x >= -1e-9), "lower bound violated: {v:?}");
    }

    #[test]
    fn nonneg_holds_when_truth_is_a_boundary() {
        let (q, ill) = (lib_get("Quartz"), lib_get("Illite"));
        let mut wat = lib_get("Water Sxo");
        wat.zone = "".into();
        let comps = [&q, &ill, &wat];
        let truth = [0.75, 0.0, 0.25];
        let keys = ["RHOB", "NPHI", "DT", "GR"];
        let meas: Vec<f64> = keys
            .iter()
            .map(|k| comps.iter().zip(truth).map(|(c, v)| c.endpoints[&k.to_string()] * v).sum::<f64>())
            .collect();
        let sig = [0.03, 0.03, 5.0, 15.0];
        let (a, b) = weighted(&comps, &keys, &sig, &meas);
        let hi = vec![1.0; 3];
        let v = solve_bounded_lsq(&a, &b, Some(&unity_of(&comps)), &hi, 3).unwrap().v;
        assert!(v[1] >= -1e-9 && v[1] < 0.02, "illite should be ~0, got {}", v[1]);
        assert!((v[0] - 0.75).abs() < 0.02 && (v[2] - 0.25).abs() < 0.02, "got {v:?}");
    }

    #[test]
    fn xu_split_recovers_sw_and_sxo_from_conductivity() {
        // Shaly sand with invasion: quartz 0.55, illite 0.15, porosity 0.30.
        // U zone: Sw = 0.40 → water_sw 0.12, oil_sw 0.18.
        // X zone: Sxo = 0.80 → water_sxo 0.24, oil_sxo 0.06.
        let q = lib_get("Quartz");
        let ill = lib_get("Illite");
        let wx = lib_get("Water Sxo");
        let wu = lib_get("Water Sw");
        let ox = lib_get("Oil Sxo");
        let ou = lib_get("Oil Sw");
        let comps = [&q, &ill, &wx, &wu, &ox, &ou];
        let n = comps.len();
        let truth = [0.55, 0.15, 0.24, 0.12, 0.06, 0.18];

        let props = FluidProps {
            rw: 0.43,
            rw_temp_f: 77.0,
            rmf: 0.10,
            rmf_temp_f: 62.0,
            ftemp_f: 148.0,
            m: 2.0,
            n: 2.0,
            mud_type: "WATER".into(),
            rsh: 4.0,
            archie_a: 1.0,
            indonesia_k: 1.0,
            simandoux_c: 1.0,
            phit_sh: 0.1,
            ws_b: 0.0,
            salinity_w_ppm: None,
            salinity_mf_ppm: None,
            alpha_max: 5.0,
            cwb: None,
            cwb_temp_f: None,
        };
        let fc = fluid_calc(&props);
        let inv_w = 1.0 / fc.w;

        // Nuclear tools (X-zone fluids visible, U-zone fluids invisible).
        let keys = ["RHOB", "NPHI", "DT", "GR"];
        let sig = [0.0264, 0.014, 1.951, 6.0];
        let meas: Vec<f64> = keys
            .iter()
            .map(|k| {
                comps
                    .iter()
                    .zip(truth)
                    .map(|(c, v)| if c.zone == "U" { 0.0 } else { c.endpoints[&k.to_string()] * v })
                    .sum::<f64>()
            })
            .collect();
        let (mut a, mut b) = weighted(&comps, &keys, &sig, &meas);

        // CT row (U-zone water) and CXO row (X-zone water), dual-water linear transform.
        let ct_t = fc.cw.powf(inv_w) * truth[3]; // only water_sw conducts
        let cxo_t = fc.cmf.powf(inv_w) * truth[2];
        let wct = 1.0 / fc.u_ct;
        let wcxo = 1.0 / fc.u_cxo;
        let mut ct_row = vec![0.0; n];
        ct_row[3] = fc.cw.powf(inv_w) * wct;
        let mut cxo_row = vec![0.0; n];
        cxo_row[2] = fc.cmf.powf(inv_w) * wcxo;
        a.push(ct_row);
        b.push(ct_t * wct);
        a.push(cxo_row);
        b.push(cxo_t * wcxo);

        // POROSITY soft row: X fluids − U fluids = 0.
        let sw = 1.0 / SIGMA_CONSTRAINT;
        a.push(vec![0.0, 0.0, sw, -sw, sw, -sw]);
        b.push(0.0);

        let unity = unity_of(&comps); // X fluids excluded
        let hi = vec![1.0, 1.0, 0.5, 0.5, 0.5, 0.5];
        let v = solve_bounded_lsq(&a, &b, Some(&unity), &hi, n).unwrap().v;
        for (got, want) in v.iter().zip(truth) {
            assert!((got - want).abs() < 0.02, "got {v:?}, want {truth:?}");
        }
        let phie = v[3] + v[5];
        let sw_calc = v[3] / phie;
        let sxo_calc = v[2] / (v[2] + v[4]);
        assert!((sw_calc - 0.40).abs() < 0.05, "Sw {sw_calc}");
        assert!((sxo_calc - 0.80).abs() < 0.05, "Sxo {sxo_calc}");
    }

    #[test]
    fn bound_water_tracks_clay_volume() {
        // BNDWAT soft constraint: v_bw ≈ k·v_illite with k = 96·CEC·ρ/(T°C+298).
        let q = lib_get("Quartz");
        let ill = lib_get("Illite");
        let bw = lib_get("BoundWater");
        let mut wat = lib_get("Water Sxo");
        wat.zone = "".into();
        let comps = [&q, &ill, &bw, &wat];
        let n = comps.len();
        let t_c = (148.0 - 32.0) * 5.0 / 9.0;
        let k = bndwat_multiplier(ill.cec, ill.endpoints["RHOB"], t_c, 1.0);
        assert!((k - 0.184).abs() < 0.01, "reference multiplier: got {k}");

        let truth = [0.60, 0.20, k * 0.20, 1.0 - 0.60 - 0.20 - k * 0.20];
        let keys = ["RHOB", "NPHI", "DT", "GR"];
        let sig = [0.0264, 0.014, 1.951, 6.0];
        let meas: Vec<f64> = keys
            .iter()
            .map(|k2| comps.iter().zip(truth).map(|(c, v)| c.endpoints[&k2.to_string()] * v).sum::<f64>())
            .collect();
        let (mut a, mut b) = weighted(&comps, &keys, &sig, &meas);
        let sw = 1.0 / SIGMA_CONSTRAINT;
        a.push(vec![0.0, k * sw, -sw, 0.0]);
        b.push(0.0);
        let hi = vec![1.0, 1.0, 0.5, 0.5];
        let v = solve_bounded_lsq(&a, &b, Some(&unity_of(&comps)), &hi, n).unwrap().v;
        assert!((v[2] - k * v[1]).abs() < 0.02, "bound water should track clay: {v:?}");
        for (got, want) in v.iter().zip(truth) {
            assert!((got - want).abs() < 0.03, "got {v:?}, want {truth:?}");
        }
    }

    #[test]
    fn wet_clay_porosity_bound_water_tie() {
        // Wet-Clay-Porosity source: k = φ_clay/(1−φ_clay). (1) It equals the CEC route with the
        // equivalent cec_equiv (same physics, different driver — matches dry_clay_calc's inversion);
        // (2) it drives the same bounded solve so v_bw tracks the clay volume.
        let ill = lib_get("Illite");
        let phi = ill.wet_clay_porosity; // Techlog WCLP = 0.104
        assert!((phi - 0.104).abs() < 1e-9, "Illite WCLP default");
        let rho = ill.endpoints["RHOB"]; // dry illite = 2.78
        let (t_c, alpha) = (25.0, 1.0);
        let k = phi / (1.0 - phi);
        assert!((k - 0.104 / 0.896).abs() < 1e-12);
        // cec_equiv makes bndwat_multiplier reproduce k exactly (the dry_clay_calc bridge).
        let cec_equiv = k * (t_c + 298.0) / (alpha * 96.0 * rho);
        assert!((bndwat_multiplier(cec_equiv, rho, t_c, alpha) - k).abs() < 1e-12);

        // Same bounded solve as bound_water_tracks_clay_volume, but with the WCP multiplier.
        let q = lib_get("Quartz");
        let bw = lib_get("BoundWater");
        let mut wat = lib_get("Water Sxo");
        wat.zone = "".into();
        let comps = [&q, &ill, &bw, &wat];
        let n = comps.len();
        let truth = [0.60, 0.20, k * 0.20, 1.0 - 0.60 - 0.20 - k * 0.20];
        let keys = ["RHOB", "NPHI", "DT", "GR"];
        let sig = [0.0264, 0.014, 1.951, 6.0];
        let meas: Vec<f64> = keys
            .iter()
            .map(|k2| comps.iter().zip(truth).map(|(c, v)| c.endpoints[&k2.to_string()] * v).sum::<f64>())
            .collect();
        let (mut a, mut b) = weighted(&comps, &keys, &sig, &meas);
        let sw = 1.0 / SIGMA_CONSTRAINT;
        a.push(vec![0.0, k * sw, -sw, 0.0]);
        b.push(0.0);
        let hi = vec![1.0, 1.0, 0.5, 0.5];
        let v = solve_bounded_lsq(&a, &b, Some(&unity_of(&comps)), &hi, n).unwrap().v;
        assert!((v[2] - k * v[1]).abs() < 0.02, "WCP bound water should track clay: {v:?}");
    }

    #[test]
    fn wcp_degenerate_smectite_falls_back_to_cec() {
        // Techlog carries smectite WCLP = 1.0 as a *post-solve* placeholder (it floors 1−φ at 1e-4
        // for wet-clay-volume output, never as an inversion constraint). Fed naively into the BNDWAT
        // *solver* row as φ/(1−φ) with a 0.95 clamp it yields k ≈ 19 — ~100× any real clay — which
        // swamps the constraint and forces absurd bound water. The WCP route must instead defer to the
        // CEC-calibrated multiplier for such a degenerate φ, so switching porosity source doesn't
        // 30× the smectite bound water. Exercises the real k-selection (`bound_water_multiplier`).
        let (t_c, alpha) = (100.0, 1.0);
        let smec = lib_get("Montmorillonite");
        assert!((smec.wet_clay_porosity - 1.0).abs() < 1e-9, "Techlog smectite WCLP placeholder");
        let rho = smec.endpoints["RHOB"];

        let cec_k = bound_water_multiplier(PorositySource::Cec, smec.cec, smec.wet_clay_porosity, rho, t_c, alpha);
        let wcp_k = bound_water_multiplier(PorositySource::WetClayPorosity, smec.cec, smec.wet_clay_porosity, rho, t_c, alpha);
        // The two sources AGREE for the degenerate clay, and the result is physical (well under 1).
        assert!((wcp_k - cec_k).abs() < 1e-12, "degenerate WCP φ must fall back to CEC: wcp={wcp_k} cec={cec_k}");
        assert!(wcp_k > 0.4 && wcp_k < 0.9, "smectite bound-water multiplier stays physical: {wcp_k}");
        // Guard: the naive 0.95-clamp path this replaces really was catastrophic.
        let naive_phi = smec.wet_clay_porosity.clamp(0.0, 0.95);
        assert!(naive_phi / (1.0 - naive_phi) > 18.0, "sanity: old clamp gave ~19");

        // A real clay (φ = 0.104 < ceiling) still uses the geometric route, unchanged.
        let ill = lib_get("Illite");
        let k_ill = bound_water_multiplier(PorositySource::WetClayPorosity, ill.cec, ill.wet_clay_porosity, ill.endpoints["RHOB"], t_c, alpha);
        assert!((k_ill - 0.104 / 0.896).abs() < 1e-12, "real-clay WCP stays geometric: {k_ill}");
    }

    #[test]
    fn request_defaults_keep_every_constraint_on() {
        // Backward-compat contract: a request JSON WITHOUT the new constraint block must default every
        // constraint ON, σ to the reviewed 0.01, and the porosity source to CEC — so an older frontend
        // (and every reviewed number) solves exactly as before. This guards the "absent = unchanged"
        // invariant the whole increment rests on.
        let req: SandiminRequest =
            serde_json::from_str(r#"{"components":[],"tools":[],"apply_well_ids":[],"custody":{"actor":{"kind":"HUMAN","identity":"automated-test-fixture"},"source_note":"test fixture values declared in the owning test"}}"#,
        ).unwrap();
        assert!(req.unity, "UNITY defaults on");
        assert!(req.enforce_porosity, "POROSITY defaults on");
        assert!(req.enforce_bndwat, "BNDWAT defaults on");
        assert!(req.enforce_water_mud, "WATER MUD defaults on");
        assert!((req.sigma_constraint - 0.01).abs() < 1e-12, "σ defaults to 0.01: {}", req.sigma_constraint);
        assert_eq!(req.porosity_source, PorositySource::Cec);
        // A stray non-positive σ must not blow up the row weight; the solver falls back to the default.
        let bad: SandiminRequest =
            serde_json::from_str(r#"{"components":[],"tools":[],"apply_well_ids":[],"sigma_constraint":0,"custody":{"actor":{"kind":"HUMAN","identity":"automated-test-fixture"},"source_note":"test fixture values declared in the owning test"}}"#,
        ).unwrap();
        let sigma = if bad.sigma_constraint > 0.0 { bad.sigma_constraint } else { SIGMA_CONSTRAINT };
        assert!((sigma - SIGMA_CONSTRAINT).abs() < 1e-12, "non-positive σ falls back to default");
    }

    #[test]
    fn fluid_calc_matches_reference() {
        // reference default-model example: Rw 0.43 @ 77F, Rmf 0.10 @ 62F, FT 148F, m=n=2.
        let props = FluidProps {
            rw: 0.43,
            rw_temp_f: 77.0,
            rmf: 0.10,
            rmf_temp_f: 62.0,
            ftemp_f: 148.0,
            m: 2.0,
            n: 2.0,
            mud_type: "WATER".into(),
            rsh: 4.0,
            archie_a: 1.0,
            indonesia_k: 1.0,
            simandoux_c: 1.0,
            phit_sh: 0.1,
            ws_b: 0.0,
            salinity_w_ppm: None,
            salinity_mf_ppm: None,
            alpha_max: 5.0,
            cwb: None,
            cwb_temp_f: None,
        };
        let fc = fluid_calc(&props);
        assert!((fc.w - 2.0).abs() < 1e-9);
        // The reference shows U FreeW CT response 4.298 mho/m and salinity ~13,048 ppm.
        assert!((fc.cw - 4.3).abs() < 0.2, "Cw {}", fc.cw);
        assert!((fc.salinity_w_ppm - 13_048.0).abs() < 800.0, "S {}", fc.salinity_w_ppm);
        assert!(fc.cmf > fc.cw, "filtrate is saltier here: Cmf {} Cw {}", fc.cmf, fc.cw);
        assert!(fc.u_ct > 0.0 && fc.u_cxo > 0.0);
    }

    /// A FluidProps at the reference example's Rw/Rmf, with the two DEC-095 knobs left at
    /// "derive it" and the shipped ceiling.
    fn dec095_props() -> FluidProps {
        FluidProps {
            rw: 0.43,
            rw_temp_f: 77.0,
            rmf: 0.10,
            rmf_temp_f: 62.0,
            ftemp_f: 148.0,
            m: 2.0,
            n: 2.0,
            mud_type: "WATER".into(),
            rsh: 4.0,
            archie_a: 1.0,
            indonesia_k: 1.0,
            simandoux_c: 1.0,
            phit_sh: 0.1,
            ws_b: 0.0,
            salinity_w_ppm: None,
            salinity_mf_ppm: None,
            alpha_max: 5.0,
            cwb: None,
            cwb_temp_f: None,
        }
    }

    /// DEC-095, Jauhar 2026-08-22: "salinity input from user". The fallback back-calculates
    /// salinity from Rw with the Bateman-Konen inverse, which ASSUMES the dissolved solids are
    /// pure NaCl; a water analysis does not have to be. Pinned from BOTH sides - an
    /// implementation that ignored the entry would pass the derive half, and one that
    /// required an entry would pass the measured half.
    #[test]
    fn a_measured_salinity_outranks_the_one_back_calculated_from_rw() {
        let derived = fluid_calc(&dec095_props());
        // Rw 0.43 @ 77 F back-calculates to about 13,000 ppm - the reference example's own number.
        assert!(
            (derived.salinity_w_ppm - 13_043.0).abs() < 300.0,
            "the fallback must still be the Bateman-Konen inverse: {}",
            derived.salinity_w_ppm,
        );
        let expect_derived = (20_455.0f64 / derived.salinity_w_ppm).sqrt();
        assert!((derived.alpha_u - expect_derived).abs() < 1e-9, "alpha follows it: {}", derived.alpha_u);

        // A water analysis says 5,000 ppm. Not near the ceiling, so this isolates the salinity path.
        let mut measured = dec095_props();
        measured.salinity_w_ppm = Some(5_000.0);
        let fc = fluid_calc(&measured);
        assert!((fc.salinity_w_ppm - 5_000.0).abs() < 1e-9, "the measurement wins: {}", fc.salinity_w_ppm);
        let expect_measured = (20_455.0f64 / 5_000.0).sqrt();
        assert!(
            (fc.alpha_u - expect_measured).abs() < 1e-9,
            "and alpha follows the MEASURED salinity, not Rw: {} vs {}",
            fc.alpha_u,
            expect_measured,
        );
        assert!(fc.alpha_u > derived.alpha_u, "fresher water expands the diffuse layer further");
        // Rmf was left blank, so the filtrate side is untouched by the formation-water entry.
        assert!((fc.salinity_mf_ppm - derived.salinity_mf_ppm).abs() < 1e-9);
        // Zero is not a measurement - it is an empty box that reached the backend as a number.
        let mut zeroed = dec095_props();
        zeroed.salinity_w_ppm = Some(0.0);
        assert!(
            (fluid_calc(&zeroed).salinity_w_ppm - derived.salinity_w_ppm).abs() < 1e-9,
            "a non-positive entry falls back rather than dividing by it",
        );
    }

    /// AUDIT-2026-08-20 finding 34 / DEC-095, Jauhar 2026-08-22: "yes please make it a parameter
    /// and speak". `docs/multimin_ref_spec.md:60` writes alpha with NO ceiling, so the 5.0 that
    /// was buried in `.min(5.0)` was a departure from the spec that nothing declared and nothing
    /// reported. It is now a parameter and a run that reaches it says so. Pinned from BOTH sides:
    /// a ceiling that ignored the parameter would pass the binds half, and one that never bound
    /// would pass the raised half.
    #[test]
    fn the_diffuse_layer_ceiling_is_declared_and_a_run_that_reaches_it_says_so() {
        // The shipped default reproduces the literal it replaced, so no existing project moved.
        let json = serde_json::json!({
            "rw": 0.43, "rw_temp_f": 77.0, "rmf": 0.10, "rmf_temp_f": 62.0,
            "ftemp_f": 148.0, "m": 2.0, "n": 2.0, "archie_a": 1.0,
        });
        let defaulted: FluidProps = serde_json::from_value(json).expect("the optional knobs default");
        assert!((defaulted.alpha_max - 5.0).abs() < 1e-9, "shipped ceiling: {}", defaulted.alpha_max);
        assert!(defaulted.salinity_w_ppm.is_none() && defaulted.salinity_mf_ppm.is_none());

        // 500 ppm NaCl - fresh water, the regime the expansion exists for. Uncapped alpha is 6.40.
        let mut fresh = dec095_props();
        fresh.salinity_w_ppm = Some(500.0);
        fresh.salinity_mf_ppm = Some(500.0);
        let held = fluid_calc(&fresh);
        let raw = (20_455.0f64 / 500.0).sqrt();
        assert!((held.alpha_uncapped_u - raw).abs() < 1e-9, "the unheld value is reported: {}", held.alpha_uncapped_u);
        assert!((held.alpha_u - 5.0).abs() < 1e-9, "the ceiling holds it: {}", held.alpha_u);
        let note = alpha_ceiling_note(&held, fresh.alpha_max).expect("a run that reaches the ceiling says so");
        assert!(note.contains("ALPHA_MAX 5.00") && note.contains("6.40"), "the note names both: {note}");

        // Raised past the unheld value, the spec's own uncapped form is what runs, and nothing is said.
        let mut open = fresh.clone();
        open.alpha_max = 10.0;
        let free = fluid_calc(&open);
        assert!((free.alpha_u - raw).abs() < 1e-9, "the parameter is what decides: {}", free.alpha_u);
        assert!(
            alpha_ceiling_note(&free, open.alpha_max).is_none(),
            "a ceiling that did not bind must say nothing - a note on every run is not a message",
        );

        // Saline water never reaches the ceiling and is unaffected either way.
        let saline = fluid_calc(&dec095_props());
        assert!((saline.alpha_u - saline.alpha_uncapped_u).abs() < 1e-9);
        assert!(alpha_ceiling_note(&saline, 5.0).is_none());
    }

    #[test]
    fn library_has_expected_shape() {
        let lib = sandimin_library();
        assert_eq!(lib.len(), 28, "the 27 of the IP mineral dropdown, and the special fluid");
        for c in &lib {
            for k in TOOL_KEYS {
                assert!(c.endpoints.contains_key(k), "{} missing {k}", c.name);
            }
        }
        assert_eq!(lib.iter().filter(|c| c.kind == "clay").count(), 6);
        assert_eq!(lib.iter().filter(|c| c.kind == "fluid").count(), 8);
        // The special fluid ships with no response at all: every slot is empty and says so.
        let special = lib.iter().find(|c| c.name == "Special Sxo").unwrap();
        assert_eq!((special.zone.as_str(), special.fluid_type.as_str()), ("X", "special"));
        assert!(TOOL_KEYS.iter().all(|k| special.endpoints[*k] == 0.0), "no response is shipped for it");
        assert!(special.endpoint_sources["RHOB"].starts_with("No default"), "{}", special.endpoint_sources["RHOB"]);
        assert!(lib.iter().all(|c| c.min_vol == 0.0), "no component ships with a minimum volume");
        let ill = lib.iter().find(|c| c.name == "Illite").unwrap();
        assert!((ill.cec - 0.25).abs() < 1e-9);
        assert!((ill.wet_clay_porosity - 0.104).abs() < 1e-9, "Illite Techlog WCLP");
        // Smectite carries Techlog's WCLP = 1.0 placeholder verbatim; the WCP-source k-selection
        // treats φ ≥ WCP_PHYSICAL_CEILING as degenerate and falls back to CEC (see
        // wcp_degenerate_smectite_falls_back_to_cec). Real clays stay well under the ceiling.
        let smec = lib.iter().find(|c| c.name == "Montmorillonite").unwrap();
        assert!((smec.wet_clay_porosity - 1.0).abs() < 1e-9, "Techlog smectite WCLP placeholder");
        assert!(
            lib.iter().filter(|c| c.kind == "clay" && c.name != "Montmorillonite").all(|c| c.wet_clay_porosity < WCP_PHYSICAL_CEILING),
            "every non-smectite clay's WCLP is a physical geometric porosity"
        );
        let wsxo = lib.iter().find(|c| c.name == "Water Sxo").unwrap();
        assert_eq!(wsxo.zone, "X");
        assert!((wsxo.max_vol - 0.5).abs() < 1e-9);
        // Minerals carry no wet-clay porosity; every clay has one.
        assert!(lib.iter().filter(|c| c.kind == "mineral").all(|c| c.wet_clay_porosity == 0.0));
        assert!(lib.iter().filter(|c| c.kind == "clay").all(|c| c.wet_clay_porosity > 0.0));
    }

    #[test]
    fn pef_converts_to_u_before_mixing() {
        // U mixes volumetrically; PEF does not. Use a pyritic sand — pyrite's high ρe
        // makes the two paths diverge sharply (a quartz/calcite pair nearly coincides
        // because their ρe are almost equal). The true U is the volume average, and the
        // PEF a tool would read is U/ρe. Converting that PEF back through rho_e must
        // recover U, while linearly mixing the raw PEF endpoints gives a wrong answer.
        let (q, py) = (lib_get("Quartz"), lib_get("Pyrite"));
        let (vq, vp) = (0.85, 0.15);
        let u_true = vq * q.endpoints["U"] + vp * py.endpoints["U"];
        let rhob = vq * q.endpoints["RHOB"] + vp * py.endpoints["RHOB"];
        let pef_read = u_true / rho_e(rhob);

        let u_back = pef_to_u(pef_read, rhob).unwrap();
        assert!((u_back - u_true).abs() < 1e-9, "U round-trip: {u_back} vs {u_true}");

        let pef_linear = vq * q.endpoints["PEF"] + vp * py.endpoints["PEF"];
        assert!(
            (pef_linear - pef_read).abs() > 0.5,
            "raw-PEF volumetric mixing ({pef_linear:.3}) must differ from the U path ({pef_read:.3})"
        );
        assert!(pef_to_u(5.0, -1.0).is_none(), "non-physical RHOB rejected");
        assert!(pef_to_u(f64::NAN, 2.5).is_none(), "non-finite PEF rejected");
    }

    #[test]
    fn rejects_underdetermined_request() {
        // 4 components under hard unity need at least n−1 = 3 independent tool logs; offering
        // only 2 leaves the system under-determined (a whole subspace of vertex solutions).
        // The solver must refuse the run up front rather than emit arbitrary volumes. The
        // gate fires on request shape alone, before any DB access, so an empty db is fine.
        let q = lib_get("Quartz");
        let ill = lib_get("Illite");
        let cal = lib_get("Calcite");
        let mut wat = lib_get("Water Sxo");
        wat.zone = String::new();
        let req = SandiminRequest {
            input_set: None,
            output_set: None,
            custody: crate::workflow::test_run_custody(),
            components: vec![q, ill, cal, wat],
            tools: vec![
                ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.03 },
                ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.03 },
            ],
            apply_well_ids: vec!["dummy-well".into()],
            output_prefix: "MM".into(),
            unity: true,
            fluid: None,
            ftemp_curve: None,
            recon_qc: false,
            normalized: false,
            sw_model: SwModel::LinearDw,
            porosity_source: PorositySource::Cec,
            enforce_porosity: true,
            enforce_bndwat: true,
            enforce_water_mud: true,
            sigma_constraint: 0.01,
            zone: None,
            fluid_responses: None,
            neutron_excavation: false,
        };
        let conn = Mutex::new(Connection::open_in_memory().unwrap());
        let res = run_sandimin(&conn, &req, None);
        let err = res.error.as_deref().unwrap_or("");
        assert!(
            err.contains("need at least"),
            "expected an under-determination refusal, got {:?}",
            res.error
        );
        assert!(res.wells.is_empty(), "no wells should be processed on a refused request");
    }

    #[test]
    fn rejects_all_zero_conductivity_row() {
        // CT reads U-zone (deep) water, but the model's only water is X-zone (Water Sxo), so
        // the CT response row is all zero — a bogus 0 = Ct^(1/w) equation. The whole-model
        // no-water guard passes (X water exists), so this per-zone case must be caught here.
        let q = lib_get("Quartz");
        let ill = lib_get("Illite");
        let wx = lib_get("Water Sxo"); // zone X only — nothing in the U (deep) zone
        let props = FluidProps {
            rw: 0.3,
            rw_temp_f: 77.0,
            rmf: 0.1,
            rmf_temp_f: 62.0,
            ftemp_f: 148.0,
            m: 2.0,
            n: 2.0,
            mud_type: "WATER".into(),
            rsh: 4.0,
            archie_a: 1.0,
            indonesia_k: 1.0,
            simandoux_c: 1.0,
            phit_sh: 0.1,
            ws_b: 0.0,
            salinity_w_ppm: None,
            salinity_mf_ppm: None,
            alpha_max: 5.0,
            cwb: None,
            cwb_temp_f: None,
        };
        let req = SandiminRequest {
            input_set: None,
            output_set: None,
            custody: crate::workflow::test_run_custody(),
            components: vec![q, ill, wx],
            tools: vec![
                ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.03 },
                ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.03 },
                ToolSpec { key: "CT".into(), curve: "RT".into(), sigma: 0.0 },
            ],
            apply_well_ids: vec!["dummy-well".into()],
            output_prefix: "MM".into(),
            unity: true,
            fluid: Some(props),
            ftemp_curve: None,
            recon_qc: false,
            normalized: false,
            sw_model: SwModel::LinearDw,
            porosity_source: PorositySource::Cec,
            enforce_porosity: true,
            enforce_bndwat: true,
            enforce_water_mud: true,
            sigma_constraint: 0.01,
            zone: None,
            fluid_responses: None,
            neutron_excavation: false,
        };
        let conn = Mutex::new(Connection::open_in_memory().unwrap());
        let res = run_sandimin(&conn, &req, None);
        let err = res.error.as_deref().unwrap_or("");
        assert!(
            err.contains("all zero"),
            "expected an all-zero conductivity-row refusal, got {:?}",
            res.error
        );
    }

    /// End-to-end smoke test for both reference fixes, driven through the actual DB path
    /// (fetch_curve_frame → run_sandimin with a PEF tool → write; and run_module vsh_dn
    /// with GR). #[ignore] so the normal suite never touches it. If SANDIBUMI_E2E_DB
    /// points at a project.duckdb copy with a RHOB+NPHI+GR well, it runs on that REAL
    /// field data; otherwise it seeds a synthetic well through the real schema + write
    /// path so the new run_sandimin PEF branch and vsh_dn output are still exercised
    /// against DB-resident curves. Run with:
    ///   [SANDIBUMI_E2E_DB=<copy.duckdb>] cargo test --lib -- \
    ///       --ignored --nocapture e2e_pef_and_vsh_on_real_well
    #[test]
    #[ignore]
    fn e2e_pef_and_vsh_on_real_well() {
        // Best RHOB+NPHI+GR well in a DB, preferring one that also has PEF.
        fn pick_well(db: &Mutex<Connection>, wells: &[crate::db::WellSummary]) -> Option<(String, [usize; 5])> {
            let need: Vec<String> =
                ["RHOB", "NPHI", "DT", "GR", "PEF"].iter().map(|s| s.to_string()).collect();
            let cnt = |cols: &HashMap<String, Vec<f32>>, k: &str| {
                cols.get(k).map(|v| v.iter().filter(|x| x.is_finite()).count()).unwrap_or(0)
            };
            let mut best: Option<(String, [usize; 5], usize)> = None;
            for w in wells {
                let cols = match {
                    let c = db.lock().unwrap();
                    fetch_curve_frame(&c, &w.well_id, &need)
                } {
                    Ok((_d, cols)) => cols,
                    Err(_) => continue,
                };
                let cov = [cnt(&cols, "RHOB"), cnt(&cols, "NPHI"), cnt(&cols, "DT"), cnt(&cols, "GR"), cnt(&cols, "PEF")];
                if cov[0] == 0 || cov[1] == 0 || cov[3] == 0 {
                    continue;
                }
                let score = cov[0] + cov[1] + cov[3] + if cov[4] > 0 { 10_000_000 } else { 0 };
                if best.as_ref().map(|b| score > b.2).unwrap_or(true) {
                    best = Some((w.well_id.clone(), cov, score));
                }
            }
            best.map(|(id, cov, _)| (id, cov))
        }

        // Seed a synthetic well by forward-modeling a quartz/illite/water mix with the
        // library's own endpoints, so run_sandimin should recover it near-exactly and the
        // PEF curve (stored as U/ρe, the tool reading) round-trips through the PEF→U path.
        fn build_synthetic() -> (Mutex<Connection>, String, bool) {
            let conn = Connection::open_in_memory().expect("in-memory db");
            crate::db::create_schema(&conn).expect("schema");
            let wid = "11111111-1111-1111-1111-111111111111";
            conn.execute_batch(&format!(
                "INSERT INTO wells (well_id, well_name, field_name) VALUES ('{wid}','SYNTH-1','E2E');"
            ))
            .expect("insert well");
            let lib = sandimin_library();
            let ep = |nm: &str, k: &str| lib.iter().find(|c| c.name == nm).unwrap().endpoints[k];
            let (n, top, step) = (300usize, 2000.0f64, 0.5f64);
            // fetch_curve_frame reads gr/res_deep/nphi/rhob as NON-optional f32, so
            // res_deep must be non-null (every real well has resistivity); give it a constant.
            let mut sc = String::from("INSERT INTO standard_curves (well_id, depth, gr, res_deep, nphi, rhob, dt) VALUES ");
            let mut pf = String::from("INSERT INTO computed_curves (well_id, depth, curve_name, value) VALUES ");
            for i in 0..n {
                let depth = top + i as f64 * step;
                let t = i as f64 / (n - 1) as f64;
                // Smoothly varying, in-bounds mix (water ≤ 0.35, illite ≤ 0.5).
                let vi = 0.05 + 0.40 * (t * 9.42).sin().powi(2);
                let vw = 0.05 + 0.25 * ((t * 6.28).cos() * 0.5 + 0.5);
                let vq = (1.0 - vi - vw).max(0.0);
                let s = vq + vi + vw;
                let (vq, vi, vw) = (vq / s, vi / s, vw / s);
                let mix = |k: &str| vq * ep("Quartz", k) + vi * ep("Illite", k) + vw * ep("Water Sxo", k);
                let (gr, nphi, rhob, dt, u) = (mix("GR"), mix("NPHI"), mix("RHOB"), mix("DT"), mix("U"));
                let pef = u / rho_e(rhob);
                sc += &format!("('{wid}',{depth},{gr},2.0,{nphi},{rhob},{dt}),");
                pf += &format!("('{wid}',{depth},'PEF',{pef}),");
            }
            sc.pop();
            sc.push(';');
            pf.pop();
            pf.push(';');
            conn.execute_batch(&sc).expect("insert standard_curves");
            conn.execute_batch(&pf).expect("insert PEF");
            (Mutex::new(conn), wid.to_string(), true)
        }

        let mut synthetic = false;
        let picked = std::env::var("SANDIBUMI_E2E_DB").ok().and_then(|path| match Connection::open(&path) {
            Ok(conn) => {
                let db = Mutex::new(conn);
                let wells = { let c = db.lock().unwrap(); crate::db::list_wells(&c).unwrap_or_default() };
                match pick_well(&db, &wells) {
                    Some((wid, cov)) => {
                        eprintln!("using REAL db {path}: {} wells; well {wid} cov RHOB/NPHI/DT/GR/PEF = {cov:?}", wells.len());
                        Some((db, wid, cov[4] > 0))
                    }
                    None => {
                        eprintln!("real db {path} opened but has no RHOB+NPHI+GR well — using synthetic");
                        None
                    }
                }
            }
            Err(e) => {
                eprintln!("could not open SANDIBUMI_E2E_DB ({e}) — using synthetic");
                None
            }
        });
        let (db, well_id, has_pef) = picked.unwrap_or_else(|| {
            synthetic = true;
            let s = build_synthetic();
            eprintln!("using SYNTHETIC forward-modeled well {} (300 samples, quartz/illite/water)", s.1);
            s
        });

        {
            let c = db.lock().unwrap();
            let raw: i64 = c
                .query_row("SELECT count(*) FROM standard_curves WHERE well_id = ?1", duckdb::params![well_id], |r| r.get(0))
                .unwrap_or(-1);
            let (nd, nr, np) = fetch_curve_frame(&c, &well_id, &["RHOB".into(), "PEF".into()])
                .map(|(d, cols)| {
                    let fin = |k: &str| cols.get(k).map(|v| v.iter().filter(|x| x.is_finite()).count()).unwrap_or(0);
                    (d.len(), fin("RHOB"), fin("PEF"))
                })
                .unwrap_or((999_999, 0, 0));
            eprintln!("debug: standard_curves rows={raw}; fetch depths={nd} finiteRHOB={nr} finitePEF={np}");
        }

        // ---- Fix 1: multimin with a PEF tool (converted to U per sample) ----
        let lib = sandimin_library();
        let get = |nm: &str| lib.iter().find(|c| c.name == nm).cloned().unwrap();
        let q = get("Quartz");
        let ill = get("Illite");
        let mut wat = get("Water Sxo");
        wat.zone = String::new(); // shared water: enters unity + seen by all tools
        let comps = vec![q, ill, wat];

        let base_tools = || {
            vec![
                ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.0264 },
                ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.014 },
                ToolSpec { key: "DT".into(), curve: "DT".into(), sigma: 1.951 },
                ToolSpec { key: "GR".into(), curve: "GR".into(), sigma: 6.0 },
            ]
        };
        let run = |prefix: &str, with_pef: bool| -> SandiminWellResult {
            let mut tools = base_tools();
            if with_pef {
                tools.push(ToolSpec { key: "PEF".into(), curve: "PEF".into(), sigma: 0.3 });
            }
            let req = SandiminRequest {
                input_set: None,
                output_set: None,
                custody: crate::workflow::test_run_custody(),
                components: comps.clone(),
                tools,
                apply_well_ids: vec![well_id.clone()],
                output_prefix: prefix.into(),
                unity: true,
                fluid: None,
                ftemp_curve: None,
                recon_qc: false,
                normalized: false,
                sw_model: SwModel::LinearDw,
                porosity_source: PorositySource::Cec,
                enforce_porosity: true,
                enforce_bndwat: true,
                enforce_water_mud: true,
                sigma_constraint: 0.01,
                zone: None,
                fluid_responses: None,
                neutron_excavation: false,
            };
            let res = run_sandimin(&db, &req, None);
            assert!(res.error.is_none(), "run_sandimin error: {:?}", res.error);
            res.wells.into_iter().next().unwrap()
        };

        let no_pef = run("MMNOPEF", false);
        eprintln!(
            "multimin (no PEF): solved={} mean_recon={:.4} err={:?}",
            no_pef.rows_solved, no_pef.mean_recon, no_pef.error
        );
        assert!(no_pef.rows_solved > 0, "no samples solved without PEF");

        if has_pef {
            let with_pef = run("MMPEF", true);
            eprintln!(
                "multimin (+PEF→U): solved={} mean_recon={:.4}",
                with_pef.rows_solved, with_pef.mean_recon
            );
            assert!(with_pef.rows_solved > 0, "PEF run solved no samples");
            assert!(with_pef.mean_recon.is_finite(), "PEF run recon not finite");
            if synthetic {
                // PEF was stored as U_true/ρe; the PEF→U path must reconstruct U_true,
                // so the converted row fits the true volumes and RECON stays ~0. A wrong
                // (raw-PEF) mix would leave this row inconsistent and inflate RECON.
                assert!(
                    with_pef.mean_recon < 0.05,
                    "synthetic PEF→U row should fit near-perfectly; recon={}",
                    with_pef.mean_recon
                );
            }
            // Hard-unity guarantees Σvol=1; verify on the written curves.
            let cols = {
                let c = db.lock().unwrap();
                fetch_curve_frame(
                    &c,
                    &well_id,
                    &["VOL_QUARTZ".into(), "VOL_ILLITE".into(), "VOL_WATER_SXO".into()],
                )
                .unwrap()
                .1
            };
            let (mut n_ok, mut sum_err_max) = (0usize, 0.0f32);
            for i in 0..cols["VOL_QUARTZ"].len() {
                let s = cols["VOL_QUARTZ"][i] + cols["VOL_ILLITE"][i] + cols["VOL_WATER_SXO"][i];
                if s.is_finite() {
                    n_ok += 1;
                    sum_err_max = sum_err_max.max((s - 1.0).abs());
                }
            }
            eprintln!("  VOL rows summing to 1: {n_ok}, max |Σvol−1| = {sum_err_max:.2e}");
            assert!(n_ok > 0 && sum_err_max < 1e-3, "unity violated on written VOL curves");
        }

        // ---- Fix 2: vsh_dn clay-type guard on real GR ----
        let (depth, cols) = {
            let c = db.lock().unwrap();
            fetch_curve_frame(&c, &well_id, &["RHOB".into(), "NPHI".into(), "GR".into()]).unwrap()
        };
        let nsamp = depth.len();
        let logs: HashMap<String, Vec<f32>> = ["RHOB", "NPHI", "GR"]
            .iter()
            .map(|k| (k.to_string(), cols[*k].clone()))
            .collect();
        let params: HashMap<String, Vec<f64>> = [
            ("RHO_MA", 2.645),
            ("RHO_SH", 2.5),
            ("RHO_FL", 1.0),
            ("NPHI_MA", -0.02),
            ("NPHI_SH", 0.35),
            ("NPHI_FL", 1.0),
            ("GR_MA", 15.0),
            ("GR_SH", 120.0),
            ("FLAG_TOL", 0.25),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), vec![*v; nsamp]))
        .collect();
        let ctx = crate::modules::ModuleContext {
            n: nsamp,
            logs,
            params,
            opts: HashMap::new(),
            depth_unit: Default::default(),
        };
        let out = crate::modules::run_module("vsh_dn", &ctx).expect("vsh_dn run");
        let flag = &out["VSH_DN_FLAG"];
        let vsh = &out["VSH"];
        let (mut n_flag, mut n_eval, mut vsh_min, mut vsh_max) = (0usize, 0usize, f32::MAX, f32::MIN);
        for i in 0..nsamp {
            if flag[i].is_finite() {
                n_eval += 1;
                if flag[i] == 1.0 {
                    n_flag += 1;
                }
                vsh_min = vsh_min.min(vsh[i]);
                vsh_max = vsh_max.max(vsh[i]);
            }
        }
        eprintln!(
            "vsh_dn: evaluated={n_eval} flagged={n_flag} ({:.1}%), VSH∈[{vsh_min:.3},{vsh_max:.3}]",
            100.0 * n_flag as f32 / n_eval.max(1) as f32
        );
        assert!(n_eval > 0, "vsh_dn produced no evaluated samples");
        assert!(vsh_min >= 0.0 && vsh_max <= 1.0, "limited VSH out of [0,1]");
    }

    #[test]
    fn dry_clay_matches_the_kkt_example() {
        // Multimin Parameters.xlsx, KK-1 Post Main: dry clay 2.70, wet 2.18333,
        // wet NPHI 0.489583, wet GR 110 -> phi_clay 0.3039, NPHI 0.2667, GR 158.0.
        let dc = dry_clay_calc(&WetClayInput {
            rhob_wet: 2.18333,
            nphi_wet: 0.489583,
            gr_wet: 110.0,
            dt_wet: None,
            rho_dry: 2.70,
            fluid: None,
        })
        .unwrap();
        assert!((dc.phi_clay - 0.303922).abs() < 1e-5, "phi_clay {}", dc.phi_clay);
        assert!((dc.nphi_dry - 0.2667).abs() < 3e-4, "nphi_dry {}", dc.nphi_dry);
        assert!((dc.gr_dry - 158.0).abs() < 0.1, "gr_dry {}", dc.gr_dry);
        assert_eq!(dc.rhob_dry, 2.70);
        assert!(dc.dt_dry.is_none(), "no wet DT picked -> no dry DT");
        assert!((dc.cbw_ratio - dc.phi_clay / (1.0 - dc.phi_clay)).abs() < 1e-12);
    }

    #[test]
    fn dry_clay_cec_reproduces_the_bndwat_tie() {
        // The equivalent CEC must make the solver's BNDWAT multiplier equal the
        // phi_clay ratio at the SAME fluid conditions (T and alpha_u), and the DT
        // conversion must follow the 189 us/ft water line.
        let fluid = FluidProps {
            rw: 0.305,
            rw_temp_f: 77.0,
            rmf: 0.10,
            rmf_temp_f: 62.0,
            ftemp_f: 148.0,
            m: 1.86,
            n: 1.78,
            mud_type: "WATER".into(),
            rsh: 4.0,
            archie_a: 1.0,
            indonesia_k: 1.0,
            simandoux_c: 1.0,
            phit_sh: 0.1,
            ws_b: 0.0,
            salinity_w_ppm: None,
            salinity_mf_ppm: None,
            alpha_max: 5.0,
            cwb: None,
            cwb_temp_f: None,
        };
        let dc = dry_clay_calc(&WetClayInput {
            rhob_wet: 2.18333,
            nphi_wet: 0.489583,
            gr_wet: 110.0,
            dt_wet: Some(110.0),
            rho_dry: 2.70,
            fluid: Some(fluid.clone()),
        })
        .unwrap();
        let fc = fluid_calc(&fluid);
        let t_c = (fluid.ftemp_f - 32.0) * 5.0 / 9.0;
        let k = bndwat_multiplier(dc.cec_equiv, dc.rhob_dry, t_c, fc.alpha_u);
        assert!((k - dc.cbw_ratio).abs() < 1e-9, "k {} vs ratio {}", k, dc.cbw_ratio);
        let phi = dc.phi_clay;
        let want_dt = (110.0 - 189.0 * phi) / (1.0 - phi);
        assert!((dc.dt_dry.unwrap() - want_dt).abs() < 1e-9);
    }

    #[test]
    fn dry_clay_rejects_degenerate_densities() {
        let base = WetClayInput {
            rhob_wet: 2.18,
            nphi_wet: 0.49,
            gr_wet: 110.0,
            dt_wet: None,
            rho_dry: 2.70,
            fluid: None,
        };
        let wet_too_light = WetClayInput { rhob_wet: 0.9, ..base.clone() };
        assert!(dry_clay_calc(&wet_too_light).is_err(), "wet RHOB below water density");
        let dry_below_wet = WetClayInput { rho_dry: 2.10, ..base.clone() };
        assert!(dry_clay_calc(&dry_below_wet).is_err(), "dry density below wet reading");
        assert!(dry_clay_calc(&base).is_ok());
    }

    #[test]
    fn dry_clay_rejects_unphysical_picks() {
        // percent-entry habit, blank-field zero coercion, and a wet DT
        // below the 189·φ water term must all error instead of producing
        // negative dry endpoints silently.
        let base = WetClayInput {
            rhob_wet: 2.18333,
            nphi_wet: 0.489583,
            gr_wet: 110.0,
            dt_wet: None,
            rho_dry: 2.70,
            fluid: None,
        };
        let pct = WetClayInput { nphi_wet: 48.9583, ..base.clone() };
        assert!(dry_clay_calc(&pct).is_err(), "percent NPHI entry");
        let blank_nphi = WetClayInput { nphi_wet: 0.0, ..base.clone() };
        assert!(dry_clay_calc(&blank_nphi).is_err(), "blank NPHI coerced to 0");
        let blank_gr = WetClayInput { gr_wet: 0.0, ..base.clone() };
        assert!(dry_clay_calc(&blank_gr).is_err(), "blank GR coerced to 0");
        // phi_clay ~0.3039 -> water term 189*phi ~57.4 us/ft.
        let dt_low = WetClayInput { dt_wet: Some(50.0), ..base.clone() };
        assert!(dry_clay_calc(&dt_low).is_err(), "DT below the water term");
        let dt_ok = WetClayInput { dt_wet: Some(110.0), ..base.clone() };
        assert!(dry_clay_calc(&dt_ok).is_ok());
    }

    // --- Saturation models (Jauhar's Sw-equation request) --------------------

    #[test]
    fn sw_indonesia_round_trips() {
        // Forward-model Rt from a known Sw via the Indonesia equation, then recover it.
        let (phie, vsh, rw, rsh, m, n, a): (f64, f64, f64, f64, f64, f64, f64) =
            (0.22, 0.18, 0.08, 3.5, 2.0, 2.0, 1.0);
        let d = vsh.powf(1.0 - vsh / 2.0) / rsh.sqrt() + (phie.powf(m) / (a * rw)).sqrt();
        for sw_true in [0.15f64, 0.35, 0.55, 0.8, 1.0] {
            let rt = 1.0 / (d * d * sw_true.powf(n)); // 1/Rt = D²·Sw^n
            let sw = sw_indonesia(rt, phie, vsh, rw, rsh, m, n, a, 1.0);
            assert!((sw - sw_true).abs() < 1e-6, "Indonesia round-trip: got {sw}, want {sw_true}");
        }
        // A non-2 saturation exponent inverts exactly too (Sw^(n/2) is isolated in closed form).
        let (n2, sw_true): (f64, f64) = (1.8, 0.4);
        let rt = 1.0 / (d * d * sw_true.powf(n2));
        assert!((sw_indonesia(rt, phie, vsh, rw, rsh, m, n2, a, 1.0) - sw_true).abs() < 1e-6);
    }

    #[test]
    fn sw_simandoux_round_trips() {
        // Forward-model Rt from a known Sw via modified Simandoux, then recover it — exercising
        // both the n==2 quadratic path and the general-n bisection path.
        let (phie, vsh, rw, rsh, m, a): (f64, f64, f64, f64, f64, f64) = (0.25, 0.2, 0.06, 4.0, 2.0, 1.0);
        for &n in &[2.0f64, 1.7, 2.3] {
            for sw_true in [0.2f64, 0.45, 0.7, 0.95] {
                let ct = phie.powf(m) * sw_true.powf(n) / (a * rw * (1.0 - vsh)) + vsh * sw_true / rsh;
                let sw = sw_simandoux_modified_slb(1.0 / ct, phie, vsh, rw, rsh, m, n, a, 1.0);
                assert!((sw - sw_true).abs() < 1e-4, "Simandoux n={n} round-trip: got {sw}, want {sw_true}");
            }
        }
    }

    #[test]
    fn sw_equations_reject_nonphysical_inputs() {
        assert!(sw_indonesia(-1.0, 0.2, 0.1, 0.1, 4.0, 2.0, 2.0, 1.0, 1.0).is_nan(), "Rt<=0");
        assert!(sw_indonesia(10.0, 0.0, 0.1, 0.1, 4.0, 2.0, 2.0, 1.0, 1.0).is_nan(), "phie<=0");
        assert!(sw_simandoux_modified_slb(-1.0, 0.2, 0.1, 0.1, 4.0, 2.0, 2.0, 1.0, 1.0).is_nan(), "Rt<=0");
        assert!(sw_simandoux_modified_slb(10.0, 0.2, 0.1, 0.0, 4.0, 2.0, 2.0, 1.0, 1.0).is_nan(), "Rw<=0");
        // A very conductive Rt (fresh, high-φ) clamps Sw to 1, never above.
        assert!((sw_indonesia(0.01, 0.3, 0.0, 0.1, 4.0, 2.0, 2.0, 1.0, 1.0) - 1.0).abs() < 1e-9);
        assert!((sw_simandoux_modified_slb(0.01, 0.3, 0.0, 0.1, 4.0, 2.0, 2.0, 1.0, 1.0) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn sw_equations_match_hand_computed_points() {
        // INDEPENDENT of the round-trip tests: the expected Sw values are hand-computed NUMERIC
        // LITERALS (not built from the functions' own expressions), so a shale-term or exponent
        // transcription error would fail here instead of being confirmed by a self-referential forward.

        // Clean sand (Vsh=0, m=n=2, a=1) reduces to Archie: Sw² = Rw/(φ²·Rt).
        // φ=0.2, Rw=0.05, Rt=20 ⇒ Sw² = 0.05/(0.04·20) = 0.0625 ⇒ Sw = 0.25 (exact by hand).
        assert!((sw_indonesia(20.0, 0.2, 0.0, 0.05, 4.0, 2.0, 2.0, 1.0, 1.0) - 0.25).abs() < 1e-6, "Indonesia→Archie");
        assert!((sw_simandoux_modified_slb(20.0, 0.2, 0.0, 0.05, 4.0, 2.0, 2.0, 1.0, 1.0) - 0.25).abs() < 1e-6, "Simandoux→Archie");

        // Indonesia WITH shale (exercises Vsh^(1−Vsh/2)/√Rsh): Vsh=0.5, Rsh=4, φ=0.2, Rw=0.1, m=n=2.
        //   term_sh = 0.5^0.75/2 = 0.297302 ; term_sand = √(0.04/0.1) = 0.632456 ; denom = 0.929758
        //   Sw=0.4 ⇒ 1/√Rt = 0.929758·0.4 = 0.371903 ⇒ Rt = 7.230045 (hand-computed).
        assert!((sw_indonesia(7.230045, 0.2, 0.5, 0.1, 4.0, 2.0, 2.0, 1.0, 1.0) - 0.4).abs() < 1e-3, "Indonesia shale point");

        // Modified Simandoux WITH shale (exercises the Vsh·Sw/Rsh term): Vsh=0.4, Rsh=3, φ=0.25,
        // Rw=0.08, m=n=2. coef_sand=0.0625/0.048=1.302083 ; coef_sh=0.133333 ; Sw=0.5 ⇒
        //   1/Rt = 1.302083·0.25 + 0.133333·0.5 = 0.392188 ⇒ Rt = 2.549795 (hand-computed).
        assert!((sw_simandoux_modified_slb(2.549795, 0.25, 0.4, 0.08, 3.0, 2.0, 2.0, 1.0, 1.0) - 0.5).abs() < 1e-3, "Simandoux shale point");
    }

    #[test]
    fn indonesia_post_solve_recovers_known_sw() {
        // Full X/U model: the nuclear tools see the flushed (X) fluids and fix φe; the deep
        // resistivity is forward-modelled from a known deep Sw via Indonesia (Vsh=0 ⇒ Archie). CT
        // stays in the inversion (keeping the U-split well-posed); the Indonesia model then post-solve
        // OVERRIDES SWE = Sw, leaving PHIE (= 1 − quartz) untouched.
        let q = lib_get("Quartz");
        let wsxo = lib_get("Water Sxo");
        let osxo = lib_get("Oil Sxo");
        let wsw = lib_get("Water Sw");
        let osw = lib_get("Oil Sw");
        let ep = |c: &Component, k: &str| c.endpoints[&k.to_string()];
        let (vq, vwx, vox) = (0.70, 0.15, 0.15); // flushed Sxo = 0.5
        let (phie, sw_true, rw): (f64, f64, f64) = (0.30, 0.35, 0.10); // deep Sw = 0.35; Rw at formation T
        let d = (phie.powf(2.0) / (1.0 * rw)).sqrt(); // Vsh=0 ⇒ Indonesia = Archie
        let rt = 1.0 / (d * d * sw_true.powf(2.0));

        let n = 6usize;
        let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
        let mix = |k: &str| (vq * ep(&q, k) + vwx * ep(&wsxo, k) + vox * ep(&osxo, k)) as f32;
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let wid = uuid::Uuid::new_v4();
        crate::db::insert_well(&conn, wid, "MM-IND", None, None, None).unwrap();
        crate::db::insert_standard_curves_as_opened_project(
            &conn,
            wid,
            depth,
            vec![mix("GR"); n],
            vec![rt as f32; n],
            vec![mix("NPHI"); n],
            vec![mix("RHOB"); n],
            vec![mix("DT"); n],
            vec![f32::NAN; n],
        )
        .unwrap();
        let db = Mutex::new(conn);

        let props = FluidProps {
            rw,
            rw_temp_f: 100.0,
            rmf: 0.1,
            rmf_temp_f: 100.0,
            ftemp_f: 100.0,
            m: 2.0,
            n: 2.0,
            mud_type: "WATER".into(),
            rsh: 4.0,
            archie_a: 1.0,
            indonesia_k: 1.0,
            simandoux_c: 1.0,
            phit_sh: 0.1,
            ws_b: 0.0,
            salinity_w_ppm: None,
            salinity_mf_ppm: None,
            alpha_max: 5.0,
            cwb: None,
            cwb_temp_f: None,
        };
        let req = SandiminRequest {
            input_set: None,
            output_set: None,
            custody: crate::workflow::test_run_custody(),
            components: vec![q, wsxo, osxo, wsw, osw],
            tools: vec![
                ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.0264 },
                ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.014 },
                ToolSpec { key: "DT".into(), curve: "DT".into(), sigma: 1.951 },
                ToolSpec { key: "GR".into(), curve: "GR".into(), sigma: 6.0 },
                ToolSpec { key: "CT".into(), curve: "RES_DEEP".into(), sigma: 0.0 },
            ],
            apply_well_ids: vec![wid.to_string()],
            output_prefix: "MM".into(),
            unity: true,
            fluid: Some(props),
            ftemp_curve: None,
            recon_qc: false,
            normalized: false,
            sw_model: SwModel::Indonesia,
            porosity_source: PorositySource::Cec,
            enforce_porosity: true,
            enforce_bndwat: true,
            enforce_water_mud: true,
            sigma_constraint: 0.01,
            zone: None,
            fluid_responses: None,
            neutron_excavation: false,
        };
        let res = run_sandimin(&db, &req, None);
        assert!(res.error.is_none(), "err={:?}", res.error);
        assert!(res.wells[0].rows_solved > 0, "no samples solved");
        let c = db.lock().unwrap();
        let cols = fetch_curve_frame(&c, &wid.to_string(), &["MM_SWE".into(), "MM_PHIE".into()]).unwrap().1;
        let mean = |v: &[f32]| {
            let f: Vec<f32> = v.iter().copied().filter(|x| x.is_finite()).collect();
            assert!(!f.is_empty(), "no finite samples");
            f.iter().sum::<f32>() / f.len() as f32
        };
        let swe = mean(&cols["MM_SWE"]);
        let phie_out = mean(&cols["MM_PHIE"]);
        assert!((swe - sw_true as f32).abs() < 0.02, "post-solve SWE {swe}, want {sw_true}");
        assert!((phie_out - phie as f32).abs() < 0.02, "PHIE {phie_out}, want {phie}");
    }

    /// AUDIT-2026-08-20 finding 37 / SB-SAT-025. Every other saturation module has shipped an
    /// unclipped diagnostic beside its working curve since the requirement landed; SandiMin had
    /// not, and the SB-SAT-025 sweep could not see the gap because it iterates the module registry
    /// and SandiMin is not a registered module. So the sweep's floor read as "the family is
    /// covered" while a whole producer sat outside the iteration.
    ///
    /// What the twin is for: a working saturation of exactly 1.000 says either "this rock is wet"
    /// or "the model went out of range and the clamp hid it", and nothing in the curve separates
    /// them. Here the SAME fixture is run twice against the same forward-modelled Rt, once with the
    /// Rw the logs were built from and once with an Rw a decade high — a real and ordinary mistake,
    /// which drives the Indonesia root to Sw·sqrt(10) ≈ 1.1.
    ///
    /// Pinned from BOTH sides, and each arm defeats a different lazy implementation:
    ///   * out of range, the twin must EXCEED the bound — otherwise the working value was simply
    ///     copied across, which is the defect wearing a new mnemonic;
    ///   * in range, the twin must EQUAL its working curve — otherwise it is a different equation
    ///     sitting under a name that claims to be the same one unclipped;
    ///   * where no closed form was evaluated the twin must be MISSING — this fixture supplies no
    ///     flushed-zone resistivity, so the X-zone split comes from the linear inversion and there
    ///     is no discarded root to report. Writing the inversion's own split there would state that
    ///     a model was evaluated and stayed in range, which is not what happened.
    #[test]
    fn sandimin_publishes_the_unclipped_twin_of_every_saturation_curve_it_clips() {
        let q = lib_get("Quartz");
        let wsxo = lib_get("Water Sxo");
        let osxo = lib_get("Oil Sxo");
        let wsw = lib_get("Water Sw");
        let osw = lib_get("Oil Sw");
        let ep = |c: &Component, k: &str| c.endpoints[&k.to_string()];
        let (vq, vwx, vox) = (0.70, 0.15, 0.15);
        let (phie, sw_true, rw_true): (f64, f64, f64) = (0.30, 0.35, 0.10);
        let d = (phie.powf(2.0) / (1.0 * rw_true)).sqrt(); // Vsh = 0 ⇒ Indonesia reduces to Archie
        let rt = 1.0 / (d * d * sw_true.powf(2.0));

        let n = 6usize;
        let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
        let mix = |k: &str| (vq * ep(&q, k) + vwx * ep(&wsxo, k) + vox * ep(&osxo, k)) as f32;

        // One run of the fixture at a given Rw, returning every curve it wrote.
        let run_at = |rw: f64| -> std::collections::HashMap<String, Vec<f32>> {
            let conn = Connection::open_in_memory().unwrap();
            crate::db::create_schema(&conn).unwrap();
            let wid = uuid::Uuid::new_v4();
            crate::db::insert_well(&conn, wid, "MM-SAT25", None, None, None).unwrap();
            crate::db::insert_standard_curves_as_opened_project(
                &conn,
                wid,
                depth.clone(),
                vec![mix("GR"); n],
                vec![rt as f32; n],
                vec![mix("NPHI"); n],
                vec![mix("RHOB"); n],
                vec![mix("DT"); n],
                vec![f32::NAN; n],
            )
            .unwrap();
            let db = Mutex::new(conn);
            let props = FluidProps {
                rw,
                rw_temp_f: 100.0,
                rmf: 0.1,
                rmf_temp_f: 100.0,
                ftemp_f: 100.0,
                m: 2.0,
                n: 2.0,
                mud_type: "WATER".into(),
                rsh: 4.0,
                archie_a: 1.0,
                indonesia_k: 1.0,
                simandoux_c: 1.0,
                phit_sh: 0.1,
                ws_b: 0.0,
                salinity_w_ppm: None,
                salinity_mf_ppm: None,
                alpha_max: 5.0,
                cwb: None,
                cwb_temp_f: None,
            };
            let req = SandiminRequest {
                input_set: None,
                output_set: None,
                custody: crate::workflow::test_run_custody(),
                components: vec![q.clone(), wsxo.clone(), osxo.clone(), wsw.clone(), osw.clone()],
                tools: vec![
                    ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.0264 },
                    ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.014 },
                    ToolSpec { key: "DT".into(), curve: "DT".into(), sigma: 1.951 },
                    ToolSpec { key: "GR".into(), curve: "GR".into(), sigma: 6.0 },
                    ToolSpec { key: "CT".into(), curve: "RES_DEEP".into(), sigma: 0.0 },
                ],
                apply_well_ids: vec![wid.to_string()],
                output_prefix: "MM".into(),
                unity: true,
                fluid: Some(props),
                ftemp_curve: None,
                recon_qc: false,
                normalized: false,
                sw_model: SwModel::Indonesia,
                porosity_source: PorositySource::Cec,
                enforce_porosity: true,
                enforce_bndwat: true,
                enforce_water_mud: true,
                sigma_constraint: 0.01,
                zone: None,
                fluid_responses: None,
                neutron_excavation: false,
            };
            let res = run_sandimin(&db, &req, None);
            assert!(res.error.is_none(), "err={:?}", res.error);
            assert!(res.wells[0].rows_solved > 0, "no samples solved");
            let c = db.lock().unwrap();
            let names = ["MM_SWE", "MM_SWE_INDO", "MM_SWT", "MM_SWT_INDO", "MM_SXOT", "MM_SXOT_INDO"];
            fetch_curve_frame(&c, &wid.to_string(), &names.map(String::from)).unwrap().1
        };
        let finite_mean = |v: &[f32]| -> f32 {
            let f: Vec<f32> = v.iter().copied().filter(|x| x.is_finite()).collect();
            assert!(!f.is_empty(), "no finite samples");
            f.iter().sum::<f32>() / f.len() as f32
        };

        // A. Rw a decade high. Archie scales Sw by sqrt(10), so the root lands above 1 and the
        //    working curve sits on its bound with nothing to say why.
        let hot = run_at(rw_true * 10.0);
        let (swe, swe_diag) = (finite_mean(&hot["MM_SWE"]), finite_mean(&hot["MM_SWE_INDO"]));
        assert!((swe - 1.0).abs() < 1e-6, "the working curve must sit at its bound, got {swe}");
        assert!(
            swe_diag > 1.05,
            "the twin must carry the root the clamp erased, got {swe_diag}"
        );
        // The lift is applied to the SAME raw value, so the total twin is out of range too.
        assert!(
            finite_mean(&hot["MM_SWT_INDO"]) > 1.05,
            "the total twin must be the lift of the raw root, got {}",
            finite_mean(&hot["MM_SWT_INDO"]),
        );

        // B. The Rw the logs were built from. Nothing is clipped, so the twin must BE the working
        //    curve — a twin that differs here is a second equation, not a diagnostic.
        let ok = run_at(rw_true);
        let (swe_ok, diag_ok) = (finite_mean(&ok["MM_SWE"]), finite_mean(&ok["MM_SWE_INDO"]));
        assert!((swe_ok - sw_true as f32).abs() < 0.02, "in-range SWE {swe_ok}, want {sw_true}");
        assert!(
            (diag_ok - swe_ok).abs() < 1e-6,
            "in range the twin must equal its curve, got {diag_ok} against {swe_ok}",
        );
        assert!(
            (finite_mean(&ok["MM_SWT_INDO"]) - finite_mean(&ok["MM_SWT"])).abs() < 1e-6,
            "and so must the total pair",
        );

        // C. No flushed-zone resistivity was supplied, so no closed form ran for the X zone. The
        //    working SXOT still comes from the linear inversion; its twin is MISSING, because
        //    there was no discarded root — not because the model stayed in range.
        assert!(
            ok["MM_SXOT"].iter().any(|v| v.is_finite()),
            "the flushed-zone working curve still comes from the inversion",
        );
        assert!(
            ok["MM_SXOT_INDO"].iter().all(|v| !v.is_finite()),
            "a twin must not report a root that was never computed",
        );

        // D. And the model that clips NOTHING after the fact declares no twin at all: the
        //    linearised dual-water inversion answers inside the solver's own box, so an
        //    "unclipped" value there would mean re-solving without the box - a different problem.
        assert_eq!(SwModel::LinearDw.diagnostic_token(), None);
        for choice in solver_selectable_models() {
            let post_solve = choice.model.is_post_solve();
            assert_eq!(
                choice.model.diagnostic_token().is_some(),
                post_solve,
                "{}: a post-solve model clips a closed form and must publish its twin",
                choice.id,
            );
        }
    }

    /// AUDIT-2026-08-20 finding 33, finding 16's twin in a second file. Pinned from BOTH sides,
    /// because the lazier implementation - the one that shipped - passes the metre half perfectly:
    /// it returned 1.0 whatever the project was in.
    #[test]
    fn the_core_tie_tolerance_is_one_metre_of_hole_in_whatever_unit_the_project_stores() {
        use crate::units::DepthUnit;

        // A metre project states it unchanged.
        assert_eq!(core_match_tol_in(DepthUnit::Metres), 1.0);

        // A foot project states the same PHYSICAL DISTANCE, which is a different NUMBER. Reusing
        // 1.0 there tied plugs within one foot - under a third of the rock - and every plug in the
        // other two thirds was DROPPED from the core RMS and bias rather than reported, so the
        // calibration answered over fewer plugs than the operator believed it had read.
        let ft = core_match_tol_in(DepthUnit::Feet);
        assert!((ft - 3.280_84).abs() < 1e-4, "one metre in feet, got {ft}");
        assert!(ft > 3.0, "an exact conversion, never the metre number reused");

        // And it is the tie that changes, not just the constant: a plug 2 ft from its sample is
        // outside a metre-project tolerance and inside a foot-project one.
        let depth = [2000.0f32, 2002.0];
        let model = [0.20f32, 0.25];
        assert_eq!(nearest_solved(&depth, &model, 2002.0, core_match_tol_in(DepthUnit::Metres)), Some(1));
        assert!(nearest_solved(&depth, &model, 2003.5, core_match_tol_in(DepthUnit::Metres)).is_none());
        assert_eq!(nearest_solved(&depth, &model, 2003.5, core_match_tol_in(DepthUnit::Feet)), Some(1));
    }

    #[test]
    fn core_fit_rms_bias_tolerance_and_nan_skip() {
        // Hand-computed NUMERIC LITERALS so a slip in the RMS/bias expression fails here rather
        // than being confirmed against itself.
        let depth = [2000.0f32, 2000.5, 2001.0, 2001.5];
        let model = [0.20f32, 0.25, f32::NAN, 0.30];
        let plugs = [
            (2000.05f32, 0.22f32), // → sample 0 (dd 0.05):            e = 0.20 − 0.22 = −0.02
            (2001.02, 0.26),       // sample 2 is NaN → next nearest is sample 3 (dd 0.48 < 0.52):
            //                        e = 0.30 − 0.26 = +0.04
            (2500.0, 0.50), // nothing within 1.0 m → dropped entirely
        ];
        let f = core_fit(&depth, &model, &plugs, 1.0).expect("two plugs should match");
        assert_eq!(f.n, 2, "the out-of-tolerance plug must be dropped, not matched");
        // sse = 0.0004 + 0.0016 = 0.002 → rms = sqrt(0.001)
        assert!((f.rms - 0.031_622_78).abs() < 1e-5, "rms {}", f.rms);
        // bias = (−0.02 + 0.04)/2 = +0.01 — signed, so it says the model reads HIGH on balance.
        assert!((f.bias - 0.01).abs() < 1e-6, "bias {}", f.bias);

        // The NaN sample is skipped, never matched: a plug essentially on top of it ties to the
        // nearest SOLVED neighbour (2001.5 at 0.48 beats 2000.5 at 0.52) instead of being lost.
        assert_eq!(nearest_solved(&depth, &model, 2001.02, 1.0), Some(3));
        // Exactly equidistant between two solved samples, the first wins — deterministic, so the
        // statistic never depends on iteration order.
        assert_eq!(nearest_solved(&depth, &model, 2001.0, 1.0), Some(1));

        // No plugs, and plugs that all miss, report absence — not a zero that would read as a
        // perfect fit.
        assert!(core_fit(&depth, &model, &[], 1.0).is_none());
        assert!(core_fit(&depth, &model, &[(3000.0, 0.2)], 1.0).is_none());
        // An all-NaN model can never match.
        assert!(core_fit(&depth, &[f32::NAN; 4], &[(2000.0, 0.2)], 1.0).is_none());
    }

    #[test]
    fn multimin_reports_core_fits_only_for_wells_with_core() {
        // Quartz + water, forward-modelled at vq = 0.70 / vw = 0.30 so the solver recovers them.
        // With a single SOLID component the predicted grain density is the quartz endpoint exactly,
        // whatever the volumes — so core ρg planted AT that endpoint must give ~0 RMS, and a plug
        // offset by +0.10 must give rms ≈ 0.10 with a NEGATIVE bias (model reads low vs core).
        let q = lib_get("Quartz");
        // Zone-less water so the nuclear tools see it: a zone-"U" fluid is invisible to RHOB/NPHI/GR
        // (those read the FLUSHED zone, i.e. the X fluids), which would leave only unity to place the
        // water. Same trick the mineral-recovery solver tests use.
        let mut w = lib_get("Water Sw");
        w.zone = "".into();
        let ep = |c: &Component, k: &str| c.endpoints[&k.to_string()];
        let (vq, vw) = (0.70f64, 0.30f64);
        let rho_q = ep(&q, "RHOB");
        let n = 6usize;
        let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
        let mix = |k: &str| (vq * ep(&q, k) + vw * ep(&w, k)) as f32;

        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let cored = uuid::Uuid::new_v4();
        let dry = uuid::Uuid::new_v4();
        for (id, name) in [(cored, "MM-CORE"), (dry, "MM-NOCORE")] {
            crate::db::insert_well(&conn, id, name, None, None, None).unwrap();
            crate::db::insert_standard_curves_as_opened_project(
                &conn,
                id,
                depth.clone(),
                vec![mix("GR"); n],
                vec![f32::NAN; n],
                vec![mix("NPHI"); n],
                vec![mix("RHOB"); n],
                vec![f32::NAN; n],
                vec![f32::NAN; n],
            )
            .unwrap();
        }
        // Three good plugs on the cored well: two ρg exactly on the quartz endpoint, one +0.10 high.
        // A FOURTH carries unit garbage — φ in percent and a 999.25 sentinel ρg — and sits within
        // depth tolerance of a real sample, so only the VALUE gate can reject it.
        let cd = vec![2000.1f32, 2001.05, 2002.4, 2002.45];
        let cpor = vec![0.30f32, 0.30, 0.30, 30.0];
        let cgd = vec![rho_q as f32, rho_q as f32, rho_q as f32 + 0.10, 999.25];
        let nanv = vec![f32::NAN; 4];
        crate::db::insert_core_data(&conn, &cored.to_string(), "RAW", None, &cd, &cpor, &nanv, &cgd, &nanv).unwrap();
        let db = Mutex::new(conn);

        let req = SandiminRequest {
            input_set: None,
            output_set: None,
            custody: crate::workflow::test_run_custody(),
            components: vec![q.clone(), w.clone()],
            tools: vec![
                ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.0264 },
                ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.014 },
                ToolSpec { key: "GR".into(), curve: "GR".into(), sigma: 6.0 },
            ],
            apply_well_ids: vec![cored.to_string(), dry.to_string()],
            output_prefix: "MM".into(),
            unity: true,
            fluid: None,
            ftemp_curve: None,
            recon_qc: false,
            normalized: false,
            sw_model: SwModel::LinearDw,
            porosity_source: PorositySource::Cec,
            enforce_porosity: true,
            enforce_bndwat: true,
            enforce_water_mud: true,
            sigma_constraint: 0.01,
            zone: None,
            fluid_responses: None,
            neutron_excavation: false,
        };
        let res = run_sandimin(&db, &req, None);
        assert!(res.error.is_none(), "err={:?}", res.error);
        let cw = res.wells.iter().find(|w| w.well_id == cored.to_string()).expect("cored well result");
        let dw = res.wells.iter().find(|w| w.well_id == dry.to_string()).expect("dry well result");
        assert!(cw.rows_solved > 0, "no samples solved");

        let gd = cw.core_gd.as_ref().expect("grain-density fit on the cored well");
        assert_eq!(gd.n, 3, "the three valid plugs tie in; the 999.25 sentinel must be gated out");
        // Two exact + one 0.10 off → rms = sqrt(0.01/3) ≈ 0.0577, bias = −0.10/3 ≈ −0.0333.
        assert!((gd.rms - 0.057_735).abs() < 2e-3, "grain-density rms {}", gd.rms);
        assert!(gd.bias < 0.0, "model reads LOW vs core here, so bias must be negative: {}", gd.bias);
        assert!((gd.bias + 0.033_33).abs() < 2e-3, "grain-density bias {}", gd.bias);

        let phit = cw.core_phit.as_ref().expect("PHIT fit on the cored well");
        let phie = cw.core_phie.as_ref().expect("PHIE fit on the cored well");
        assert_eq!(phit.n, 3, "the percent-unit φ plug must be gated out, not fitted");
        assert_eq!(phie.n, 3);
        assert!(phit.rms < 0.02, "solved PHIT should sit on the planted 0.30 core φ: {}", phit.rms);
        assert!(phie.rms < 0.02, "solved PHIE should sit on the planted 0.30 core φ: {}", phie.rms);

        // The well without core rows reports absence on every channel.
        assert!(dw.core_gd.is_none() && dw.core_phit.is_none() && dw.core_phie.is_none());
    }

    #[test]
    fn sw_dual_nonlinear_hand_computed_and_conversion() {
        // Hand-computed NUMERIC LITERAL (independent of the function's own expression) — a coefficient
        // or exponent slip fails here rather than being confirmed self-referentially.
        // φt=0.3, Swb=0.2, Cw=2, Cwb=5, m=n=2, a=1, SWT_true=0.6:
        //   CT = (φt^m·SWT^n/a)·(Cw + (Cwb−Cw)·Swb/SWT) = (0.09·0.36)·(2 + 3·0.2/0.6) = 0.0324·3 = 0.0972
        //   ⇒ Rt = 1/0.0972 = 10.2880658…
        let swt = sw_dual_nonlinear(10.2880658436, 0.3, 0.2, 2.0, 5.0, 2.0, 2.0, 1.0);
        assert!((swt - 0.6).abs() < 1e-4, "dual-water SWT {swt}, want 0.6");

        // The effective conversion the run path applies: v_bw = Swb·φt = 0.06 ⇒ φe = 0.24;
        // free water = (SWT−Swb)·φt = 0.4·0.3 = 0.12 ⇒ SWE = 0.12/0.24 = 0.5 (hand-computed).
        let (phit, v_bw): (f64, f64) = (0.3, 0.06);
        let swe = ((swt * phit - v_bw) / (phit - v_bw)).clamp(0.0, 1.0);
        assert!((swe - 0.5).abs() < 1e-3, "dual-water SWE {swe}, want 0.5");

        // General n exercises the bisection branch: forward-model CT, invert, recover SWT.
        let (m, n, a, cw, cwb): (f64, f64, f64, f64, f64) = (1.8, 2.3, 1.0, 1.5, 4.0);
        let (phit2, swb2, swt2): (f64, f64, f64) = (0.28, 0.15, 0.45);
        let ct = (phit2.powf(m) * swt2.powf(n) / a) * (cw + (cwb - cw) * swb2 / swt2);
        let back = sw_dual_nonlinear(1.0 / ct, phit2, swb2, cw, cwb, m, n, a);
        assert!((back - swt2).abs() < 1e-3, "dual-water general-n round trip {back}, want {swt2}");

        // High conductivity (very low Rt) saturates to SWT = 1; non-physical inputs → NaN.
        assert!((sw_dual_nonlinear(0.01, 0.3, 0.2, 2.0, 5.0, 2.0, 2.0, 1.0) - 1.0).abs() < 1e-9);
        assert!(sw_dual_nonlinear(-1.0, 0.3, 0.2, 2.0, 5.0, 2.0, 2.0, 1.0).is_nan());
        assert!(sw_dual_nonlinear(10.0, 0.0, 0.2, 2.0, 5.0, 2.0, 2.0, 1.0).is_nan());
        assert!(sw_dual_nonlinear(10.0, 0.3, 0.2, 0.0, 5.0, 2.0, 2.0, 1.0).is_nan());
        // Sub-linear n<1 (non-physical; would diverge at Swt→0 and silently zero SWE) → NaN, not 0.
        assert!(sw_dual_nonlinear(4.63, 0.3, 0.2, 2.0, 5.0, 2.0, 0.5, 1.0).is_nan(), "n<1 must be rejected");
    }

    #[test]
    fn sw_archie_hand_computed() {
        // Hand-computed literals: Swt = (a·Rw/(φt^m·Rt))^(1/n).
        // φt=0.2, Rw=0.1, m=n=2, a=1 ⇒ Swt²=0.1/(0.04·Rt); Rt=10 ⇒ Swt²=0.25 ⇒ Swt=0.5.
        assert!((sw_archie(10.0, 0.2, 0.1, 2.0, 2.0, 1.0) - 0.5).abs() < 1e-9, "Archie n=2");
        // n=3: Swt³=0.1/(0.04·Rt); Rt=20 ⇒ Swt³=0.125 ⇒ Swt=0.5.
        assert!((sw_archie(20.0, 0.2, 0.1, 2.0, 3.0, 1.0) - 0.5).abs() < 1e-9, "Archie n=3");
        // Clean 100% water (very low Rt) clamps to 1; non-physical inputs → NaN.
        assert!((sw_archie(0.01, 0.2, 0.1, 2.0, 2.0, 1.0) - 1.0).abs() < 1e-9);
        assert!(sw_archie(-1.0, 0.2, 0.1, 2.0, 2.0, 1.0).is_nan());
        assert!(sw_archie(10.0, 0.0, 0.1, 2.0, 2.0, 1.0).is_nan());
        assert!(sw_archie(10.0, 0.2, 0.0, 2.0, 2.0, 1.0).is_nan());
        // Archie ≡ Indonesia with Vsh=0 (both reduce to the clean-sand power law).
        let arch = sw_archie(15.0, 0.22, 0.08, 2.0, 2.0, 1.0);
        let indo0 = sw_indonesia(15.0, 0.22, 0.0, 0.08, 4.0, 2.0, 2.0, 1.0, 1.0);
        assert!((arch - indo0).abs() < 1e-9, "Archie vs Indonesia(Vsh=0): {arch} vs {indo0}");
    }

    /// SB-SAT-023 / SB-SAT-T34-T36. Source: `12_saturation.md:1337-1354` — the effective back-out
    /// `SWE = MAX((SWT − Swb)/(1 − Swb), 0)` takes a PER-MODEL `Swb`: `1 − φe/φt` for the
    /// Archie/Waxman-Smits/dual-water group, **`Qvn = clamp(Vsh·φt_sh/φt, 0, 1)` for Juhász**
    /// (Geolog `sw_juha.lls:262`, Techlog agree; the two forms are NOT equal). `Swb = 1` yields
    /// `SWE = 1`, never a divide-by-zero. The inverse pair `SwT = Sw(1−Swb) + Swb` ships, and a
    /// round trip through the pair is the identity.
    ///
    /// The dossier fixture is the arm that proves the back-out is genuinely per model: Qvn 0.42
    /// against `1 − φe/φt` 0.20 moves SWE by tens of saturation units **while SWT matches
    /// exactly** — the defect was precisely that the correct Qvn was computed at `:456` and then
    /// overridden by the blanket porosity-volume conversion.
    #[test]
    fn the_effective_backout_swb_is_per_model_and_the_inverse_pair_round_trips_as_the_identity() {
        // A. Swb = 1 is all bound water: SWE = 1, not a division by zero, in both directions.
        assert_eq!(swe_from_swt(0.73, 1.0), 1.0);
        assert_eq!(swt_from_swe(0.73, 1.0), 1.0);

        // B. The pair is the inverse pair, and the round trip is the identity (Swb < 1 — at
        //    Swb = 1 the map is deliberately non-invertible: everything is bound water).
        for swb in [0.0, 0.2, 0.42, 0.9] {
            for sw in [0.0, 0.31, 0.5, 1.0] {
                let there = swt_from_swe(sw, swb);
                assert!(
                    (swe_from_swt(there, swb) - sw).abs() < 1e-12,
                    "round trip must be the identity at Swb {swb}, Sw {sw}"
                );
            }
        }
        // The floor is MAX(.., 0): an SWT below Swb reads all-bound, never negative.
        assert_eq!(swe_from_swt(0.1, 0.2), 0.0);

        // C. The dossier fixture: φt 0.25, φe 0.20 → porosity-volume Swb 0.20; Vsh 0.35 with
        //    φt_sh 0.30 → Qvn 0.42. One SWT, two rules, two answers tens of units apart.
        let (phit, phie, vsh, phit_sh) = (0.25, 0.20, 0.35, 0.30);
        assert!((juhasz_qvn(vsh, phit_sh, phit) - 0.42).abs() < 1e-12);
        let swt = 0.60;
        let (swe_arch, rule_arch) =
            effective_backout(SwModel::ArchieTotal, swt, phie, phit, vsh, phit_sh);
        let (swe_juh, rule_juh) = effective_backout(SwModel::Juhasz, swt, phie, phit, vsh, phit_sh);
        assert!((swe_arch - 0.50).abs() < 1e-9, "porosity-volume rule: (0.60-0.20)/0.80");
        assert!((swe_juh - (0.60 - 0.42) / 0.58).abs() < 1e-9, "Juhász rule uses Qvn");
        assert!(
            (swe_arch - swe_juh) > 0.15,
            "the two rules must disagree by tens of saturation units on the same SWT"
        );

        // D. Which rule applied is RECORDED, never implicit — the solver's construction collapses
        //    1 − φe/φt with v_bw/φt, so the name is the only place the distinction survives.
        assert_eq!(rule_arch, "porosity_volume_1_minus_phie_over_phit");
        assert_eq!(rule_juh, "juhasz_qvn");
        assert_eq!(effective_backout_rule(SwModel::WaxmanSmits), "porosity_volume_1_minus_phie_over_phit");
        assert_eq!(effective_backout_rule(SwModel::DualWaterNonlinear), "porosity_volume_1_minus_phie_over_phit");
        assert_eq!(effective_backout_rule(SwModel::Juhasz), "juhasz_qvn");

        // E. The SxoT lift is the SAME published formula on Sxo — one implementation, stated.
        assert!((swt_from_swe(0.85, 0.2) - (0.85 * 0.8 + 0.2)).abs() < 1e-12);

        // F. The rule is recorded ON THE RESULT of a real run, not merely derivable — this is the
        //    "record which rule was applied" clause, and it survives to the UI.
        let (db, wid, _phie) = ftemp_test_well("MM-SWBRULE", 100.0, 0.40);
        let res = run_sandimin(&db, &SandiminRequest { sw_model: SwModel::WaxmanSmits, ..ftemp_req(wid, 100.0, None) }, None);
        assert!(res.error.is_none(), "err={:?}", res.error);
        assert_eq!(
            res.swb_rule.as_deref(),
            Some("porosity_volume_1_minus_phie_over_phit"),
            "a post-solve run must state its effective back-out rule"
        );
        // And a run whose equation is solved inside the inversion applies no back-out, so it
        // states none (docs/multimin_ref_spec.md section E7).
        let inside = run_sandimin(&db, &ftemp_req(wid, 100.0, None), None);
        assert!(inside.error.is_none(), "err={:?}", inside.error);
        assert_eq!(inside.swb_rule, None, "the inversion's own split has no back-out rule to state");
    }

    #[test]
    fn sw_juhasz_hand_computed() {
        // Normalized-Qv wet-shale form. φt=0.3, Vsh=0.2, φ_sh=0.1, Cw=10 (Rw=0.1), Rsh=4, m=n=2:
        //   QVN = 0.2·0.1/0.3 = 1/15;  Cwsh = 1/(4·0.1²) = 25;  lin = QVN·(25−10) = 1.0.
        // Forward at SWT=0.5: Ct/φt^m = 10·0.25 + 1.0·0.5 = 3.0 ⇒ Ct = 0.27 ⇒ Rt = 3.703703703703…
        assert!(
            (sw_juhasz(1.0 / 0.27, 0.3, 0.2, 10.0, 4.0, 0.1, 2.0, 2.0) - 0.5).abs() < 1e-9,
            "Juhász n=2 closed form"
        );
        // General n=3 via bisection: Ct/φt^m = 10·0.125 + 1.0·0.25 = 1.5 ⇒ Ct = 0.135 ⇒ Rt = 7.407…
        assert!(
            (sw_juhasz(1.0 / 0.135, 0.3, 0.2, 10.0, 4.0, 0.1, 2.0, 3.0) - 0.5).abs() < 1e-6,
            "Juhász n=3 bisection"
        );
        // Vsh=0 ⇒ QVN=0 ⇒ clean-sand Archie (Rw = 1/Cw, a = 1).
        let juh0 = sw_juhasz(12.0, 0.28, 0.0, 10.0, 4.0, 0.1, 2.0, 2.0);
        let arch = sw_archie(12.0, 0.28, 0.1, 2.0, 2.0, 1.0);
        assert!((juh0 - arch).abs() < 1e-9, "Juhász(Vsh=0) vs Archie: {juh0} vs {arch}");
        // Non-physical inputs → NaN (rsh, φ_sh, rt, and the sub-linear-n guard inherited from the core).
        assert!(sw_juhasz(3.7, 0.3, 0.2, 10.0, 0.0, 0.1, 2.0, 2.0).is_nan());
        assert!(sw_juhasz(3.7, 0.3, 0.2, 10.0, 4.0, 0.0, 2.0, 2.0).is_nan());
        assert!(sw_juhasz(-1.0, 0.3, 0.2, 10.0, 4.0, 0.1, 2.0, 2.0).is_nan());
        assert!(sw_juhasz(3.7, 0.3, 0.2, 10.0, 4.0, 0.1, 2.0, 0.5).is_nan());
    }

    #[test]
    fn sw_waxman_smits_hand_computed() {
        // Ct/φt^m = Cw·Swt^n + B·Qv·Swt^(n−1). φt=0.2, Cw=5, Qv=0.3, B=4, m=n=2, SWT=0.5:
        //   Ct/φt^m = 5·0.25 + 4·0.3·0.5 = 1.85 ⇒ Ct = 1.85·0.04 = 0.074 ⇒ Rt = 13.513513…
        assert!(
            (sw_waxman_smits(1.0 / 0.074, 0.2, 0.3, 5.0, 4.0, 2.0, 2.0) - 0.5).abs() < 1e-9,
            "Waxman-Smits n=2 closed form"
        );
        // General n=3 via bisection: Ct/φt^m = 5·0.125 + 4·0.3·0.25 = 0.925 ⇒ Ct = 0.037 ⇒ Rt = 27.027…
        assert!(
            (sw_waxman_smits(1.0 / 0.037, 0.2, 0.3, 5.0, 4.0, 2.0, 3.0) - 0.5).abs() < 1e-6,
            "Waxman-Smits n=3 bisection"
        );
        // Qv=0 ⇒ excess term vanishes ⇒ clean-sand Archie (Rw = 1/Cw, a = 1).
        let ws0 = sw_waxman_smits(12.0, 0.28, 0.0, 10.0, 4.0, 2.0, 2.0);
        let arch = sw_archie(12.0, 0.28, 0.1, 2.0, 2.0, 1.0);
        assert!((ws0 - arch).abs() < 1e-9, "Waxman-Smits(Qv=0) vs Archie: {ws0} vs {arch}");
        // B=0 is also the clean-sand limit (no counterion conductance).
        assert!((sw_waxman_smits(12.0, 0.28, 0.5, 10.0, 0.0, 2.0, 2.0) - arch).abs() < 1e-9, "B=0 ⇒ Archie");
        // Adding Qv (excess conductivity) at fixed Rt LOWERS the apparent Sw vs the clean-sand read.
        let ws_shaly = sw_waxman_smits(12.0, 0.28, 0.5, 10.0, 4.0, 2.0, 2.0);
        assert!(ws_shaly < ws0, "excess conductivity lowers Sw: {ws_shaly} vs {ws0}");
        // Non-physical inputs → NaN (rt, phit, cw, and the sub-linear-n guard from the core root).
        assert!(sw_waxman_smits(-1.0, 0.2, 0.3, 5.0, 4.0, 2.0, 2.0).is_nan());
        assert!(sw_waxman_smits(13.5, 0.0, 0.3, 5.0, 4.0, 2.0, 2.0).is_nan());
        assert!(sw_waxman_smits(13.5, 0.2, 0.3, 0.0, 4.0, 2.0, 2.0).is_nan());
        assert!(sw_waxman_smits(13.5, 0.2, 0.3, 5.0, 4.0, 2.0, 0.5).is_nan());
    }

    #[test]
    fn waxman_b_matches_juhasz_fit() {
        // Juhász B(T,Rw) = (−1.28 + 0.225T − 0.0004059T²)/(1 + (0.045T − 0.27)·Rw^1.23).
        // Hand values (T °C, Rw ohm·m):
        //   B(25, 0.10): num = 4.0913125, den = 1 + 0.855·0.1^1.23 = 1.0503461 ⇒ 3.89520
        assert!((waxman_b(25.0, 0.10) - 3.89520).abs() < 2e-3, "B(25,0.1) got {}", waxman_b(25.0, 0.10));
        //   B(100, 0.05): num = 17.161, den = 1 + 4.23·0.05^1.23 = 1.1061360 ⇒ 15.5144
        assert!((waxman_b(100.0, 0.05) - 15.5144).abs() < 5e-3, "B(100,0.05) got {}", waxman_b(100.0, 0.05));
        // B rises with temperature (counterion mobility) at fixed Rw…
        assert!(waxman_b(100.0, 0.10) > waxman_b(25.0, 0.10), "B increases with T");
        // …and falls as the water freshens (Rw up) at fixed T, since (0.045T−0.27) > 0 for T > 6 °C.
        assert!(waxman_b(80.0, 1.0) < waxman_b(80.0, 0.05), "B decreases as Rw rises");
        // Rw ≤ 0 (or unset) ⇒ salinity-independent numerator, the saline-limit B.
        assert!((waxman_b(25.0, 0.0) - 4.0913125).abs() < 1e-9, "Rw=0 falls back to numerator");
        assert!((waxman_b(25.0, -1.0) - 4.0913125).abs() < 1e-9, "Rw<0 falls back to numerator");
        // Below ~6 °C the numerator is negative; B is clamped to 0 (never a negative conductance).
        assert_eq!(waxman_b(0.0, 0.10), 0.0, "sub-zero-numerator B clamps to 0");
        // Always finite and non-negative across a wide reservoir range.
        for &t in &[10.0f64, 60.0, 120.0, 200.0] {
            for &rw in &[0.01f64, 0.1, 1.0, 10.0] {
                let b = waxman_b(t, rw);
                assert!(b.is_finite() && b >= 0.0, "B({t},{rw}) = {b}");
            }
        }
    }

    #[test]
    fn dual_water_nonlinear_post_solve_recovers_known_sw() {
        // Same forward model as indonesia_post_solve_recovers_known_sw but sw_model = DualWaterNonlinear.
        // With no clay/bound-water component Swb=0, so the dual-water form reduces to Archie; a deep Sw
        // forward-modelled through Archie must come back as SWE, PHIE untouched. Exercises the run-path
        // wiring (post-solve gate, CT-stays-in inversion, φe redistribution) for the new model.
        let q = lib_get("Quartz");
        let wsxo = lib_get("Water Sxo");
        let osxo = lib_get("Oil Sxo");
        let wsw = lib_get("Water Sw");
        let osw = lib_get("Oil Sw");
        let ep = |c: &Component, k: &str| c.endpoints[&k.to_string()];
        let (vq, vwx, vox) = (0.70, 0.15, 0.15);
        let (phie, sw_true, rw): (f64, f64, f64) = (0.30, 0.35, 0.10);
        let d = (phie.powf(2.0) / (1.0 * rw)).sqrt();
        let rt = 1.0 / (d * d * sw_true.powf(2.0));

        let n = 6usize;
        let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
        let mix = |k: &str| (vq * ep(&q, k) + vwx * ep(&wsxo, k) + vox * ep(&osxo, k)) as f32;
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let wid = uuid::Uuid::new_v4();
        crate::db::insert_well(&conn, wid, "MM-DWNL", None, None, None).unwrap();
        crate::db::insert_standard_curves_as_opened_project(
            &conn,
            wid,
            depth,
            vec![mix("GR"); n],
            vec![rt as f32; n],
            vec![mix("NPHI"); n],
            vec![mix("RHOB"); n],
            vec![mix("DT"); n],
            vec![f32::NAN; n],
        )
        .unwrap();
        let db = Mutex::new(conn);
        let props = FluidProps {
            rw,
            rw_temp_f: 100.0,
            rmf: 0.1,
            rmf_temp_f: 100.0,
            ftemp_f: 100.0,
            m: 2.0,
            n: 2.0,
            mud_type: "WATER".into(),
            rsh: 4.0,
            archie_a: 1.0,
            indonesia_k: 1.0,
            simandoux_c: 1.0,
            phit_sh: 0.1,
            ws_b: 0.0,
            salinity_w_ppm: None,
            salinity_mf_ppm: None,
            alpha_max: 5.0,
            cwb: None,
            cwb_temp_f: None,
        };
        let req = SandiminRequest {
            input_set: None,
            output_set: None,
            custody: crate::workflow::test_run_custody(),
            components: vec![q, wsxo, osxo, wsw, osw],
            tools: vec![
                ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.0264 },
                ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.014 },
                ToolSpec { key: "DT".into(), curve: "DT".into(), sigma: 1.951 },
                ToolSpec { key: "GR".into(), curve: "GR".into(), sigma: 6.0 },
                ToolSpec { key: "CT".into(), curve: "RES_DEEP".into(), sigma: 0.0 },
            ],
            apply_well_ids: vec![wid.to_string()],
            output_prefix: "MM".into(),
            unity: true,
            fluid: Some(props),
            ftemp_curve: None,
            recon_qc: false,
            normalized: false,
            sw_model: SwModel::DualWaterNonlinear,
            porosity_source: PorositySource::Cec,
            enforce_porosity: true,
            enforce_bndwat: true,
            enforce_water_mud: true,
            sigma_constraint: 0.01,
            zone: None,
            fluid_responses: None,
            neutron_excavation: false,
        };
        let res = run_sandimin(&db, &req, None);
        assert!(res.error.is_none(), "err={:?}", res.error);
        assert!(res.wells[0].rows_solved > 0, "no samples solved");
        let c = db.lock().unwrap();
        let cols = fetch_curve_frame(&c, &wid.to_string(), &["MM_SWE".into(), "MM_PHIE".into()]).unwrap().1;
        let mean = |v: &[f32]| {
            let f: Vec<f32> = v.iter().copied().filter(|x| x.is_finite()).collect();
            assert!(!f.is_empty(), "no finite samples");
            f.iter().sum::<f32>() / f.len() as f32
        };
        let swe = mean(&cols["MM_SWE"]);
        let phie_out = mean(&cols["MM_PHIE"]);
        assert!((swe - sw_true as f32).abs() < 0.02, "post-solve SWE {swe}, want {sw_true}");
        assert!((phie_out - phie as f32).abs() < 0.02, "PHIE {phie_out}, want {phie}");
    }

    #[test]
    fn waxman_smits_post_solve_recovers_known_sw() {
        // Clean-sand forward model (no clay ⇒ Qv = 0 ⇒ Waxman-Smits collapses to Archie), the same
        // rock as dual_water_nonlinear_post_solve_recovers_known_sw. Exercises the run-path wiring for
        // the model: post-solve gate, qv_num from (empty) clays, waxman_b(T,Rw) lookup, φe redistribution.
        // A deep Sw forward-modelled through Archie must return as SWE with PHIE untouched.
        let q = lib_get("Quartz");
        let wsxo = lib_get("Water Sxo");
        let osxo = lib_get("Oil Sxo");
        let wsw = lib_get("Water Sw");
        let osw = lib_get("Oil Sw");
        let ep = |c: &Component, k: &str| c.endpoints[&k.to_string()];
        let (vq, vwx, vox) = (0.70, 0.15, 0.15);
        let (phie, sw_true, rw): (f64, f64, f64) = (0.30, 0.35, 0.10);
        let d = (phie.powf(2.0) / (1.0 * rw)).sqrt();
        let rt = 1.0 / (d * d * sw_true.powf(2.0));

        let n = 6usize;
        let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
        let mix = |k: &str| (vq * ep(&q, k) + vwx * ep(&wsxo, k) + vox * ep(&osxo, k)) as f32;
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let wid = uuid::Uuid::new_v4();
        crate::db::insert_well(&conn, wid, "MM-WS", None, None, None).unwrap();
        crate::db::insert_standard_curves_as_opened_project(
            &conn,
            wid,
            depth,
            vec![mix("GR"); n],
            vec![rt as f32; n],
            vec![mix("NPHI"); n],
            vec![mix("RHOB"); n],
            vec![mix("DT"); n],
            vec![f32::NAN; n],
        )
        .unwrap();
        let db = Mutex::new(conn);
        let props = FluidProps {
            rw,
            rw_temp_f: 100.0,
            rmf: 0.1,
            rmf_temp_f: 100.0,
            ftemp_f: 100.0,
            m: 2.0,
            n: 2.0,
            mud_type: "WATER".into(),
            rsh: 4.0,
            archie_a: 1.0,
            indonesia_k: 1.0,
            simandoux_c: 1.0,
            phit_sh: 0.1,
            ws_b: 0.0,
            salinity_w_ppm: None,
            salinity_mf_ppm: None,
            alpha_max: 5.0,
            cwb: None,
            cwb_temp_f: None,
        };
        let req = SandiminRequest {
            input_set: None,
            output_set: None,
            custody: crate::workflow::test_run_custody(),
            components: vec![q, wsxo, osxo, wsw, osw],
            tools: vec![
                ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.0264 },
                ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.014 },
                ToolSpec { key: "DT".into(), curve: "DT".into(), sigma: 1.951 },
                ToolSpec { key: "GR".into(), curve: "GR".into(), sigma: 6.0 },
                ToolSpec { key: "CT".into(), curve: "RES_DEEP".into(), sigma: 0.0 },
            ],
            apply_well_ids: vec![wid.to_string()],
            output_prefix: "MM".into(),
            unity: true,
            fluid: Some(props),
            ftemp_curve: None,
            recon_qc: false,
            normalized: false,
            sw_model: SwModel::WaxmanSmits,
            porosity_source: PorositySource::Cec,
            enforce_porosity: true,
            enforce_bndwat: true,
            enforce_water_mud: true,
            sigma_constraint: 0.01,
            zone: None,
            fluid_responses: None,
            neutron_excavation: false,
        };
        let res = run_sandimin(&db, &req, None);
        assert!(res.error.is_none(), "err={:?}", res.error);
        assert!(res.wells[0].rows_solved > 0, "no samples solved");
        let c = db.lock().unwrap();
        let cols = fetch_curve_frame(&c, &wid.to_string(), &["MM_SWE".into(), "MM_PHIE".into()]).unwrap().1;
        let mean = |v: &[f32]| {
            let f: Vec<f32> = v.iter().copied().filter(|x| x.is_finite()).collect();
            assert!(!f.is_empty(), "no finite samples");
            f.iter().sum::<f32>() / f.len() as f32
        };
        let swe = mean(&cols["MM_SWE"]);
        let phie_out = mean(&cols["MM_PHIE"]);
        assert!((swe - sw_true as f32).abs() < 0.02, "post-solve SWE {swe}, want {sw_true}");
        assert!((phie_out - phie as f32).abs() < 0.02, "PHIE {phie_out}, want {phie}");
    }

    #[test]
    fn waxman_smits_shaly_recovers_known_sw() {
        // Shaly-sand round trip that EXERCISES the Qv assembly (Σ v_clay·CEC·ρ / φt), which the clean-sand
        // test above cannot (Qv=0 there). A known clay volume + deep Sw forward-model Rt through the full
        // Waxman-Smits conductivity; the solve must recover Vsh, PHIE and — via B·Qv — the deep Sw. Qv here
        // is hand-assembled longhand, so a factor/φt/zone bug in the solver's qv_num breaks the round trip.
        let q = lib_get("Quartz");
        let clay = lib_get("Illite");
        let wsxo = lib_get("Water Sxo");
        let osxo = lib_get("Oil Sxo");
        let wsw = lib_get("Water Sw");
        let osw = lib_get("Oil Sw");
        let ep = |c: &Component, k: &str| c.endpoints[&k.to_string()];
        let (vq, vcl, vwx, vox) = (0.55, 0.15, 0.15, 0.15); // matrix 0.70, φe 0.30, Vsh 0.15, flushed Sxo 0.5
        let (phie, sw_true, rw): (f64, f64, f64) = (0.30, 0.35, 0.10); // deep Sw; Rw at formation T
        let (m, n): (f64, f64) = (2.0, 2.0);
        // Cw at formation T: rw_temp == ftemp below, so Cw = 1/Rw exactly. t_c from the same ftemp.
        let cw = 1.0 / rw;
        let t_c = (100.0 - 32.0) * 5.0 / 9.0;
        let b = waxman_b(t_c, rw);
        // Qv = v_clay·CEC·ρ_clay / φt (meq/mL), written longhand — independent of the solver's qv_num.
        // φt = φe here (no bound-water component in the model).
        let qv = vcl * clay.cec * ep(&clay, "RHOB") / phie;
        // Forward Ct = φt^m·(Cw·Swt^n + B·Qv·Swt^(n−1)); Rt = 1/Ct.
        let ct = phie.powf(m) * (cw * sw_true.powf(n) + b * qv * sw_true.powf(n - 1.0));
        let rt = 1.0 / ct;

        let nrows = 6usize;
        let depth: Vec<f32> = (0..nrows).map(|i| 2000.0 + i as f32 * 0.5).collect();
        let mix =
            |k: &str| (vq * ep(&q, k) + vcl * ep(&clay, k) + vwx * ep(&wsxo, k) + vox * ep(&osxo, k)) as f32;
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let wid = uuid::Uuid::new_v4();
        crate::db::insert_well(&conn, wid, "MM-WS-SH", None, None, None).unwrap();
        crate::db::insert_standard_curves_as_opened_project(
            &conn,
            wid,
            depth,
            vec![mix("GR"); nrows],
            vec![rt as f32; nrows],
            vec![mix("NPHI"); nrows],
            vec![mix("RHOB"); nrows],
            vec![mix("DT"); nrows],
            vec![f32::NAN; nrows],
        )
        .unwrap();
        let db = Mutex::new(conn);
        let props = FluidProps {
            rw,
            rw_temp_f: 100.0,
            rmf: 0.1,
            rmf_temp_f: 100.0,
            ftemp_f: 100.0,
            m,
            n,
            mud_type: "WATER".into(),
            rsh: 4.0,
            archie_a: 1.0,
            indonesia_k: 1.0,
            simandoux_c: 1.0,
            phit_sh: 0.1,
            ws_b: 0.0,
            salinity_w_ppm: None,
            salinity_mf_ppm: None,
            alpha_max: 5.0,
            cwb: None,
            cwb_temp_f: None,
        };
        let req = SandiminRequest {
            input_set: None,
            output_set: None,
            custody: crate::workflow::test_run_custody(),
            components: vec![q, clay, wsxo, osxo, wsw, osw],
            tools: vec![
                ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.0264 },
                ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.014 },
                ToolSpec { key: "DT".into(), curve: "DT".into(), sigma: 1.951 },
                ToolSpec { key: "GR".into(), curve: "GR".into(), sigma: 6.0 },
                ToolSpec { key: "CT".into(), curve: "RES_DEEP".into(), sigma: 0.0 },
            ],
            apply_well_ids: vec![wid.to_string()],
            output_prefix: "MM".into(),
            unity: true,
            fluid: Some(props),
            ftemp_curve: None,
            recon_qc: false,
            normalized: false,
            sw_model: SwModel::WaxmanSmits,
            porosity_source: PorositySource::Cec,
            enforce_porosity: true,
            enforce_bndwat: true,
            enforce_water_mud: true,
            sigma_constraint: 0.01,
            zone: None,
            fluid_responses: None,
            neutron_excavation: false,
        };
        let res = run_sandimin(&db, &req, None);
        assert!(res.error.is_none(), "err={:?}", res.error);
        assert!(res.wells[0].rows_solved > 0, "no samples solved");
        let c = db.lock().unwrap();
        let cols = fetch_curve_frame(&c, &wid.to_string(), &["MM_SWE".into(), "MM_PHIE".into(), "MM_VSH".into()])
            .unwrap()
            .1;
        let mean = |v: &[f32]| {
            let f: Vec<f32> = v.iter().copied().filter(|x| x.is_finite()).collect();
            assert!(!f.is_empty(), "no finite samples");
            f.iter().sum::<f32>() / f.len() as f32
        };
        let swe = mean(&cols["MM_SWE"]);
        let phie_out = mean(&cols["MM_PHIE"]);
        let vsh_out = mean(&cols["MM_VSH"]);
        // Clay (hence Qv) is recovered, so the excess-conductivity term is real…
        assert!((vsh_out - vcl as f32).abs() < 0.02, "VSH {vsh_out}, want {vcl}");
        // …and Waxman-Smits inverts Rt back to the true deep Sw. An Archie read of the same Rt would be
        // ~0.44 (markedly high), so recovering 0.35 proves B·Qv propagated through qv_num end to end.
        assert!((swe - sw_true as f32).abs() < 0.02, "post-solve SWE {swe}, want {sw_true}");
        assert!((phie_out - phie as f32).abs() < 0.02, "PHIE {phie_out}, want {phie}");
    }

    #[test]
    fn fluid_calc_at_matches_and_moves_with_temperature() {
        let p = FluidProps {
            rw: 0.10,
            rw_temp_f: 77.0,
            rmf: 0.05,
            rmf_temp_f: 70.0,
            ftemp_f: 150.0,
            m: 2.0,
            n: 2.0,
            mud_type: "WATER".into(),
            rsh: 4.0,
            archie_a: 1.0,
            indonesia_k: 1.0,
            simandoux_c: 1.0,
            phit_sh: 0.1,
            ws_b: 0.0,
            salinity_w_ppm: None,
            salinity_mf_ppm: None,
            alpha_max: 5.0,
            cwb: None,
            cwb_temp_f: None,
        };
        // fluid_calc IS fluid_calc_at at p.ftemp_f — bit-identical.
        let base = fluid_calc(&p);
        let same = fluid_calc_at(&p, p.ftemp_f);
        assert_eq!(base.cw, same.cw);
        assert_eq!(base.cmf, same.cmf);
        assert_eq!(base.cbw, same.cbw);
        assert_eq!(base.u_ct, same.u_ct);
        // Hotter formation ⇒ water more conductive (cw, cmf, cbw up); the α expansion and salinities
        // come from the Rw/Rmf sample temperatures, so they do NOT move with formation temperature.
        let hot = fluid_calc_at(&p, 250.0);
        assert!(hot.cw > base.cw, "cw rises with T: {} vs {}", hot.cw, base.cw);
        assert!(hot.cmf > base.cmf, "cmf rises with T");
        assert!(hot.cbw > base.cbw, "cbw rises with T");
        assert_eq!(hot.alpha_u, base.alpha_u, "α is salinity-driven, T-independent");
        assert_eq!(hot.alpha_x, base.alpha_x);
        assert_eq!(hot.salinity_w_ppm, base.salinity_w_ppm);
        assert_eq!(hot.w, base.w);
    }

    /// Shared clean-sand well for the FTEMP-curve integration tests: Rt is forward-modelled through
    /// Archie at `t_forward` °F for a known Sw. Returns (db, well id, components, sw_true).
    #[cfg(test)]
    fn ftemp_test_well(name: &str, t_forward: f64, sw_true: f64) -> (Mutex<Connection>, uuid::Uuid, f64) {
        let q = lib_get("Quartz");
        let wsxo = lib_get("Water Sxo");
        let osxo = lib_get("Oil Sxo");
        let ep = |c: &Component, k: &str| c.endpoints[&k.to_string()];
        let (vq, vwx, vox) = (0.70, 0.15, 0.15);
        let phie: f64 = 0.30;
        let rw_fwd = arps_f(0.10, 77.0, t_forward); // Rw at the forward formation temperature
        let rt = rw_fwd / (phie.powf(2.0) * sw_true.powf(2.0)); // clean sand, a=1, m=n=2
        let nrows = 6usize;
        let depth: Vec<f32> = (0..nrows).map(|i| 2000.0 + i as f32 * 0.5).collect();
        let mix = |k: &str| (vq * ep(&q, k) + vwx * ep(&wsxo, k) + vox * ep(&osxo, k)) as f32;
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let wid = uuid::Uuid::new_v4();
        crate::db::insert_well(&conn, wid, name, None, None, None).unwrap();
        crate::db::insert_standard_curves_as_opened_project(
            &conn,
            wid,
            depth.clone(),
            vec![mix("GR"); nrows],
            vec![rt as f32; nrows],
            vec![mix("NPHI"); nrows],
            vec![mix("RHOB"); nrows],
            vec![mix("DT"); nrows],
            vec![f32::NAN; nrows],
        )
        .unwrap();
        // A constant FTEMP_F curve at the forward temperature, declared in degF as precalc declares
        // the curve of that name - a temperature curve with no declared unit is refused.
        crate::equations::write_computed_curve(&conn, &wid.to_string(), &depth, "FTEMP_F", &vec![t_forward as f32; nrows])
            .unwrap();
        crate::db::declare_curve_units(&conn, &wid.to_string(), &[("FTEMP_F".to_string(), "degF".to_string())])
            .unwrap();
        (Mutex::new(conn), wid, phie)
    }

    #[cfg(test)]
    fn ftemp_req(wid: uuid::Uuid, scalar_ftemp: f64, ftemp_curve: Option<String>) -> SandiminRequest {
        let props = FluidProps {
            rw: 0.10,
            rw_temp_f: 77.0,
            rmf: 0.10,
            rmf_temp_f: 77.0,
            ftemp_f: scalar_ftemp,
            m: 2.0,
            n: 2.0,
            mud_type: "WATER".into(),
            rsh: 4.0,
            archie_a: 1.0,
            indonesia_k: 1.0,
            simandoux_c: 1.0,
            phit_sh: 0.1,
            ws_b: 0.0,
            salinity_w_ppm: None,
            salinity_mf_ppm: None,
            alpha_max: 5.0,
            cwb: None,
            cwb_temp_f: None,
        };
        SandiminRequest {
            input_set: None,
            output_set: None,
            custody: crate::workflow::test_run_custody(),
            components: vec![
                lib_get("Quartz"),
                lib_get("Water Sxo"),
                lib_get("Oil Sxo"),
                lib_get("Water Sw"),
                lib_get("Oil Sw"),
            ],
            tools: vec![
                ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.0264 },
                ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.014 },
                ToolSpec { key: "DT".into(), curve: "DT".into(), sigma: 1.951 },
                ToolSpec { key: "GR".into(), curve: "GR".into(), sigma: 6.0 },
                ToolSpec { key: "CT".into(), curve: "RES_DEEP".into(), sigma: 0.0 },
            ],
            apply_well_ids: vec![wid.to_string()],
            output_prefix: "MM".into(),
            unity: true,
            fluid: Some(props),
            ftemp_curve,
            recon_qc: false,
            normalized: false,
            sw_model: SwModel::ArchieTotal,
            porosity_source: PorositySource::Cec,
            enforce_porosity: true,
            enforce_bndwat: true,
            enforce_water_mud: true,
            sigma_constraint: 0.01,
            zone: None,
            fluid_responses: None,
            neutron_excavation: false,
        }
    }

    #[cfg(test)]
    fn ftemp_mean_swe(db: &Mutex<Connection>, wid: uuid::Uuid, req: &SandiminRequest) -> f32 {
        let res = run_sandimin(db, req, None);
        assert!(res.error.is_none(), "err={:?}", res.error);
        assert!(res.wells[0].rows_solved > 0, "no samples solved");
        let c = db.lock().unwrap();
        let cols = fetch_curve_frame(&c, &wid.to_string(), &["MM_SWE".into()]).unwrap().1;
        let f: Vec<f32> = cols["MM_SWE"].iter().copied().filter(|x| x.is_finite()).collect();
        assert!(!f.is_empty(), "no finite SWE");
        f.iter().sum::<f32>() / f.len() as f32
    }

    #[test]
    fn ftemp_curve_constant_equals_fixed_temperature() {
        // An FTEMP curve equal to the fixed temperature at every depth must reproduce the constant-T
        // run exactly (100 °F is exact in f32, so the per-sample fluid calc is bit-identical). Proves
        // the per-sample path collapses to the reviewed behaviour when temperature is uniform.
        let (db, wid, _phie) = ftemp_test_well("MM-FTEMP-EQ", 100.0, 0.40);
        let without = ftemp_mean_swe(&db, wid, &ftemp_req(wid, 100.0, None));
        let with = ftemp_mean_swe(&db, wid, &ftemp_req(wid, 100.0, Some("FTEMP_F".into())));
        assert_eq!(with, without, "constant FTEMP curve must match the fixed temperature exactly");
    }

    #[test]
    fn ftemp_curve_overrides_scalar_temperature() {
        // Rt is forward-modelled at a HOT formation temperature (200 °F). Reading it back with the
        // FTEMP curve (hot) recovers the true Sw; the fixed COLD scalar (100 °F) reads Sw too high —
        // colder water is more resistive, so the same Rt looks less water-bearing than it is. Confirms
        // the curve is applied and drives Cw the right way.
        let sw_true = 0.40;
        let (db, wid, _phie) = ftemp_test_well("MM-FTEMP-HOT", 200.0, sw_true);
        let with_curve = ftemp_mean_swe(&db, wid, &ftemp_req(wid, 100.0, Some("FTEMP_F".into())));
        let cold_scalar = ftemp_mean_swe(&db, wid, &ftemp_req(wid, 100.0, None));
        assert!((with_curve - sw_true as f32).abs() < 0.02, "FTEMP-curve SWE {with_curve}, want {sw_true}");
        assert!(cold_scalar > with_curve + 0.10, "cold fixed T over-reads Sw: {cold_scalar} vs {with_curve}");
    }

    #[test]
    fn ftemp_curve_out_of_range_falls_back() {
        // FTEMP samples outside the sane window — null sentinels below the floor (−999.25) OR above the
        // ceiling (9999) — must be ignored so the sample reverts to the fixed temperature. Selecting the
        // curve then can't corrupt a well whose temperature column is all bad data. Rt is forward-modelled
        // at the scalar 100 °F, so the fallback recovers the same Sw as running with no curve at all.
        let (db, wid, _phie) = ftemp_test_well("MM-FTEMP-NULL", 100.0, 0.40);
        {
            let c = db.lock().unwrap();
            let depth: Vec<f32> = (0..6).map(|i| 2000.0 + i as f32 * 0.5).collect();
            let vals: Vec<f32> = (0..6).map(|i| if i % 2 == 0 { 9999.0 } else { -999.25 }).collect();
            crate::equations::write_computed_curve(&c, &wid.to_string(), &depth, "FTEMP_F", &vals).unwrap();
        }
        let with = ftemp_mean_swe(&db, wid, &ftemp_req(wid, 100.0, Some("FTEMP_F".into())));
        let without = ftemp_mean_swe(&db, wid, &ftemp_req(wid, 100.0, None));
        assert_eq!(with, without, "out-of-range FTEMP samples must fall back to the fixed temperature");
    }

    #[test]
    fn ftemp_curve_recon_qc_decomposition_holds() {
        // Under an FTEMP curve the per-tool RECON decomposition must still satisfy Σ DIF²/n_tools = RECON²
        // — the conductivity tool's DIF has to be rebuilt from the per-sample (hot) row, not the static
        // constant-T row. The model is over-determined (dof = 2), so residuals are real; a decomposition
        // that used the wrong CT row would break the identity. Forward Rt is at 200 °F, scalar is 100 °F.
        let (db, wid, _phie) = ftemp_test_well("MM-FTEMP-RQC", 200.0, 0.40);
        let mut req = ftemp_req(wid, 100.0, Some("FTEMP_F".into()));
        req.recon_qc = true;
        let res = run_sandimin(&db, &req, None);
        assert!(res.error.is_none(), "err={:?}", res.error);
        let c = db.lock().unwrap();
        let dif_names = ["MM_RHOB_DIF", "MM_NPHI_DIF", "MM_DT_DIF", "MM_GR_DIF", "MM_CT_DIF"];
        let mut names: Vec<String> = vec!["MM_RECON".into()];
        names.extend(dif_names.iter().map(|s| s.to_string()));
        let cols = fetch_curve_frame(&c, &wid.to_string(), &names).unwrap().1;
        let n_tools = dif_names.len() as f64;
        let mut checked = 0;
        for i in 0..cols["MM_RECON"].len() {
            let recon = cols["MM_RECON"][i] as f64;
            if !recon.is_finite() {
                continue;
            }
            let ssq: f64 = dif_names
                .iter()
                .map(|k| {
                    let d = cols[*k][i] as f64;
                    d * d
                })
                .sum();
            assert!(
                (ssq / n_tools - recon * recon).abs() < 1e-4,
                "sample {i}: Σdif²/n = {} vs RECON² = {}",
                ssq / n_tools,
                recon * recon
            );
            checked += 1;
        }
        assert!(checked > 0, "no finite RECON samples checked");
    }
    /// AUDIT-2026-08-20 finding 11. The shared conductivity root has a `g(0) > 0` arm that is
    /// reachable at EXACTLY n = 1 (above it `Swt^(n-1) -> 0` kills the offset; Rust's 0^0 = 1
    /// leaves it standing). It means the clay term alone conducts more than the rock measures -
    /// no root in [0, 1] - and it used to return SWT = 0.0: a hundred per cent hydrocarbon,
    /// written as an ordinary curve, from the exact condition that evidences an over-estimated
    /// Qv rather than a pay leg.
    ///
    /// Pinned from BOTH sides, because the obvious over-correction - refusing n = 1 outright -
    /// passes the first half and blanks whole legal curves. n = 1 sits inside every declared
    /// N range, so a wet zone and an ordinary shaly-sand answer at n = 1 must both survive.
    #[test]
    fn a_conductivity_root_with_no_solution_refuses_instead_of_reporting_all_hydrocarbon() {
        // Rw = 1 ohm.m (Cw = 1 mho/m), phit = 0.20, m = 2, B.Qv = 2.0 mho/m - a heavily shaly
        // interval. a.Ct/phit^m is then 25.Ct, so Rt alone decides which arm fires.
        let ws = |rt: f64| sw_waxman_smits(rt, 0.20, 2.0, 1.0, 1.0, 2.0, 1.0);

        // A - Rt = 20: the rock measures 25 x 0.05 = 1.25 against a clay term of 2.0. The model
        // has broken down; the honest answer is MISSING, not zero water.
        assert!(
            ws(20.0).is_nan(),
            "an excess-conductivity term above the measured conductivity has no root in [0, 1] and must refuse, not report all hydrocarbon; got {}",
            ws(20.0)
        );

        // B - Rt = 0.5: an ordinary WET zone. Every saturation model clamps here and so must this
        // one - refusing n = 1 wholesale would blank it.
        assert!(
            (ws(0.5) - 1.0).abs() < 1e-9,
            "a wet zone at n = 1 must still read Swt = 1, got {}",
            ws(0.5)
        );

        // C - Rt = 10: rhs = 2.5, so Swt = (2.5 - 2.0)/1.0 = 0.5 exactly. The ordinary interior
        // answer at n = 1 must be untouched.
        assert!(
            (ws(10.0) - 0.5).abs() < 1e-9,
            "the ordinary root at n = 1 must be unchanged, got {}",
            ws(10.0)
        );
    }

    /// Pins the temperature-curve contract from both sides.
    ///
    /// The same formation temperature is offered three ways: declared in degF, declared in degC,
    /// and with no unit. The two declared curves must give the SAME saturation, and that
    /// saturation must differ from the fixed-temperature run, or "equal" would also be satisfied
    /// by a solver that ignored the curve altogether. The curve with no unit must fail the well
    /// by name instead of being read as degF, which is what it did before: a delivered FTEMP that
    /// the import had converted to degC was taken as degF and moved Sw with nothing to show it.
    #[test]
    fn a_temperature_curve_is_read_in_its_declared_unit_and_one_without_a_unit_is_refused() {
        let q = lib_get("Quartz");
        let wsxo = lib_get("Water Sxo");
        let osxo = lib_get("Oil Sxo");
        let wsw = lib_get("Water Sw");
        let osw = lib_get("Oil Sw");
        let ep = |c: &Component, k: &str| c.endpoints[&k.to_string()];
        let (vq, vwx, vox) = (0.70, 0.15, 0.15);
        let n = 6usize;
        let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
        let mix = |k: &str| (vq * ep(&q, k) + vwx * ep(&wsxo, k) + vox * ep(&osxo, k)) as f32;
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let wid = uuid::Uuid::new_v4();
        let well = wid.to_string();
        crate::db::insert_well(&conn, wid, "MM-TEMP", None, None, None).unwrap();
        crate::db::insert_standard_curves_as_opened_project(
            &conn,
            wid,
            depth.clone(),
            vec![mix("GR"); n],
            vec![8.0; n],
            vec![mix("NPHI"); n],
            vec![mix("RHOB"); n],
            vec![mix("DT"); n],
            vec![f32::NAN; n],
        )
        .unwrap();
        // 200 degF is 93.33 degC: one temperature, three declarations.
        let deg_f = vec![200.0f32; n];
        let deg_c = vec![(200.0f32 - 32.0) * 5.0 / 9.0; n];
        crate::equations::write_computed_curves_batch(
            &conn,
            &well,
            &depth,
            &[("T_DEGF", &deg_f[..]), ("T_DEGC", &deg_c[..]), ("T_NOUNIT", &deg_f[..])],
        )
        .unwrap();
        crate::db::declare_curve_units(
            &conn,
            &well,
            &[("T_DEGF".to_string(), "degF".to_string()), ("T_DEGC".to_string(), "DEGC".to_string())],
        )
        .unwrap();
        let db = Mutex::new(conn);

        let props = FluidProps {
            rw: 0.10,
            rw_temp_f: 100.0,
            rmf: 0.1,
            rmf_temp_f: 100.0,
            ftemp_f: 100.0,
            m: 2.0,
            n: 2.0,
            mud_type: "WATER".into(),
            rsh: 4.0,
            archie_a: 1.0,
            indonesia_k: 1.0,
            simandoux_c: 1.0,
            phit_sh: 0.1,
            ws_b: 0.0,
            salinity_w_ppm: None,
            salinity_mf_ppm: None,
            alpha_max: 5.0,
            cwb: None,
            cwb_temp_f: None,
        };
        let run = |curve: Option<&str>| -> SandiminResult {
            run_sandimin(
                &db,
                &SandiminRequest {
                    input_set: None,
                    output_set: None,
                    custody: crate::workflow::test_run_custody(),
                    components: vec![q.clone(), wsxo.clone(), osxo.clone(), wsw.clone(), osw.clone()],
                    tools: vec![
                        ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.0264 },
                        ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.014 },
                        ToolSpec { key: "DT".into(), curve: "DT".into(), sigma: 1.951 },
                        ToolSpec { key: "GR".into(), curve: "GR".into(), sigma: 6.0 },
                        ToolSpec { key: "CT".into(), curve: "RES_DEEP".into(), sigma: 0.0 },
                    ],
                    apply_well_ids: vec![well.clone()],
                    output_prefix: "MM".into(),
                    unity: true,
                    fluid: Some(props.clone()),
                    ftemp_curve: curve.map(str::to_string),
                    recon_qc: false,
                    normalized: false,
                    sw_model: SwModel::Indonesia,
                    porosity_source: PorositySource::Cec,
                    enforce_porosity: true,
                    enforce_bndwat: true,
                    enforce_water_mud: true,
                    sigma_constraint: 0.01,
                    zone: None,
                    fluid_responses: None,
                    neutron_excavation: false,
                },
                None,
            )
        };
        let mean_swe = |label: &str, res: &SandiminResult| -> f32 {
            assert!(res.error.is_none(), "{label}: {:?}", res.error);
            assert!(res.wells[0].error.is_none(), "{label}: {:?}", res.wells[0].error);
            let c = db.lock().unwrap();
            let cols = fetch_curve_frame(&c, &well, &["MM_SWE".to_string()]).unwrap().1;
            let finite: Vec<f32> = cols["MM_SWE"].iter().copied().filter(|v| v.is_finite()).collect();
            assert!(!finite.is_empty(), "{label}: no finite SWE");
            finite.iter().sum::<f32>() / finite.len() as f32
        };

        let fixed = mean_swe("fixed temperature", &run(None));
        let in_f = mean_swe("curve declared in degF", &run(Some("T_DEGF")));
        let in_c = mean_swe("curve declared in degC", &run(Some("T_DEGC")));
        assert!(
            (in_f - in_c).abs() < 1e-4,
            "one temperature declared in degF and in degC must give one saturation: {in_f} against {in_c}"
        );
        assert!(
            (in_f - fixed).abs() > 0.03,
            "the curve must actually be used - 200 degF against the fixed 100 degF left SWE at {in_f} against {fixed}"
        );

        let refused = run(Some("T_NOUNIT"));
        let message = refused.wells[0].error.clone().unwrap_or_default();
        assert_eq!(refused.wells[0].rows_solved, 0, "a curve with no unit must not be solved on");
        assert!(message.contains("has no declared unit"), "refusal must name the condition, got: {message}");
        assert!(message.contains("FTEMP curve"), "refusal must name the control to fix it in, got: {message}");
    }

    /// One oil sand for the two oil-base mud tests: quartz 0.80, porosity 0.20, half of it water in
    /// BOTH zones. `RES_DEEP` is the deep resistivity that sand gives (10 ohm.m at Rw 0.10).
    /// `RXO_LOW` and `RXO_HIGH` are flushed-zone readings that ask for more and for less water
    /// than the unflushed zone holds. The filtrate is fresh (Rmf 0.40, four times Rw), the usual
    /// water-base case. Returns the mean (PHIT, SWT, SXOT) of a linear dual-water run.
    fn oil_sand_run(mud: &str, cxo_curve: &str, mud_rule: bool) -> (f32, f32, f32) {
        let q = lib_get("Quartz");
        let wsxo = lib_get("Water Sxo");
        let osxo = lib_get("Oil Sxo");
        let wsw = lib_get("Water Sw");
        let osw = lib_get("Oil Sw");
        let ep = |c: &Component, k: &str| c.endpoints[&k.to_string()];
        let n = 6usize;
        let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
        let mix = |k: &str| (0.80 * ep(&q, k) + 0.10 * ep(&wsxo, k) + 0.10 * ep(&osxo, k)) as f32;
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let wid = uuid::Uuid::new_v4();
        let well = wid.to_string();
        crate::db::insert_well(&conn, wid, "MM-OBM", None, None, None).unwrap();
        crate::db::insert_standard_curves_as_opened_project(
            &conn,
            wid,
            depth.clone(),
            vec![mix("GR"); n],
            vec![10.0; n],
            vec![mix("NPHI"); n],
            vec![mix("RHOB"); n],
            vec![mix("DT"); n],
            vec![f32::NAN; n],
        )
        .unwrap();
        let (low, high) = (vec![2.5f32; n], vec![40.0f32; n]);
        crate::equations::write_computed_curves_batch(&conn, &well, &depth, &[("RXO_LOW", &low[..]), ("RXO_HIGH", &high[..])])
            .unwrap();
        let db = Mutex::new(conn);
        let res = run_sandimin(
            &db,
            &SandiminRequest {
                input_set: None,
                output_set: None,
                custody: crate::workflow::test_run_custody(),
                components: vec![q, wsxo, osxo, wsw, osw],
                tools: vec![
                    ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.0264 },
                    ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.014 },
                    ToolSpec { key: "DT".into(), curve: "DT".into(), sigma: 1.951 },
                    ToolSpec { key: "GR".into(), curve: "GR".into(), sigma: 6.0 },
                    ToolSpec { key: "CT".into(), curve: "RES_DEEP".into(), sigma: 0.0 },
                    ToolSpec { key: "CXO".into(), curve: cxo_curve.into(), sigma: 0.0 },
                ],
                apply_well_ids: vec![well.clone()],
                output_prefix: "MM".into(),
                unity: true,
                fluid: Some(FluidProps {
                    rw: 0.10,
                    rw_temp_f: 100.0,
                    rmf: 0.40,
                    rmf_temp_f: 100.0,
                    ftemp_f: 100.0,
                    m: 2.0,
                    n: 2.0,
                    mud_type: mud.into(),
                    rsh: 4.0,
                    archie_a: 1.0,
                    indonesia_k: 1.0,
                    simandoux_c: 1.0,
                    phit_sh: 0.1,
                    ws_b: 0.0,
                    salinity_w_ppm: None,
                    salinity_mf_ppm: None,
                    alpha_max: 5.0,
                    cwb: None,
                    cwb_temp_f: None,
                }),
                ftemp_curve: None,
                recon_qc: false,
                normalized: false,
                sw_model: SwModel::LinearDw,
                porosity_source: PorositySource::Cec,
                enforce_porosity: true,
                enforce_bndwat: true,
                enforce_water_mud: mud_rule,
                sigma_constraint: 0.01,
                zone: None,
                fluid_responses: None,
                neutron_excavation: false,
            },
            None,
        );
        assert!(res.error.is_none(), "{mud} / {cxo_curve}: {:?}", res.error);
        assert!(res.wells[0].error.is_none(), "{mud} / {cxo_curve}: {:?}", res.wells[0].error);
        let c = db.lock().unwrap();
        let names = ["MM_PHIT".to_string(), "MM_SWT".to_string(), "MM_SXOT".to_string()];
        let cols = fetch_curve_frame(&c, &well, &names).unwrap().1;
        let mean = |k: &str| {
            let v: Vec<f32> = cols[k].iter().copied().filter(|x| x.is_finite()).collect();
            assert!(!v.is_empty(), "{mud} / {cxo_curve}: no finite {k}");
            v.iter().sum::<f32>() / v.len() as f32
        };
        (mean("MM_PHIT"), mean("MM_SWT"), mean("MM_SXOT"))
    }

    /// Under oil-base mud no water filtrate invades, so the water in the flushed zone IS the
    /// formation water and the filtrate resistivity does not apply (docs/multimin_ref_spec.md F2).
    /// A study with no Rxo tool feeds the deep resistivity to both conductivity tools; that one
    /// reading must then give one water saturation in both zones. Pinned from both sides: the same
    /// inputs under water-base mud still use the filtrate, so a version that always took the
    /// formation water fails the second half and one that always took the filtrate fails the first.
    #[test]
    fn under_oil_base_mud_the_flushed_zone_water_is_the_formation_water() {
        let (phit, swt, sxot) = oil_sand_run("OIL", "RES_DEEP", true);
        assert!((phit - 0.20).abs() < 0.01, "oil-base mud: PHIT {phit}, the sand has 0.20");
        assert!((swt - 0.50).abs() < 0.03, "oil-base mud: SWT {swt}, the sand has 0.50");
        assert!((sxot - swt).abs() < 0.02, "one resistivity and one water must give one saturation: SXOT {sxot}, SWT {swt}");

        let (_, swt_w, sxot_w) = oil_sand_run("WATER", "RES_DEEP", true);
        assert!((swt_w - swt).abs() < 0.03, "the unflushed zone never sees the filtrate: SWT {swt_w} against {swt}");
        assert!(sxot_w - sxot > 0.10, "water-base mud must still use the filtrate: SXOT {sxot_w} against {sxot} under oil-base mud");
    }

    /// The mud rule mirrors with the mud (docs/multimin_ref_spec.md E): under oil-base mud the
    /// flushed zone cannot hold MORE water than the unflushed zone. A flushed-zone reading that
    /// asks for more is pulled back only with the rule on; one that asks for less is left alone,
    /// which is the half that fails if the water-base direction were applied to every mud.
    #[test]
    fn under_oil_base_mud_the_flushed_zone_cannot_hold_more_water_than_the_unflushed_zone() {
        let (_, swt_on, sxot_on) = oil_sand_run("OIL", "RXO_LOW", true);
        let (_, swt_off, sxot_off) = oil_sand_run("OIL", "RXO_LOW", false);
        assert!(sxot_off - swt_off > 0.10, "without the rule the reading puts more water in the flushed zone: SXOT {sxot_off}, SWT {swt_off}");
        // The pull is a soft row (sigma 0.01), so the two meet closely, not exactly.
        assert!(sxot_on - swt_on < 0.05, "with the rule the flushed zone is pulled back to the unflushed zone's water: SXOT {sxot_on}, SWT {swt_on}");

        let less_on = oil_sand_run("OIL", "RXO_HIGH", true);
        let less_off = oil_sand_run("OIL", "RXO_HIGH", false);
        assert!(less_on.1 - less_on.2 > 0.10, "this reading must put less water in the flushed zone: SWT {}, SXOT {}", less_on.1, less_on.2);
        assert_eq!(less_on, less_off, "less water in the flushed zone is allowed under oil-base mud, so the rule must not act");
    }

    /// Pins the zone-run contract from every side it could be got wrong.
    ///
    /// A whole-well run with one model, then a zone run with another. Inside the zone the answer
    /// must be exactly what the second model gives on its own (checked against a whole-well run of
    /// that model on an identical twin well), so a zone run is a real solve and not a copy.
    /// Outside the zone every sample must be bit-for-bit what the first run left, so a zone run
    /// cannot disturb the rest of the well. A volume the second model does not have is cleared
    /// inside the zone and nowhere else, or the two models' lithologies would stack. A volume only
    /// the second model has exists inside the zone alone. And a zone the well does not have is
    /// refused by name instead of quietly becoming the whole well.
    #[test]
    fn a_zone_run_solves_inside_the_zone_and_leaves_every_other_sample_as_it_was() {
        let quartz = lib_get("Quartz");
        let calcite = lib_get("Calcite");
        let illite = lib_get("Illite");
        let mut water = lib_get("Water Sxo");
        water.zone = String::new();

        let n = 40usize;
        let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let (well, twin) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        for (id, name) in [(well, "MM-ZONE"), (twin, "MM-ZONE-TWIN")] {
            crate::db::insert_well(&conn, id, name, None, None, None).unwrap();
            crate::db::insert_standard_curves_as_opened_project(
                &conn,
                id,
                depth.clone(),
                (0..n).map(|i| 40.0 + i as f32).collect(),
                vec![2.0; n],
                (0..n).map(|i| 0.15 + 0.002 * i as f32).collect(),
                (0..n).map(|i| 2.50 - 0.004 * i as f32).collect(),
                vec![80.0; n],
                vec![f32::NAN; n],
            )
            .unwrap();
        }
        // Zone [2005, 2010): ten samples, top inclusive and base exclusive.
        crate::db::upsert_md_zone(&conn, &well.to_string(), "Sand A", 2005.0, 2010.0).unwrap();
        let in_zone: Vec<bool> = depth.iter().map(|d| *d >= 2005.0 && *d < 2010.0).collect();
        assert_eq!(in_zone.iter().filter(|x| **x).count(), 10);
        let db = Mutex::new(conn);

        let run = |id: uuid::Uuid, comps: Vec<Component>, zone: Option<&str>| -> SandiminResult {
            run_sandimin(
                &db,
                &SandiminRequest {
                    input_set: None,
                    output_set: None,
                    custody: crate::workflow::test_run_custody(),
                    components: comps,
                    tools: vec![
                        ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.03 },
                        ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.03 },
                        ToolSpec { key: "DT".into(), curve: "DT".into(), sigma: 2.0 },
                        ToolSpec { key: "GR".into(), curve: "GR".into(), sigma: 6.0 },
                    ],
                    apply_well_ids: vec![id.to_string()],
                    output_prefix: "MM".into(),
                    unity: true,
                    fluid: None,
                    ftemp_curve: None,
                    recon_qc: false,
                    normalized: false,
                    sw_model: SwModel::LinearDw,
                    porosity_source: PorositySource::Cec,
                    enforce_porosity: true,
                    enforce_bndwat: true,
                    enforce_water_mud: true,
                    sigma_constraint: 0.01,
                    zone: zone.map(str::to_string),
                    fluid_responses: None,
                    neutron_excavation: false,
                },
                None,
            )
        };
        let read = |id: uuid::Uuid, name: &str| -> Vec<f32> {
            let c = db.lock().unwrap();
            fetch_curve_frame(&c, &id.to_string(), &[name.to_string()]).unwrap().1[name].clone()
        };
        let bits = |v: &[f32]| -> Vec<u32> { v.iter().map(|x| x.to_bits()).collect() };

        let model_a = || vec![quartz.clone(), illite.clone(), water.clone()];
        let model_b = || vec![calcite.clone(), illite.clone(), water.clone()];

        // 1. The whole well with model A.
        let first = run(well, model_a(), None);
        assert!(first.error.is_none() && first.wells[0].error.is_none(), "{:?}", first.wells[0].error);
        assert!(first.zone_note.is_none(), "a whole-well run carries no zone note");
        let (quartz_a, illite_a, phie_a) = (read(well, "VOL_QUARTZ"), read(well, "VOL_ILLITE"), read(well, "MM_PHIE"));
        assert!(quartz_a.iter().all(|v| v.is_finite()), "model A solves the whole well");

        // 2. Model B on the zone only (the name is matched without regard to case).
        let second = run(well, model_b(), Some("sand a"));
        assert!(second.error.is_none() && second.wells[0].error.is_none(), "{:?}", second.wells[0].error);
        assert_eq!(second.wells[0].rows_solved, 10, "only the zone's samples are solved");
        let (quartz_z, illite_z, phie_z, calcite_z) =
            (read(well, "VOL_QUARTZ"), read(well, "VOL_ILLITE"), read(well, "MM_PHIE"), read(well, "VOL_CALCITE"));

        // The reference for "inside": model B on an identical well, whole well.
        let reference = run(twin, model_b(), None);
        assert!(reference.error.is_none() && reference.wells[0].error.is_none());
        let (illite_b, phie_b, calcite_b) = (read(twin, "VOL_ILLITE"), read(twin, "MM_PHIE"), read(twin, "VOL_CALCITE"));

        for i in 0..n {
            if in_zone[i] {
                assert_eq!(illite_z[i].to_bits(), illite_b[i].to_bits(), "inside the zone the answer is model B's, sample {i}");
                assert_eq!(phie_z[i].to_bits(), phie_b[i].to_bits(), "sample {i}");
                assert_eq!(calcite_z[i].to_bits(), calcite_b[i].to_bits(), "sample {i}");
                assert!(quartz_z[i].is_nan(), "model B has no quartz, so model A's quartz is cleared inside the zone, sample {i}");
            } else {
                assert!(calcite_z[i].is_nan(), "calcite exists only where model B ran, sample {i}");
            }
        }
        let outside = |v: &[f32]| -> Vec<f32> { v.iter().zip(&in_zone).filter(|(_, z)| !**z).map(|(x, _)| *x).collect() };
        assert_eq!(bits(&outside(&quartz_z)), bits(&outside(&quartz_a)), "outside the zone quartz is untouched");
        assert_eq!(bits(&outside(&illite_z)), bits(&outside(&illite_a)), "outside the zone illite is untouched");
        assert_eq!(bits(&outside(&phie_z)), bits(&outside(&phie_a)), "outside the zone PHIE is untouched");
        // Guard against a vacuous pass: the two models must actually disagree inside the zone.
        assert!(
            (0..n).any(|i| in_zone[i] && illite_z[i].to_bits() != illite_a[i].to_bits()),
            "model B must give a different illite from model A inside the zone, or this test proves nothing"
        );
        let note = second.zone_note.clone().unwrap_or_default();
        assert!(note.contains("Sand A") || note.contains("sand a"), "the note names the zone: {note}");
        assert!(note.contains("VOL_QUARTZ"), "the note lists the curve it cleared: {note}");

        // 3. A zone this well does not have is refused, and nothing is solved.
        let refused = run(well, model_b(), Some("No Such Zone"));
        let message = refused.wells[0].error.clone().unwrap_or_default();
        assert_eq!(refused.wells[0].rows_solved, 0);
        assert!(message.contains("has no zone named"), "refusal names the condition: {message}");
        assert_eq!(bits(&read(well, "VOL_ILLITE")), bits(&illite_z), "a refused zone run writes nothing");
    }
    fn live_oil_props(mud: &str) -> FluidProps {
        FluidProps {
            rw: 0.10,
            rw_temp_f: 100.0,
            rmf: 0.40,
            rmf_temp_f: 100.0,
            ftemp_f: 220.0,
            m: 2.0,
            n: 2.0,
            mud_type: mud.into(),
            rsh: 4.0,
            archie_a: 1.0,
            indonesia_k: 1.0,
            simandoux_c: 1.0,
            phit_sh: 0.1,
            ws_b: 0.0,
            salinity_w_ppm: None,
            salinity_mf_ppm: None,
            alpha_max: 5.0,
            cwb: None,
            cwb_temp_f: None,
        }
    }

    /// A clean oil sand at 220 degF and 3500 psi drilled with oil-base mud: quartz 0.80, porosity
    /// 0.20, half of it oil. Its density and neutron logs are built from what water and a 35 degAPI
    /// oil REALLY read there, so the typed library endpoints (water 1.00, oil 0.80) are wrong for
    /// it by construction. `pressure_curve` is `(values in the curve's own unit, declared unit)`.
    /// Returns the result and the mean PHIT of the solved samples.
    fn live_oil_sand(
        responses: Option<FluidResponseCalc>,
        pressure_curve: Option<(f32, Option<&str>)>,
    ) -> (SandiminResult, f32) {
        let props = live_oil_props("OIL");
        let fc = fluid_calc(&props);
        let water = crate::fluidprops::water(fc.salinity_w_ppm, 220.0, 3500.0);
        let oil = crate::fluidprops::oil(35.0, 0.7, 220.0, 3500.0);
        let q = lib_get("Quartz");
        let wsxo = lib_get("Water Sxo");
        let osxo = lib_get("Oil Sxo");
        let ep = |c: &Component, k: &str| c.endpoints[&k.to_string()];
        let typed = |k: &str| (0.80 * ep(&q, k) + 0.10 * ep(&wsxo, k) + 0.10 * ep(&osxo, k)) as f32;
        let rhob = (0.80 * ep(&q, "RHOB") + 0.10 * water.rho_tool + 0.10 * oil.rho_tool) as f32;
        let nphi = (0.80 * ep(&q, "NPHI") + 0.10 * water.hi + 0.10 * oil.hi) as f32;
        // Archie at Sw 0.5 in 0.20 porosity, with the water resistivity at formation temperature.
        let rt = (arps_f(props.rw, props.rw_temp_f, props.ftemp_f) / (0.04 * 0.25)) as f32;
        let n = 6usize;
        let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let wid = uuid::Uuid::new_v4();
        let well = wid.to_string();
        crate::db::insert_well(&conn, wid, "MM-LIVE", None, None, None).unwrap();
        crate::db::insert_standard_curves_as_opened_project(
            &conn,
            wid,
            depth.clone(),
            vec![typed("GR"); n],
            vec![rt; n],
            vec![nphi; n],
            vec![rhob; n],
            vec![typed("DT"); n],
            vec![f32::NAN; n],
        )
        .unwrap();
        if let Some((value, unit)) = pressure_curve {
            let column = vec![value; n];
            crate::equations::write_computed_curves_batch(&conn, &well, &depth, &[("FPRESS_T", &column[..])]).unwrap();
            if let Some(unit) = unit {
                crate::db::declare_curve_units(&conn, &well, &[("FPRESS_T".to_string(), unit.to_string())]).unwrap();
            }
        }
        let db = Mutex::new(conn);
        let res = run_sandimin(
            &db,
            &SandiminRequest {
                input_set: None,
                output_set: None,
                custody: crate::workflow::test_run_custody(),
                components: vec![q, wsxo, osxo, lib_get("Water Sw"), lib_get("Oil Sw")],
                tools: vec![
                    ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.0264 },
                    ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.014 },
                    ToolSpec { key: "DT".into(), curve: "DT".into(), sigma: 1.951 },
                    ToolSpec { key: "GR".into(), curve: "GR".into(), sigma: 6.0 },
                    ToolSpec { key: "CT".into(), curve: "RES_DEEP".into(), sigma: 0.0 },
                    ToolSpec { key: "CXO".into(), curve: "RES_DEEP".into(), sigma: 0.0 },
                ],
                apply_well_ids: vec![well.clone()],
                output_prefix: "MM".into(),
                unity: true,
                fluid: Some(props),
                ftemp_curve: None,
                recon_qc: false,
                normalized: false,
                sw_model: SwModel::LinearDw,
                porosity_source: PorositySource::Cec,
                enforce_porosity: true,
                enforce_bndwat: true,
                enforce_water_mud: true,
                sigma_constraint: 0.01,
                zone: None,
                fluid_responses: responses,
                neutron_excavation: false,
            },
            None,
        );
        let c = db.lock().unwrap();
        let phit: Vec<f32> = fetch_curve_frame(&c, &well, &["MM_PHIT".to_string()])
            .map(|frame| frame.1["MM_PHIT"].iter().copied().filter(|x| x.is_finite()).collect())
            .unwrap_or_default();
        let mean = if phit.is_empty() { f32::NAN } else { phit.iter().sum::<f32>() / phit.len() as f32 };
        (res, mean)
    }

    fn live_oil_calc(pressure_psi: f64, curve: Option<&str>) -> FluidResponseCalc {
        FluidResponseCalc { pressure_psi, pressure_curve: curve.map(str::to_string), oil_api: Some(35.0), gas_sg: Some(0.7) }
    }

    /// With Compute fluid responses on, the density and neutron endpoints of the fluids come from
    /// temperature, pressure, salinity and gravity, and the typed ones are not read
    /// (docs/multimin_ref_spec.md F3). Pinned from both sides on one sand: computed, the model
    /// rebuilds its own logs exactly and returns the porosity they were made with; typed, the same
    /// logs cannot be rebuilt and the porosity moves. A run that ignored the switch fails the first
    /// half and one that always computed fails the second. The misfit is the sharp half - the sonic
    /// and the two resistivities hold porosity near the truth whatever the fluid endpoints are.
    #[test]
    fn computed_fluid_responses_replace_the_typed_fluid_endpoints() {
        let (computed, phit) = live_oil_sand(Some(live_oil_calc(3500.0, None)), None);
        assert!(computed.error.is_none() && computed.wells[0].error.is_none(), "{:?} {:?}", computed.error, computed.wells[0].error);
        assert!((phit - 0.20).abs() < 1e-4, "computed responses: PHIT {phit}, the sand has 0.20");
        assert!(computed.wells[0].mean_recon < 1e-3, "computed responses must rebuild the logs: misfit {}", computed.wells[0].mean_recon);
        let note = computed.fluid_response_note.clone().unwrap_or_default();
        assert!(note.contains("oil density") && note.contains("3500 psi"), "the run says what it computed: {note}");

        let (typed, phit_typed) = live_oil_sand(None, None);
        assert!(typed.error.is_none() && typed.wells[0].error.is_none());
        assert!(typed.wells[0].mean_recon > 0.1, "typed endpoints cannot rebuild this sand's logs: misfit {}", typed.wells[0].mean_recon);
        assert!((phit_typed - 0.20).abs() > 0.001, "typed endpoints must misread this sand: PHIT {phit_typed}");
        assert!(typed.fluid_response_note.is_none(), "a run on typed endpoints carries no computed-response note");
    }

    /// The pressure curve wins over the fixed pressure and is read in its declared unit. The fixed
    /// pressure here is deliberately wrong (500 psi), so the right porosity comes back only when
    /// the curve is read AND converted: the same 3500 psi declared in psi and in kPa must agree,
    /// the wrong fixed pressure alone must not, and a curve with no unit fails the well by name.
    #[test]
    fn a_pressure_curve_is_read_in_its_declared_unit_and_one_without_a_unit_is_refused() {
        let wrong_fixed = || Some(live_oil_calc(500.0, Some("FPRESS_T")));
        let (psi_run, in_psi) = live_oil_sand(wrong_fixed(), Some((3500.0, Some("psi"))));
        let (kpa_run, in_kpa) = live_oil_sand(wrong_fixed(), Some((3500.0 * 6.894757, Some("kPa"))));
        assert!((in_psi - 0.20).abs() < 1e-4, "curve in psi: PHIT {in_psi}");
        assert!(psi_run.wells[0].mean_recon < 1e-3, "curve in psi: misfit {}", psi_run.wells[0].mean_recon);
        assert!((in_kpa - in_psi).abs() < 1e-5, "one pressure in psi and in kPa must give one porosity: {in_kpa} against {in_psi}");
        assert!(kpa_run.wells[0].mean_recon < 1e-3, "curve in kPa: misfit {}", kpa_run.wells[0].mean_recon);

        let (fixed_only, _) = live_oil_sand(Some(live_oil_calc(500.0, None)), None);
        assert!(fixed_only.wells[0].mean_recon > 0.1, "500 psi is the wrong pressure for this sand, so its logs cannot be rebuilt: misfit {}", fixed_only.wells[0].mean_recon);

        let (refused, _) = live_oil_sand(wrong_fixed(), Some((3500.0, None)));
        let message = refused.wells[0].error.clone().unwrap_or_default();
        assert_eq!(refused.wells[0].rows_solved, 0, "a curve with no unit must not be solved on");
        assert!(message.contains("has no declared unit"), "refusal must name the condition, got: {message}");
    }

    /// Nothing a computed response depends on is assumed: a missing pressure, oil gravity or gas
    /// gravity stops the run by name before any well is read.
    #[test]
    fn computed_fluid_responses_refuse_a_missing_pressure_or_gravity_by_name() {
        let refusal = |calc: FluidResponseCalc| live_oil_sand(Some(calc), None).0.error.unwrap_or_default();
        let no_pressure = refusal(live_oil_calc(0.0, None));
        assert!(no_pressure.contains("Formation pressure (psi) is blank"), "{no_pressure}");
        let no_api = refusal(FluidResponseCalc { oil_api: None, ..live_oil_calc(3500.0, None) });
        assert!(no_api.contains("Oil gravity (degAPI) is blank"), "{no_api}");
        let no_gas = refusal(FluidResponseCalc { gas_sg: None, ..live_oil_calc(3500.0, None) });
        assert!(no_gas.contains("Gas gravity (air = 1) is blank"), "{no_gas}");
    }

    /// Which water the nuclear tools read follows the mud and the model. Under water-base mud the
    /// flushed zone holds filtrate, under oil-base mud formation water - here the filtrate is four
    /// times fresher than the formation water, so the two must give different densities. A shared
    /// bound water is flushed-zone water when the model separates the zones and formation water
    /// when it does not.
    #[test]
    fn the_water_the_nuclear_tools_read_follows_the_mud_and_the_model() {
        let split = vec![lib_get("Quartz"), lib_get("Water Sxo"), lib_get("Water Sw"), lib_get("BoundWater")];
        let calc = FluidResponseCalc { pressure_psi: 3500.0, pressure_curve: None, oil_api: None, gas_sg: None };
        let row = |mud: &str, comps: &[Component], fluid: &str| -> f64 {
            let rows = fluid_response_preview(&live_oil_props(mud), &calc, comps).unwrap();
            assert_eq!(rows.len(), 1, "{mud}: one kind of water expected, got {rows:?}");
            assert_eq!(rows[0].fluid, fluid, "{mud}");
            rows[0].density
        };
        let filtrate = row("WATER", &split, "flushed-zone water");
        let formation = row("OIL", &split, "flushed-zone water");
        assert!(formation - filtrate > 0.01, "the saltier formation water is heavier: {formation} against filtrate {filtrate}");

        let kinds = |comps: &[Component]| -> Vec<SeenFluid> {
            seen_fluids(comps, classify(comps).has_split).into_iter().map(|(_, kind)| kind).collect()
        };
        assert_eq!(kinds(&split), vec![SeenFluid::FlushedWater, SeenFluid::FlushedWater], "the unflushed-zone water is not read by the nuclear tools");
        let single = vec![lib_get("Quartz"), lib_get("BoundWater")];
        assert_eq!(kinds(&single), vec![SeenFluid::FormationWater]);
        assert_eq!(row("WATER", &single, "formation water"), formation, "one water in the model is the formation water whatever the mud");
    }
    /// A typed clay-bound-water conductivity wins over the theory value, is the unflushed zone's
    /// as typed, and follows formation temperature (docs/multimin_ref_spec.md F4). Pinned from
    /// both sides: blank, zero and a non-number each fall back to the theory value, so a version
    /// that always used the typed box fails those, and one that ignored it fails the rest.
    #[test]
    fn a_typed_bound_water_conductivity_wins_over_the_theory_value_and_follows_temperature() {
        let base = live_oil_props("WATER");
        let close = |got: f64, want: f64, what: &str| assert!((got - want).abs() < 1e-9, "{what}: got {got}, want {want}");
        let theory = fluid_calc(&base);
        close(theory.cbw, 31.817704938271607, "theory value at 220 degF");

        // Typed at the formation temperature: used as typed in the unflushed zone. The formation
        // water here is salty (alpha 1); the filtrate is fresher, so the flushed zone gets the
        // typed value in the ratio alpha_u / alpha_x.
        let typed = fluid_calc(&FluidProps { cwb: Some(12.0), ..base.clone() });
        close(typed.cbw_u, 12.0, "typed value in the unflushed zone");
        close(typed.cbw_x, 12.0 / 1.3720536327595518, "typed value in the flushed zone");

        // Not a value: falls back.
        for not_a_value in [None, Some(0.0), Some(-5.0), Some(f64::NAN)] {
            let fallback = fluid_calc(&FluidProps { cwb: not_a_value, ..base.clone() });
            close(fallback.cbw_u, theory.cbw_u, "a blank or non-positive entry is not a typed value");
        }

        // Typed at another temperature, and under a temperature curve: carried by the theory's
        // own temperature term, so the analyst's ratio to theory is kept at every depth.
        let elsewhere = fluid_calc(&FluidProps { cwb: Some(12.0), cwb_temp_f: Some(180.0), ..base.clone() });
        close(elsewhere.cbw_u, 15.812512459454206, "12 mho/m typed at 180 degF, at 220 degF");
        let deeper = fluid_calc_at(&FluidProps { cwb: Some(12.0), ..base.clone() }, 260.0);
        close(deeper.cbw_u, 15.154032456733365, "12 mho/m typed at 220 degF, at 260 degF");

        // Fresh formation water expands the diffuse layer (alpha above 1). The theory value is
        // divided by it; the typed value already is the unflushed zone's and must not be.
        let fresh = FluidProps { rw: 2.0, ..base.clone() };
        let fresh_theory = fluid_calc(&fresh);
        assert!(fresh_theory.alpha_u > 3.0 && fresh_theory.cbw_u < fresh_theory.cbw / 3.0);
        close(fluid_calc(&FluidProps { cwb: Some(12.0), ..fresh }).cbw_u, 12.0, "typed value under an expanded diffuse layer");
    }
    /// Quartz, one wet clay/shale, and water in both zones, with round endpoints. The shale's are
    /// wet: they describe the shale with its bound water in it.
    fn wet_shale_parts(resistivity: f64) -> Vec<Component> {
        let mut shale = lib_get("Illite");
        shale.name = "Wet Shale".into();
        shale.wet = true;
        shale.resistivity = resistivity;
        shale.wet_clay_porosity = 0.30;
        shale.bound_fraction = 1.0;
        shale.cec = 0.0;
        for (key, value) in [("RHOB", 2.20), ("NPHI", 0.45), ("GR", 110.0), ("DT", 110.0), ("U", 7.0)] {
            shale.endpoints.insert(key.to_string(), value);
        }
        vec![lib_get("Quartz"), shale, lib_get("Water Sxo"), lib_get("Water Sw")]
    }

    /// The rows of one sample of a wet-shale model: density, neutron and gamma ray at their usual
    /// uncertainties, and the tie that makes both zones hold the same pore volume.
    fn wet_shale_sample(comps: &[Component], logs: [f64; 3], rt: f64, cw: f64) -> (Vec<Vec<f64>>, Vec<f64>, Vec<CondReading>, ZoneSets, Vec<f64>) {
        let zs = classify(comps);
        let mut a: Vec<Vec<f64>> = Vec::new();
        let mut b: Vec<f64> = Vec::new();
        for ((key, sigma), log) in [("RHOB", 0.0264), ("NPHI", 0.014), ("GR", 6.0)].iter().zip(logs) {
            let w = 1.0 / sigma;
            a.push(comps.iter().map(|c| if c.zone == "U" { 0.0 } else { c.endpoints[&key.to_string()] * w }).collect());
            b.push(log * w);
        }
        let tie = 1.0 / 1e-4;
        a.push(comps.iter().map(|c| if c.zone == "X" { tie } else if c.zone == "U" { -tie } else { 0.0 }).collect());
        b.push(0.0);
        let reading = |tool: usize, is_ct: bool| CondReading { tool, is_ct, target: (1.0 / rt).sqrt(), weight: 1.0 / (0.03 * cw.sqrt()), c_water: cw, c_bound: 0.0, w: 2.0 };
        let hi: Vec<f64> = comps.iter().map(|c| c.max_vol).collect();
        (a, b, vec![reading(3, true), reading(4, false)], zs, hi)
    }

    /// The Indonesia response as the reference states it and as its own predicted logs confirm
    /// (docs/multimin_ref_spec.md E2): sqrt(C) = [Vsh^(1 - k Vsh/2)/sqrt(Rsh) + phi^(m/2) sqrt(Cw/a)] Sw^(n/2),
    /// with the shale exponent inside the square root form. The numbers pin every term: the shale
    /// alone, the sand alone, the saturation, the three exponent presets, and a, m, n.
    #[test]
    fn the_indonesia_response_is_the_square_root_form_with_the_shale_exponent_inside() {
        let p = IndonesiaWet { shale: 0, rsh: 4.0, k: 1.0, m: 1.8, n: 1.8, a: 1.0 };
        let close = |got: f64, want: f64, what: &str| assert!((got - want).abs() < 1e-12, "{what}: got {got}, want {want}");
        // volumes: [shale, free water, oil]
        let root = |p: &IndonesiaWet, v: [f64; 3], cw: f64| indonesia_root_c(p, &v, &[1, 2], &[1], cw);
        close(root(&p, [0.5, 0.2, 0.0], 0.5), 0.46341798274422297, "shaly water sand");
        close(root(&p, [0.5, 0.1, 0.1], 0.5), 0.24833954798368, "the same rock half full of oil");
        close(root(&p, [0.0, 0.3, 0.0], 0.5), 0.23927324055203636, "clean sand is Archie");
        close(root(&IndonesiaWet { k: 0.0, ..p }, [0.5, 0.2, 0.0], 0.5), 0.4161162039935427, "simple exponent");
        close(root(&IndonesiaWet { k: 2.0, ..p }, [0.5, 0.2, 0.0], 0.5), 0.5196695945868165, "tar sand exponent");
        close(root(&IndonesiaWet { rsh: 2.0, m: 2.15, n: 2.0, a: 0.62, ..p }, [0.3, 0.2, 0.05], 1.5), 0.4836615941955814, "a, m and n");
        // More shale, more porosity or more water each raise the conductivity.
        let base = root(&p, [0.3, 0.1, 0.1], 0.5);
        assert!(root(&p, [0.4, 0.1, 0.1], 0.5) > base && root(&p, [0.3, 0.2, 0.2], 0.5) > base && root(&p, [0.3, 0.15, 0.05], 0.5) > base);
    }

    /// The Indonesia misfit has more than one valley, so the search runs from several starting
    /// points and keeps the best fit. On these logs the start a linear solve gives ends at zero
    /// porosity, a poorer fit by more than half again; the answer kept has porosity and the lower
    /// misfit. Pinned from both sides: the single start is shown to fail here, so a version that
    /// kept only it fails the second half.
    #[test]
    fn a_wet_shale_search_started_from_the_linear_logs_alone_can_stop_in_the_wrong_valley() {
        let comps = wet_shale_parts(5.0);
        let p = IndonesiaWet { shale: 1, rsh: 5.0, k: 1.0, m: 1.8, n: 1.8, a: 1.0 };
        let (a, b, readings, zs, hi) = wet_shale_sample(&comps, [2.3, 0.35, 90.0], 25.0, 0.15);
        let unity = zs.unity.clone();
        let model = CondModel::Indonesia(p);
        let misfit = |v: &[f64]| reading_misfit(&a, &b, &readings, Some(&model), None, &zs, v);
        let starts = indonesia_starts(&a, &b, &p, &zs, Some(&unity), &hi, 4);
        assert_eq!(starts.len(), 3, "the linear logs, an even split, and an even split with no shale");

        let alone = solve_with_readings(&a, &b, &readings, Some(&model), None, &zs, Some(&unity), &[0.0; 4], &hi, 4, &starts[0]).unwrap();
        assert!(alone.v[3] < 1e-6, "from the linear logs alone the search ends with no porosity: {:?}", alone.v);

        let kept = solve_with_readings_from(&a, &b, &readings, Some(&model), None, &zs, Some(&unity), &[0.0; 4], &hi, 4, &starts).unwrap();
        assert!(kept.v[3] > 0.10, "the answer kept has porosity: {:?}", kept.v);
        assert!(misfit(&alone.v) > 1.5 * misfit(&kept.v), "and fits far better: {} against {}", misfit(&kept.v), misfit(&alone.v));
        assert!((kept.v.iter().zip(&unity).map(|(v, c)| v * c).sum::<f64>() - 1.0).abs() < 1e-9, "unity holds");
    }

    /// A search on logs the model fits poorly closes on its minimum slowly, and it is run until it
    /// gets there (docs/multimin_ref_spec.md section H2). These logs are a shale whose resistivity
    /// the model cannot reach. Pinned from both sides: at the old limit of 200 steps the search is
    /// still moving and says so - which is what makes this a slow sample at all - and its answer
    /// is more than 0.001 of a volume from the minimum; at the limit the solver uses, it reports
    /// that it converged, a second search begun where it stopped goes nowhere, and a search from
    /// another start arrives at the same volumes. A version that only called the search converged
    /// would fail the last two.
    #[test]
    fn a_slow_search_is_run_to_its_minimum_and_not_cut_short() {
        let comps = wet_shale_parts(5.0);
        let p = IndonesiaWet { shale: 1, rsh: 5.0, k: 1.0, m: 1.8, n: 1.8, a: 1.0 };
        let (a, b, readings, zs, hi) = wet_shale_sample(&comps, [2.15, 0.38, 105.0], 3.5, 0.3);
        let unity = zs.unity.clone();
        let model = CondModel::Indonesia(p);
        let misfit = |v: &[f64]| reading_misfit(&a, &b, &readings, Some(&model), None, &zs, v);
        let apart = |x: &[f64], y: &[f64]| x.iter().zip(y).map(|(p, q)| (p - q).abs()).fold(0.0, f64::max);
        let starts = indonesia_starts(&a, &b, &p, &zs, Some(&unity), &hi, 4);
        let full = |start: &[f64]| solve_with_readings(&a, &b, &readings, Some(&model), None, &zs, Some(&unity), &[0.0; 4], &hi, 4, start).unwrap();

        let short = search_with_readings(&a, &b, &readings, Some(&model), None, &zs, Some(&unity), &[0.0; 4], &hi, 4, &starts[1], 200).unwrap();
        assert!(!short.converged, "200 steps are not enough on these logs: {:?}", short.v);

        let kept = full(&starts[1]);
        assert!(kept.converged, "the solver's own limit lets the search finish: {:?}", kept.v);
        assert!(apart(&short.v, &kept.v) > 1e-3, "the answer cut short was not the minimum: {:?} against {:?}", short.v, kept.v);
        assert!(misfit(&kept.v) < misfit(&short.v), "and it fitted worse: {} against {}", misfit(&short.v), misfit(&kept.v));

        let again = full(&kept.v);
        assert!(again.converged && apart(&again.v, &kept.v) < 1e-7, "begun again where it stopped, the search goes nowhere: {:?} against {:?}", again.v, kept.v);
        let other = full(&starts[2]);
        assert!(other.converged && apart(&other.v, &kept.v) < 1e-5, "another start arrives at the same volumes: {:?} against {:?}", other.v, kept.v);
        assert!(SEARCH_STEPS >= 20_000, "the limit stays above the slowest search measured");
    }

    /// Normalised volumes, normalised clay and grain density (docs/multimin_ref_spec.md section
    /// K3). Pinned from both sides: a rule that divided by 1 - PHIT passes every dry-clay model
    /// and gives a wet-clay model shares that do not add up to one, and a rule that divided by
    /// 1 - PHIE passes the wet-clay model and fails the dry one. And a wet clay/shale states no
    /// grain density: weighting it with its density as it sits in the ground is a number that
    /// computes, plots and is not a grain density.
    #[test]
    fn normalised_volumes_are_shares_of_the_models_solids_and_a_wet_clay_states_no_grain_density() {
        let near = |got: f64, want: f64, what: &str| assert!((got - want).abs() < 1e-9, "{what}: got {got}, want {want}");
        let (quartz, illite) = (lib_get("Quartz"), lib_get("Illite"));
        let mut water = lib_get("Water Sxo");
        water.name = "Water".into();
        water.zone = String::new();
        let rho = |c: &Component| c.endpoints["RHOB"];

        // A dry-clay rock: quartz 0.5, illite 0.3, water 0.2. The solids are 0.8 of it.
        let part = solid_part(&[quartz.clone(), illite.clone(), water.clone()]);
        assert_eq!((part.solids.clone(), part.clays.clone()), (vec![0, 1], vec![1]));
        let (shares, clay, grain) = normalise_solids(&part, &|c| [0.5, 0.3, 0.2][c]).unwrap();
        near(shares[0], 0.625, "quartz share");
        near(shares[1], 0.375, "illite share");
        near(clay, 0.375, "the normalised clay is the clay's own share, not VSH over anything");
        near(grain.unwrap(), (0.5 * rho(&quartz) + 0.3 * rho(&illite)) / 0.8, "grain density of the dry solids");
        near(shares.iter().sum(), 1.0, "the shares add up to one");

        // A wet clay/shale counts WHOLE: quartz 0.4, shale 0.4 (0.3 of it its own water), free
        // water 0.2. The shares are of 0.8 - which is 1 - PHIE here, where 1 - PHIT is 0.68.
        let mut shale = illite.clone();
        shale.name = "Shale".into();
        shale.wet = true;
        shale.wet_clay_porosity = 0.3;
        let wet = solid_part(&[quartz.clone(), shale.clone(), water.clone()]);
        let (shares, clay, grain) = normalise_solids(&wet, &|c| [0.4, 0.4, 0.2][c]).unwrap();
        near(shares[0], 0.5, "quartz share beside a wet shale");
        near(clay, 0.5, "the wet shale's share");
        assert!(grain.is_none(), "a wet clay/shale states no grain density");
        let why = wet.grain.clone().unwrap_err();
        assert!(why.contains("Shale") && why.contains("dry density"), "the refusal names the component and what is missing: {why}");

        // Nothing solid at a depth is no answer, a negative volume counts as zero, and a solid
        // with no density is named.
        assert!(normalise_solids(&part, &|_| 0.0).is_none());
        near(normalise_solids(&part, &|c| [0.5, -0.1, 0.6][c]).unwrap().0[0], 1.0, "a negative volume is not a share");
        let mut bare = quartz.clone();
        bare.endpoints.remove("RHOB");
        assert!(solid_part(&[bare, water.clone()]).grain.unwrap_err().contains("Quartz"));
        assert!(solid_part(&[water.clone()]).grain.is_err(), "a model of fluids only has no grain");

        // Through the whole solver: a rock of quartz 0.6, illite 0.2, water 0.2 on three logs,
        // with one core plug carrying a grain density.
        let truth = [0.6, 0.2, 0.2];
        let project = || -> (Mutex<Connection>, String) {
            let comps = [quartz.clone(), illite.clone(), water.clone()];
            let log = |key: &str| comps.iter().zip(truth).map(|(c, v)| c.endpoints[key] * v).sum::<f64>() as f32;
            let n = 6usize;
            let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
            let conn = Connection::open_in_memory().unwrap();
            crate::db::create_schema(&conn).unwrap();
            let wid = uuid::Uuid::new_v4();
            crate::db::insert_well(&conn, wid, "MM-NORM", None, None, None).unwrap();
            crate::db::insert_standard_curves_as_opened_project(&conn, wid, depth, vec![log("GR"); n], vec![10.0; n], vec![log("NPHI"); n], vec![log("RHOB"); n], vec![80.0; n], vec![f32::NAN; n]).unwrap();
            crate::db::insert_core_data(&conn, &wid.to_string(), "RAW", None, &[2001.0f32], &[0.2f32], &[f32::NAN], &[2.68f32], &[f32::NAN]).unwrap();
            (Mutex::new(conn), wid.to_string())
        };
        let run = |db: &Mutex<Connection>, well: &str, clay: &Component, normalized: bool, prefix: &str| -> SandiminResult {
            run_sandimin(
                db,
                &SandiminRequest {
                    input_set: None,
                    output_set: None,
                    custody: crate::workflow::test_run_custody(),
                    components: vec![quartz.clone(), clay.clone(), water.clone()],
                    tools: [("RHOB", 0.0264), ("NPHI", 0.014), ("GR", 6.0)].iter().map(|(key, sigma)| ToolSpec { key: key.to_string(), curve: key.to_string(), sigma: *sigma }).collect(),
                    apply_well_ids: vec![well.to_string()],
                    output_prefix: prefix.into(),
                    unity: true,
                    fluid: None,
                    ftemp_curve: None,
                    recon_qc: false,
                    normalized,
                    sw_model: SwModel::default(),
                    porosity_source: PorositySource::default(),
                    enforce_porosity: true,
                    enforce_bndwat: true,
                    enforce_water_mud: true,
                    sigma_constraint: 0.01,
                    zone: None,
                    fluid_responses: None,
                    neutron_excavation: false,
                },
                None,
            )
        };
        let ran = |res: &SandiminResult| assert!(res.error.is_none() && res.wells[0].error.is_none(), "the run failed: {:?} {:?}", res.error, res.wells.first().and_then(|w| w.error.clone()));
        // The mean of a stored curve over its solved samples, or None where every sample is missing.
        let mean = |db: &Mutex<Connection>, well: &str, name: &str| -> Option<f64> {
            let c = db.lock().unwrap();
            let v: Vec<f32> = fetch_curve_frame(&c, well, &[name.to_string()]).unwrap().1[name].iter().copied().filter(|x| x.is_finite()).collect();
            (!v.is_empty()).then(|| v.iter().sum::<f32>() as f64 / v.len() as f64)
        };
        let close = |got: Option<f64>, want: f64, what: &str| assert!(got.is_some_and(|g| (g - want).abs() < 2e-3), "{what}: got {got:?}, want {want}");
        let grain = (0.6 * rho(&quartz) + 0.2 * rho(&illite)) / 0.8;

        let (db, well) = project();
        let dry = run(&db, &well, &illite, true, "MM");
        ran(&dry);
        close(mean(&db, &well, "VOL_QUARTZ_NORM"), 0.75, "quartz share through the solver");
        close(mean(&db, &well, "VOL_ILLITE_NORM"), 0.25, "illite share through the solver");
        close(mean(&db, &well, "MM_VSH_NORM"), 0.25, "normalised clay through the solver");
        close(mean(&db, &well, "MM_RHOG"), grain, "grain density through the solver");
        assert!(!dry.outputs.iter().any(|name| name == "VOL_WATER_NORM"), "a fluid has no share of the solids: {:?}", dry.outputs);
        assert!(dry.grain_density_note.is_none());
        // The core plug is compared with that grain density.
        let fit = dry.wells[0].core_gd.as_ref().expect("the grain density is compared with core");
        assert!((fit.bias as f64 - (grain - 2.68)).abs() < 2e-3 && dry.wells[0].core_gd_note.is_none(), "bias {}", fit.bias);

        // The same well re-run with a wet shale: its shares are written, and the grain density
        // and the illite share of the EARLIER run are cleared, not left beside the new volumes.
        let wet_run = run(&db, &well, &shale, true, "MM");
        ran(&wet_run);
        assert!(wet_run.outputs.iter().any(|n| n == "VOL_SHALE_NORM") && wet_run.outputs.iter().any(|n| n == "MM_VSH_NORM") && !wet_run.outputs.iter().any(|n| n == "MM_RHOG"), "{:?}", wet_run.outputs);
        assert!(mean(&db, &well, "VOL_SHALE_NORM").is_some());
        assert_eq!((mean(&db, &well, "MM_RHOG"), mean(&db, &well, "VOL_ILLITE_NORM")), (None, None), "an earlier model's grain density and share stayed on the well");
        assert!(mean(&db, &well, "VOL_ILLITE").is_some(), "only the shares and the grain density are cleared; a plain volume stays as it always did");
        let note = wet_run.grain_density_note.clone().unwrap_or_default();
        assert!(note.starts_with("Grain density was not written") && note.contains("Shale"), "{note}");
        // ... and the core plug is not compared with a density that is not a grain density.
        let why = wet_run.wells[0].core_gd_note.clone().unwrap_or_default();
        assert!(wet_run.wells[0].core_gd.is_none() && why.starts_with("Core grain density was not compared") && why.contains("Shale"), "{why}");

        // With the box unticked the run writes no share, and clears the shares an earlier run
        // left: they would no longer match its volumes. The grain density is not behind the box
        // (it has a test of its own): this dry-clay model writes it.
        let plain = run(&db, &well, &illite, false, "MM");
        ran(&plain);
        assert!(!plain.outputs.iter().any(|name| name.ends_with("_NORM")) && plain.outputs.iter().any(|name| name == "MM_RHOG"), "{:?}", plain.outputs);
        assert_eq!((mean(&db, &well, "VOL_SHALE_NORM"), mean(&db, &well, "MM_VSH_NORM")), (None, None));
        assert!(plain.grain_density_note.is_none() && mean(&db, &well, "VOL_QUARTZ").is_some());
        // On a fresh well, unticked, no share exists at all.
        let (fresh, fresh_well) = project();
        ran(&run(&fresh, &fresh_well, &illite, false, "MM"));
        let stored: i64 = fresh.lock().unwrap().query_row("SELECT count(*) FROM computed_curves WHERE curve_name LIKE '%\\_NORM' ESCAPE '\\'", [], |row| row.get(0)).unwrap();
        assert_eq!(stored, 0);

        // Two outputs never share a name: with the prefix VOL, a clay named VSH would make its
        // own volume share land on the normalised clay's name.
        let mut vsh = illite.clone();
        vsh.name = "VSH".into();
        let clash = run(&fresh, &fresh_well, &vsh, true, "VOL");
        assert!(clash.error.as_deref().is_some_and(|e| e.contains("VOL_VSH_NORM") && e.contains("Prefix")), "{:?}", clash.error);

        // The comparison with core grain density reads the same rule.
        let production = crate::core_ancestry_tests::production_rust(include_str!("sandimin.rs"));
        assert!(production.contains("if !gd_plugs.is_empty() && solid.grain.is_ok()"), "a wet-clay model is compared with core grain density again");
    }

    /// Every run whose model can state a grain density writes it, with the normalised volumes
    /// asked for or not: it is a standard output (Jauhar, 2027-01-02). A model with a wet
    /// clay/shale still writes none, clears the one an earlier run left, and says why. Pinned
    /// from both sides: behind the tick again the first half fails, and written for a wet clay
    /// the second does. The unit rule reads what the run's record says it wrote; a record from
    /// before this does not say, and is read by the tick that then governed it.
    #[test]
    fn every_run_writes_the_grain_density_its_model_can_state_and_a_wet_clay_run_writes_none() {
        let (quartz, illite) = (lib_get("Quartz"), lib_get("Illite"));
        let mut water = lib_get("Water Sxo");
        water.name = "Water".into();
        water.zone = String::new();
        let mut shale = illite.clone();
        shale.name = "Shale".into();
        shale.wet = true;
        shale.wet_clay_porosity = 0.3;
        let truth = [0.6, 0.2, 0.2];
        let comps = [quartz.clone(), illite.clone(), water.clone()];
        let log = |key: &str| comps.iter().zip(truth).map(|(c, v)| c.endpoints[key] * v).sum::<f64>() as f32;
        let n = 6usize;
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let wid = uuid::Uuid::new_v4();
        crate::db::insert_well(&conn, wid, "SANDI-RHOG", None, None, None).unwrap();
        crate::db::insert_standard_curves_as_opened_project(&conn, wid, (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect(), vec![log("GR"); n], vec![10.0; n], vec![log("NPHI"); n], vec![log("RHOB"); n], vec![80.0; n], vec![f32::NAN; n]).unwrap();
        let (db, well) = (Mutex::new(conn), wid.to_string());
        let run = |clay: &Component| -> SandiminResult {
            let res = run_sandimin(
                &db,
                &SandiminRequest {
                    input_set: None,
                    output_set: None,
                    custody: crate::workflow::test_run_custody(),
                    components: vec![quartz.clone(), clay.clone(), water.clone()],
                    tools: [("RHOB", 0.0264), ("NPHI", 0.014), ("GR", 6.0)].iter().map(|(key, sigma)| ToolSpec { key: key.to_string(), curve: key.to_string(), sigma: *sigma }).collect(),
                    apply_well_ids: vec![well.clone()],
                    output_prefix: "SM".into(),
                    unity: true,
                    fluid: None,
                    ftemp_curve: None,
                    recon_qc: false,
                    normalized: false,
                    sw_model: SwModel::default(),
                    porosity_source: PorositySource::default(),
                    enforce_porosity: true,
                    enforce_bndwat: true,
                    enforce_water_mud: true,
                    sigma_constraint: 0.01,
                    zone: None,
                    fluid_responses: None,
                    neutron_excavation: false,
                },
                None,
            );
            assert!(res.error.is_none() && res.wells[0].error.is_none(), "the run failed: {:?} {:?}", res.error, res.wells.first().and_then(|w| w.error.clone()));
            res
        };
        let mean = |name: &str| -> Option<f64> {
            let conn = db.lock().unwrap();
            let values: Vec<f32> = fetch_curve_frame(&conn, &well, &[name.to_string()]).unwrap().1[name].iter().copied().filter(|x| x.is_finite()).collect();
            (!values.is_empty()).then(|| values.iter().sum::<f32>() as f64 / values.len() as f64)
        };

        // Not ticked, a dry clay: the grain density of the dry solids is written, and no share.
        let dry = run(&illite);
        let grain = (0.6 * quartz.endpoints["RHOB"] + 0.2 * illite.endpoints["RHOB"]) / 0.8;
        assert!(dry.outputs.iter().any(|name| name == "SM_RHOG") && !dry.outputs.iter().any(|name| name.ends_with("_NORM")), "{:?}", dry.outputs);
        assert!((mean("SM_RHOG").expect("a grain density is stored") - grain).abs() < 2e-3, "{:?} against {grain}", mean("SM_RHOG"));
        assert!(dry.grain_density_note.is_none());

        // The unit rule reads the run's own record: this run says it wrote a grain density.
        let record: String = db.lock().unwrap().query_row("SELECT params_json FROM log_sets WHERE module = 'sandimin' ORDER BY version DESC LIMIT 1", [], |row| row.get(0)).unwrap();
        let mut run_record = crate::ancestry::parse_curve_ancestry(&record).unwrap();
        let stated = |record: &crate::ancestry::CurveAncestry| output_units(record, &mut |_| Some("g/cc".to_string())).into_iter().find(|(name, _)| name == "SM_RHOG").map(|(_, unit)| unit);
        assert_eq!(stated(&run_record).as_deref(), Some("g/cc"));
        // A record from before every run wrote one does not say. Its tick was off, so that run
        // only held the curve, and the rule states no unit for it ...
        run_record.parameters.retain(|parameter| parameter.name != "grain_density");
        assert_eq!(stated(&run_record), None, "an older record with the tick off is not read as having written a grain density");
        // ... and with its tick on it wrote one.
        for parameter in run_record.parameters.iter_mut().filter(|parameter| parameter.name == "normalized") {
            parameter.value = serde_json::json!(true);
        }
        assert_eq!(stated(&run_record).as_deref(), Some("g/cc"));

        // The same well with a wet shale, still not ticked: no grain density is written, the
        // earlier one is cleared, and the run says why - without a word about shares it was
        // not asked for.
        let wet = run(&shale);
        assert!(!wet.outputs.iter().any(|name| name == "SM_RHOG"), "{:?}", wet.outputs);
        assert_eq!(mean("SM_RHOG"), None, "the grain density of the earlier model stayed beside the new volumes");
        let note = wet.grain_density_note.clone().unwrap_or_default();
        assert!(note.starts_with("Grain density was not written") && note.contains("Shale") && !note.contains("normalised"), "{note}");
    }

    /// A rock of quartz, water and gas run through the whole solver on a density and a neutron
    /// log. With `gas` the neutron log carries the excavation effect; `dolomite` adds that mineral
    /// to the MODEL only. Returns the result and the mean of each volume and of the rebuilt neutron.
    fn excavation_run(gas: bool, dolomite: bool, excavation: bool) -> (SandiminResult, HashMap<String, f32>) {
        let fluid = |lib: &str, name: &str, rhob: f64, nphi: f64| {
            let mut c = lib_get(lib);
            c.name = name.into();
            c.zone = String::new();
            c.endpoints.insert("RHOB".into(), rhob);
            c.endpoints.insert("NPHI".into(), nphi);
            c
        };
        let (water, gas_c) = (fluid("Water Sxo", "Water", 1.0, 0.95), fluid("Gas Sxo", "Gas", 0.20, 0.30));
        // [quartz, water, gas]
        let truth = if gas { [0.75, 0.10, 0.15] } else { [0.80, 0.20, 0.0] };
        let quartz = lib_get("Quartz");
        let ep = |c: &Component, key: &str| c.endpoints[key];
        let mix = |key: &str| ep(&quartz, key) * truth[0] + ep(&water, key) * truth[1] + ep(&gas_c, key) * truth[2];
        // The excavation effect, in the published form and by hand: K = 1 in quartz.
        let phi = truth[1] + truth[2];
        let swh = (truth[1] * 0.95 + truth[2] * 0.30) / phi;
        let excavated = if gas { (2.0 * phi * phi * swh + 0.04 * phi) * (1.0 - swh) } else { 0.0 };
        let (rhob, nphi) = (mix("RHOB") as f32, (mix("NPHI") - excavated) as f32);
        let mut comps = vec![quartz.clone()];
        if dolomite {
            comps.push(lib_get("Dolomite"));
        }
        comps.push(water.clone());
        if gas {
            comps.push(gas_c.clone());
        }
        let n = 6usize;
        let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let wid = uuid::Uuid::new_v4();
        let well = wid.to_string();
        crate::db::insert_well(&conn, wid, "MM-EXCAV", None, None, None).unwrap();
        crate::db::insert_standard_curves_as_opened_project(&conn, wid, depth.clone(), vec![10.0; n], vec![10.0; n], vec![nphi; n], vec![rhob; n], vec![80.0; n], vec![f32::NAN; n]).unwrap();
        let db = Mutex::new(conn);
        let res = run_sandimin(
            &db,
            &SandiminRequest {
                input_set: None,
                output_set: None,
                custody: crate::workflow::test_run_custody(),
                components: comps,
                // A fourth component needs a third log; the gamma ray is there for the count only.
                tools: [("RHOB", 0.0264), ("NPHI", 0.014), ("GR", 6.0)].iter().take(if dolomite { 3 } else { 2 }).map(|(key, sigma)| ToolSpec { key: key.to_string(), curve: key.to_string(), sigma: *sigma }).collect(),
                apply_well_ids: vec![well.clone()],
                output_prefix: "MM".into(),
                unity: true,
                fluid: None,
                ftemp_curve: None,
                recon_qc: true,
                normalized: false,
                sw_model: SwModel::default(),
                porosity_source: PorositySource::default(),
                enforce_porosity: true,
                enforce_bndwat: true,
                enforce_water_mud: true,
                sigma_constraint: 0.01,
                zone: None,
                fluid_responses: None,
                neutron_excavation: excavation,
            },
            None,
        );
        let mut means = HashMap::new();
        if res.error.is_none() && res.wells[0].error.is_none() {
            let c = db.lock().unwrap();
            let mut names: Vec<String> = ["VOL_QUARTZ", "VOL_WATER", "MM_NPHI_REC", "MM_RECON"].iter().map(|s| s.to_string()).collect();
            if gas {
                names.push("VOL_GAS".to_string());
            }
            let cols = fetch_curve_frame(&c, &well, &names).unwrap().1;
            for name in names {
                let v: Vec<f32> = cols[&name].iter().copied().filter(|x| x.is_finite()).collect();
                means.insert(name, if v.is_empty() { f32::NAN } else { v.iter().sum::<f32>() / v.len() as f32 });
            }
            means.insert("NPHI".to_string(), nphi);
        }
        (res, means)
    }

    /// The neutron excavation effect (docs/multimin_ref_spec.md section F5). The response is the
    /// published K (2 phi^2 SwH + 0.04 phi)(1 - SwH), worked out here by hand, with K running from
    /// 1 in quartz to 1.046 in calcite by calcite's share of the MINERALS, and its slope is exact.
    /// Through the whole solver it is pinned from both sides. With the effect on, a gas-bearing
    /// rock comes back and its neutron log is rebuilt; with it off the same logs give more gas
    /// and less water than the rock holds. And it acts only where the model holds a hydrocarbon:
    /// a water-bearing model gives the same answer with the box ticked as without, which a version
    /// that applied the term everywhere would not. Dolomite beside a hydrocarbon is refused by
    /// name, and runs with the box unticked.
    #[test]
    fn the_neutron_log_is_read_with_the_excavation_effect_only_where_the_model_holds_a_hydrocarbon() {
        // [quartz, calcite, kaolinite, water, gas]: hydrogen indices, and the volumes.
        let comps = vec![lib_get("Quartz"), lib_get("Calcite"), lib_get("Kaolinite"), lib_get("Water Sxo"), lib_get("Gas Sxo")];
        let zs = classify(&comps);
        let lith = ExcavationLith::of(&comps, &zs).unwrap();
        let reading = NeutronReading { tool: 0, row: vec![-0.02, 0.0, 0.45, 0.96, 0.30], target: 0.0, weight: 1.0, lith: &lith };
        let v = [0.45, 0.15, 0.20, 0.10, 0.10];
        let k = 1.0 + 0.046 * 0.15 / (0.45 + 0.15);
        let (phi, swh) = (0.20, (0.10 * 0.96 + 0.10 * 0.30) / 0.20);
        let by_hand = -0.02 * 0.45 + 0.45 * 0.20 + 0.10 * 0.96 + 0.10 * 0.30 - k * (2.0 * phi * phi * swh + 0.04 * phi) * (1.0 - swh);
        assert!((reading.predict(&v) - by_hand).abs() < 1e-12, "{} against {by_hand}", reading.predict(&v));
        assert!((lith.k(&[0.0, 0.5, 0.3, 0.1, 0.1]) - 1.046).abs() < 1e-12, "calcite alone among the minerals is 1.046, however much clay there is");
        assert!((lith.k(&[0.5, 0.0, 0.3, 0.1, 0.1]) - 1.0).abs() < 1e-12, "quartz is 1");
        // Nothing is clipped: where the fluids' hydrogen index is above one the term adds.
        let rich = NeutronReading { tool: 0, row: vec![-0.02, 0.0, 0.45, 0.96, 1.05], target: 0.0, weight: 1.0, lith: &lith };
        let oily = [0.80, 0.0, 0.0, 0.02, 0.18];
        let (linear, hydrogen) = (-0.02 * 0.80 + 0.02 * 0.96 + 0.18 * 1.05, 0.02 * 0.96 + 0.18 * 1.05);
        let added = (2.0 * hydrogen + 0.04) * (hydrogen - 0.20);
        assert!(added > 0.003 && (rich.predict(&oily) - (linear + added)).abs() < 1e-12, "the term adds {added}: {} against {}", rich.predict(&oily), linear + added);
        let slope = reading.gradient(&v);
        for i in 0..5 {
            let (mut up, mut down) = (v, v);
            up[i] += 1e-6;
            down[i] -= 1e-6;
            let measured = (reading.predict(&up) - reading.predict(&down)) / 2e-6;
            assert!((slope[i] - measured).abs() < 1e-7, "slope in volume {i}: {} against {measured}", slope[i]);
        }

        let near = |got: f32, want: f32, what: &str| assert!((got - want).abs() < 2e-3, "{what}: got {got}, want {want}");
        let (res, on) = excavation_run(true, false, true);
        assert!(res.error.is_none() && res.wells[0].error.is_none(), "{:?} {:?}", res.error, res.wells[0].error);
        assert_eq!(res.wells[0].unconverged, 0, "the search converges");
        near(on["VOL_QUARTZ"], 0.75, "quartz");
        near(on["VOL_WATER"], 0.10, "water");
        near(on["VOL_GAS"], 0.15, "gas");
        assert!((on["MM_NPHI_REC"] - on["NPHI"]).abs() < 1e-4, "the rebuilt neutron log carries the term: {} against {}", on["MM_NPHI_REC"], on["NPHI"]);

        let (_, off) = excavation_run(true, false, false);
        assert!(off["VOL_GAS"] > 0.17 && off["VOL_WATER"] < 0.07, "without the effect the same logs read more gas and less water: gas {}, water {}", off["VOL_GAS"], off["VOL_WATER"]);

        let (res, wet_on) = excavation_run(false, false, true);
        assert!(res.error.is_none() && res.wells[0].error.is_none(), "{:?} {:?}", res.error, res.wells[0].error);
        let (_, wet_off) = excavation_run(false, false, false);
        assert_eq!(wet_on["VOL_WATER"], wet_off["VOL_WATER"], "a water-bearing model is solved the same with the box ticked");
        near(wet_on["VOL_WATER"], 0.20, "and its water is the rock's, although the water's hydrogen index is below one");

        let (refused, _) = excavation_run(true, true, true);
        let message = refused.error.clone().unwrap_or_default();
        assert!(message.contains("Dolomite") && message.contains("Neutron excavation effect"), "{message}");
        let (runs, _) = excavation_run(true, true, false);
        assert!(runs.error.is_none(), "with the box unticked dolomite is no obstacle: {:?}", runs.error);
    }

    /// `dual_water_c` against the dual-water equation written out by hand, and the special fluid
    /// as the reference's results show it (docs/multimin_ref_spec.md sections E3 and E5): pore
    /// volume, part of the total water saturation, and no conductivity. Pinned from both sides:
    /// the three other readings of a special fluid are worked out here too and each gives a
    /// different number, so a version that conducted it, dropped it, or left it out of the
    /// saturation would not pass.
    #[test]
    fn the_dual_water_conductivity_is_the_equation_and_a_special_fluid_is_a_water_that_does_not_conduct() {
        let (m, n, a, cw, cb) = (1.8f64, 2.0f64, 1.0f64, 8.0f64, 20.0f64);
        // [free water, hydrocarbon, bound water, special]
        let v = [0.10, 0.06, 0.04, 0.0];
        let by_hand = |phit: f64, swt: f64, swb: f64| phit.powf(m) * swt.powf(n) / a * (cw + (swb / swt) * (cb - cw));
        let got = dual_water_c(m, n, a, &v, &[0, 1, 2, 3], &[0], &[2], &[3], cw, cb);
        assert!((got - by_hand(0.20, 0.14 / 0.20, 0.04 / 0.20)).abs() < 1e-12, "{got}");
        // No hydrocarbon: Swt = 1 and the equation is phit^m times the mixed water.
        let wet = dual_water_c(m, n, a, &[0.16, 0.0, 0.04, 0.0], &[0, 1, 2, 3], &[0], &[2], &[3], cw, cb);
        assert!((wet - 0.20f64.powf(m) * (0.8 * cw + 0.2 * cb)).abs() < 1e-12, "{wet}");
        // No pore volume, or no water in it, conducts nothing.
        assert_eq!(dual_water_c(m, n, a, &[0.0; 4], &[0, 1, 2, 3], &[0], &[2], &[3], cw, cb), 0.0);
        assert_eq!(dual_water_c(m, n, a, &[0.0, 0.2, 0.0, 0.0], &[0, 1, 2, 3], &[0], &[2], &[3], cw, cb), 0.0);

        // A special fluid: 0.03 of a water-filled pore volume of 0.20.
        let s = [0.13, 0.0, 0.04, 0.03];
        let special = dual_water_c(m, n, a, &s, &[0, 1, 2, 3], &[0], &[2], &[3], cw, cb);
        let as_it_is = 0.20f64.powf(m - 1.0) * (0.13 * cw + 0.04 * cb);
        assert!((special - as_it_is).abs() < 1e-12, "pore volume, saturating, not conducting: {special} against {as_it_is}");
        let conducting = 0.20f64.powf(m - 1.0) * (0.16 * cw + 0.04 * cb);
        let left_out = 0.17f64.powf(m - 1.0) * (0.13 * cw + 0.04 * cb);
        let not_water = 0.20f64.powf(m - 1.0) * (0.17f64 / 0.20).powf(n - 1.0) * (0.13 * cw + 0.04 * cb);
        for (other, what) in [(conducting, "conducting as water"), (left_out, "left out of the pore volume"), (not_water, "left out of the saturation")] {
            assert!((special - other).abs() > 0.01 * special, "{what} would be {other}, not {special}");
        }
    }

    /// One dual-water rock run through the whole solver: quartz 0.55, dry kaolinite 0.20, bound
    /// water 0.05, and 0.20 of free pore volume in each zone. The resistivity logs are built with
    /// the dual-water EQUATION (docs/multimin_ref_spec.md section E5), not with the linear row.
    /// `oil` puts oil in both zones, `special` puts a special fluid in the flushed one, and
    /// `orthoclase_min` adds orthoclase - which the rock does not hold - with that minimum.
    fn dual_water_run(model: SwModel, oil: bool, special: bool, orthoclase_min: Option<f64>) -> (SandiminResult, HashMap<String, f32>) {
        conductivity_run(model, oil, special, orthoclase_min, false)
    }

    /// The same rock. `archie_logs` builds the two resistivity logs with Archie on total porosity
    /// instead - every water, bound water included, conducting as the zone's free water
    /// (docs/multimin_ref_spec.md section E6).
    fn conductivity_run(model: SwModel, oil: bool, special: bool, orthoclase_min: Option<f64>, archie_logs: bool) -> (SandiminResult, HashMap<String, f32>) {
        conductivity_run_squeezed(model, oil, special, orthoclase_min, archie_logs, None)
    }

    /// The same rock again. `squeeze` is (the oil maximum, a factor on both resistivity logs): a
    /// resistivity far above what the rock gives asks for more oil than the maximum allows.
    fn conductivity_run_squeezed(model: SwModel, oil: bool, special: bool, orthoclase_min: Option<f64>, archie_logs: bool, squeeze: Option<(f64, f64)>) -> (SandiminResult, HashMap<String, f32>) {
        let (oil_max, resistivity_factor) = squeeze.unwrap_or((0.5, 1.0));
        let capped_oil = |name: &str| Component { max_vol: oil_max, ..lib_get(name) };
        let props = FluidProps { m: 1.8, n: 2.0, ..live_oil_props("WATER") };
        let fc = fluid_calc(&props);
        let mut clay = lib_get("Kaolinite");
        clay.wet_clay_porosity = 0.2; // bound water = 0.25 of the dry clay
        let mut spc = lib_get("Special Sxo");
        for (key, value) in [("RHOB", 4.0), ("NPHI", 0.0), ("GR", 0.0), ("DT", 189.0), ("U", 1000.0)] {
            spc.endpoints.insert(key.to_string(), value);
        }
        let mut ortho = lib_get("Orthoclase");
        ortho.min_vol = orthoclase_min.unwrap_or(0.0);
        // (component, volume)
        let mut rock: Vec<(Component, f64)> = vec![(lib_get("Quartz"), 0.55), (clay, 0.20)];
        if orthoclase_min.is_some() {
            rock.push((ortho, 0.0));
        }
        let (xw, xo, uw, uo) = if oil { (0.16, 0.04, 0.12, 0.08) } else { (0.20, 0.0, 0.20, 0.0) };
        let xs = if special { 0.03 } else { 0.0 };
        rock.push((lib_get("Water Sxo"), xw - xs));
        if special {
            rock.push((spc, xs));
        }
        if oil {
            rock.push((capped_oil("Oil Sxo"), xo));
        }
        rock.push((lib_get("Water Sw"), uw));
        if oil {
            rock.push((capped_oil("Oil Sw"), uo));
        }
        rock.push((lib_get("BoundWater"), 0.05));
        let comps: Vec<Component> = rock.iter().map(|(c, _)| c.clone()).collect();
        let truth: Vec<f64> = rock.iter().map(|(_, v)| *v).collect();
        let zs = classify(&comps);
        let log = |key: &str| comps.iter().zip(&truth).filter(|(c, _)| c.zone != "U").map(|(c, v)| c.endpoints[&key.to_string()] * v).sum::<f64>() as f32;
        let (cb_u, cb_x) = if archie_logs { (fc.cw, fc.cmf) } else { (fc.cbw_u, fc.cbw_x) };
        let rt = resistivity_factor / dual_water_c(props.m, props.n, props.archie_a, &truth, &zs.u_fluids, &zs.u_water, &zs.u_bw, &[], fc.cw, cb_u);
        let rxo = resistivity_factor / dual_water_c(props.m, props.n, props.archie_a, &truth, &zs.x_fluids, &zs.x_water, &zs.x_bw, &zs.x_spc, fc.cmf, cb_x);
        let n = 6usize;
        let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let wid = uuid::Uuid::new_v4();
        let well = wid.to_string();
        crate::db::insert_well(&conn, wid, "MM-DUALWATER", None, None, None).unwrap();
        crate::db::insert_standard_curves_as_opened_project(&conn, wid, depth.clone(), vec![log("GR"); n], vec![rt as f32; n], vec![log("NPHI"); n], vec![log("RHOB"); n], vec![log("DT"); n], vec![f32::NAN; n]).unwrap();
        crate::equations::write_computed_curves_batch(&conn, &well, &depth, &[("RXO_DW", &vec![rxo as f32; n][..])]).unwrap();
        let db = Mutex::new(conn);
        let res = run_sandimin(
            &db,
            &SandiminRequest {
                input_set: None,
                output_set: None,
                custody: crate::workflow::test_run_custody(),
                components: comps.clone(),
                tools: vec![
                    ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.0264 },
                    ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.014 },
                    ToolSpec { key: "GR".into(), curve: "GR".into(), sigma: 6.0 },
                    ToolSpec { key: "DT".into(), curve: "DT".into(), sigma: 2.0 },
                    ToolSpec { key: "CT".into(), curve: "RES_DEEP".into(), sigma: 0.0 },
                    ToolSpec { key: "CXO".into(), curve: "RXO_DW".into(), sigma: 0.0 },
                ],
                apply_well_ids: vec![well.clone()],
                output_prefix: "MM".into(),
                unity: true,
                fluid: Some(props),
                ftemp_curve: None,
                recon_qc: true,
                normalized: false,
                sw_model: model,
                porosity_source: PorositySource::WetClayPorosity,
                enforce_porosity: true,
                enforce_bndwat: true,
                enforce_water_mud: true,
                sigma_constraint: 1e-4,
                zone: None,
                fluid_responses: None,
                neutron_excavation: false,
            },
            None,
        );
        let mut means = HashMap::new();
        if res.error.is_none() && res.wells[0].error.is_none() {
            let c = db.lock().unwrap();
            let mut names: Vec<String> = ["MM_PHIT", "MM_PHIE", "MM_SWT", "MM_SXOT", "MM_RECON", "MM_CT_REC", "MM_CXO_REC", "VOL_QUARTZ", "VOL_KAOLINITE"].iter().map(|s| s.to_string()).collect();
            if special {
                names.push("VOL_SPECIAL_SXO".to_string());
            }
            if orthoclase_min.is_some() {
                names.push("VOL_ORTHOCLASE".to_string());
            }
            if oil {
                names.extend(["VOL_OIL_SW", "VOL_OIL_SXO"].map(String::from));
            }
            let cols = fetch_curve_frame(&c, &well, &names).unwrap().1;
            for name in names {
                let v: Vec<f32> = cols[&name].iter().copied().filter(|x| x.is_finite()).collect();
                means.insert(name, if v.is_empty() { f32::NAN } else { v.iter().sum::<f32>() / v.len() as f32 });
            }
            means.insert("RT".to_string(), rt as f32);
            means.insert("RXO".to_string(), rxo as f32);
        }
        (res, means)
    }

    /// The non-linear dual-water model solves the dual-water EQUATION inside the inversion
    /// (docs/multimin_ref_spec.md section E5), which the reference's rebuilt resistivity follows
    /// to 0.02 %. Pinned from both sides on logs built with that equation: the non-linear model
    /// gets the rock back and rebuilds both resistivities, with no hydrocarbon in the model (a
    /// run that used to be refused) and with oil; the LINEAR model, which mixes the waters by a
    /// different law, does not rebuild the same logs. A version that still solved the linear row
    /// and only replaced the saturation afterwards would fail the first half.
    #[test]
    fn the_dual_water_equation_is_solved_inside_the_inversion_and_a_water_only_model_runs() {
        let near = |got: f32, want: f32, tol: f32, what: &str| assert!((got - want).abs() < tol, "{what}: got {got}, want {want}");
        // 1. Water only.
        let (res, out) = dual_water_run(SwModel::DualWaterNonlinear, false, false, None);
        assert!(res.error.is_none() && res.wells[0].error.is_none(), "a water-only model runs: {:?} {:?}", res.error, res.wells[0].error);
        near(out["VOL_QUARTZ"], 0.55, 1e-3, "quartz");
        near(out["VOL_KAOLINITE"], 0.20, 1e-3, "dry clay");
        near(out["MM_PHIT"], 0.25, 1e-3, "total porosity");
        near(out["MM_SWT"], 1.0, 1e-3, "water bearing");
        assert!(out["MM_RECON"] < 0.02, "every log is rebuilt: misfit {}", out["MM_RECON"]);
        near(out["MM_CT_REC"] / out["RT"], 1.0, 2e-3, "the rebuilt deep resistivity is the equation's");
        near(out["MM_CXO_REC"] / out["RXO"], 1.0, 2e-3, "and so is the rebuilt flushed resistivity");

        // 2. Oil in both zones: the saturations come back too.
        let (res, out) = dual_water_run(SwModel::DualWaterNonlinear, true, false, None);
        assert!(res.error.is_none() && res.wells[0].error.is_none(), "{:?} {:?}", res.error, res.wells[0].error);
        near(out["MM_PHIT"], 0.25, 2e-3, "total porosity with oil");
        near(out["MM_SWT"], 0.17 / 0.25, 5e-3, "total water saturation");
        near(out["MM_SXOT"], 0.21 / 0.25, 5e-3, "flushed total water saturation");
        near(out["MM_CT_REC"] / out["RT"], 1.0, 5e-3, "rebuilt deep resistivity with oil");

        // 3. The linear model reads the same logs with another mixing law and cannot rebuild them.
        let (res, linear) = dual_water_run(SwModel::LinearDw, false, false, None);
        assert!(res.error.is_none() && res.wells[0].error.is_none(), "{:?} {:?}", res.error, res.wells[0].error);
        assert!(linear["MM_RECON"] > 0.2 || (linear["MM_PHIT"] - 0.25).abs() > 0.003, "the linear row is a different equation: misfit {}, PHIT {}", linear["MM_RECON"], linear["MM_PHIT"]);
    }

    /// Inside the dual-water solve a special fluid is a water of zero conductivity, and a minimum
    /// volume is held (docs/multimin_ref_spec.md sections E3, E4 and E5). The special fluid: the
    /// flushed resistivity is built with 0.03 of it in the pore volume, and the solve returns
    /// that volume, the porosity and a flushed zone full of water. The minimum: orthoclase the
    /// rock does not hold stays at exactly its minimum through the search, and at zero without
    /// one.
    #[test]
    fn inside_the_dual_water_solve_a_special_fluid_does_not_conduct_and_a_minimum_volume_is_held() {
        let near = |got: f32, want: f32, tol: f32, what: &str| assert!((got - want).abs() < tol, "{what}: got {got}, want {want}");
        let (res, out) = dual_water_run(SwModel::DualWaterNonlinear, false, true, None);
        assert!(res.error.is_none() && res.wells[0].error.is_none(), "{:?} {:?}", res.error, res.wells[0].error);
        near(out["VOL_SPECIAL_SXO"], 0.03, 2e-3, "the special fluid");
        near(out["MM_PHIT"], 0.25, 2e-3, "total porosity");
        near(out["MM_SXOT"], 1.0, 2e-3, "the special fluid counts as water");
        near(out["MM_CXO_REC"] / out["RXO"], 1.0, 3e-3, "the flushed resistivity is rebuilt with the special fluid not conducting");
        assert!(out["MM_RECON"] < 0.05, "misfit {}", out["MM_RECON"]);

        // With oil as well, both zones stay as the inversion solved them.
        let (res, out) = dual_water_run(SwModel::DualWaterNonlinear, true, true, None);
        assert!(res.error.is_none() && res.wells[0].error.is_none(), "{:?} {:?}", res.error, res.wells[0].error);
        near(out["VOL_SPECIAL_SXO"], 0.03, 3e-3, "the special fluid beside oil");
        near(out["MM_SXOT"], 0.21 / 0.25, 5e-3, "flushed total water saturation, special fluid counted");
        near(out["MM_CXO_REC"] / out["RXO"], 1.0, 5e-3, "the flushed resistivity beside oil");

        let (res, held) = dual_water_run(SwModel::DualWaterNonlinear, false, false, Some(0.05));
        assert!(res.error.is_none() && res.wells[0].error.is_none(), "a minimum volume runs in a dual-water model: {:?} {:?}", res.error, res.wells[0].error);
        near(held["VOL_ORTHOCLASE"], 0.05, 1e-6, "orthoclase sits on its minimum");
        let (_, free) = dual_water_run(SwModel::DualWaterNonlinear, false, false, Some(0.0));
        near(free["VOL_ORTHOCLASE"], 0.0, 2e-3, "without a minimum the rock holds none");
    }

    /// Archie on total porosity is solved inside the inversion: Ct = PHIT^m x Swt^n x Cw / a,
    /// with every water - bound water included - conducting as the zone's free water
    /// (docs/multimin_ref_spec.md section E6). Pinned from both sides on logs built with that
    /// equation written out by hand: the Archie model gets the rock back and rebuilds both
    /// resistivities, with no hydrocarbon in the model (a run that used to be refused) and with
    /// oil; the dual-water model, which gives the bound water its own conductivity, cannot
    /// rebuild the same logs. And a special fluid under the Archie reading of the flushed zone
    /// is refused by name, because nothing says how it conducts there.
    #[test]
    fn archie_on_total_porosity_is_solved_inside_the_inversion_with_bound_water_conducting_as_formation_water() {
        let near = |got: f32, want: f32, tol: f32, what: &str| assert!((got - want).abs() < tol, "{what}: got {got}, want {want}");
        // The logs the fixture builds are Archie's own: PHIT 0.25, all of it water.
        let props = FluidProps { m: 1.8, n: 2.0, ..live_oil_props("WATER") };
        let fc = fluid_calc(&props);
        let by_hand = (1.0 / (0.25f64.powf(props.m) * fc.cw / props.archie_a)) as f32;

        // 1. Water only.
        let (res, out) = conductivity_run(SwModel::ArchieTotal, false, false, None, true);
        assert!(res.error.is_none() && res.wells[0].error.is_none(), "a water-only Archie model runs: {:?} {:?}", res.error, res.wells[0].error);
        near(out["RT"] / by_hand, 1.0, 1e-5, "the deep resistivity log is Archie on total porosity");
        near(out["VOL_QUARTZ"], 0.55, 1e-3, "quartz");
        near(out["VOL_KAOLINITE"], 0.20, 1e-3, "dry clay");
        near(out["MM_PHIT"], 0.25, 1e-3, "total porosity");
        near(out["MM_SWT"], 1.0, 1e-3, "water bearing");
        assert!(out["MM_RECON"] < 0.02, "every log is rebuilt: misfit {}", out["MM_RECON"]);
        near(out["MM_CT_REC"] / out["RT"], 1.0, 2e-3, "the rebuilt deep resistivity is the equation's");
        near(out["MM_CXO_REC"] / out["RXO"], 1.0, 2e-3, "and so is the rebuilt flushed resistivity");

        // 2. Oil in both zones: the saturations come back too.
        let (res, out) = conductivity_run(SwModel::ArchieTotal, true, false, None, true);
        assert!(res.error.is_none() && res.wells[0].error.is_none(), "{:?} {:?}", res.error, res.wells[0].error);
        near(out["MM_PHIT"], 0.25, 2e-3, "total porosity with oil");
        near(out["MM_SWT"], 0.17 / 0.25, 5e-3, "total water saturation");
        near(out["MM_SXOT"], 0.21 / 0.25, 5e-3, "flushed total water saturation");
        near(out["MM_CT_REC"] / out["RT"], 1.0, 5e-3, "rebuilt deep resistivity with oil");

        // 3. The dual-water model gives the bound water its own conductivity and cannot rebuild
        //    the same logs.
        let (res, dual) = conductivity_run(SwModel::DualWaterNonlinear, false, false, None, true);
        assert!(res.error.is_none() && res.wells[0].error.is_none(), "{:?} {:?}", res.error, res.wells[0].error);
        assert!(dual["MM_RECON"] > 0.2 || (dual["MM_PHIT"] - 0.25).abs() > 0.003, "dual water is a different equation: misfit {}, PHIT {}", dual["MM_RECON"], dual["MM_PHIT"]);

        // 4. A special fluid read by the flushed resistivity under Archie is refused by name.
        let (res, _) = conductivity_run(SwModel::ArchieTotal, false, true, None, true);
        let message = res.error.or_else(|| res.wells.first().and_then(|w| w.error.clone())).unwrap_or_default();
        assert!(message.contains("special fluid") && message.contains("Archie equation") && message.contains("dual_water_nonlinear"), "{message}");
    }

    /// With the dual-water or the Archie equation inside the inversion, the water/hydrocarbon split
    /// is the inversion's own (docs/multimin_ref_spec.md section E7): no saturation is recomputed
    /// from the resistivity afterwards. Pinned from both sides. A resistivity twenty times what
    /// the rock gives asks for more oil than a 0.05 maximum allows: the oil stays inside its
    /// maximum in both zones, and the run publishes no unlimited twin, because no root was
    /// clipped. With the rock's own logs and the same low maximum out of the way, the saturations
    /// come back - so a version that simply held the oil down would fail the second half, and a
    /// version that recomputed the split from the resistivity would fail the first.
    #[test]
    fn with_the_equation_inside_the_inversion_the_split_is_the_inversions_own_and_a_fluid_keeps_its_maximum() {
        for (model, archie_logs, twin) in [(SwModel::DualWaterNonlinear, false, "MM_SWT_DW"), (SwModel::ArchieTotal, true, "MM_SWT_ARCH")] {
            let (res, out) = conductivity_run_squeezed(model, true, false, None, archie_logs, Some((0.05, 20.0)));
            assert!(res.error.is_none() && res.wells[0].error.is_none(), "{model:?}: {:?} {:?}", res.error, res.wells[0].error);
            assert!(out["VOL_OIL_SW"] <= 0.05 + 1e-6, "{model:?}: unflushed oil {} is above its maximum 0.05", out["VOL_OIL_SW"]);
            assert!(out["VOL_OIL_SXO"] <= 0.05 + 1e-6, "{model:?}: flushed oil {} is above its maximum 0.05", out["VOL_OIL_SXO"]);
            assert!(out["VOL_OIL_SW"] > 0.04, "{model:?}: the resistivity asks for all the oil the maximum allows, got {}", out["VOL_OIL_SW"]);
            assert!(!res.outputs.iter().any(|name| name == twin), "{model:?}: {twin} was published, but no root was clipped: {:?}", res.outputs);

            let (res, out) = conductivity_run_squeezed(model, true, false, None, archie_logs, Some((0.5, 1.0)));
            assert!(res.error.is_none() && res.wells[0].error.is_none(), "{model:?}: {:?} {:?}", res.error, res.wells[0].error);
            assert!((out["MM_SWT"] - 0.17 / 0.25).abs() < 5e-3, "{model:?}: total water saturation {}", out["MM_SWT"]);
            assert!((out["VOL_OIL_SW"] - 0.08).abs() < 3e-3, "{model:?}: unflushed oil {}", out["VOL_OIL_SW"]);
        }
    }

    /// The 95 % chi-square values, against the standard table and the one closed form.
    #[test]
    fn the_chi_square_limit_matches_the_standard_table() {
        for (k, want) in [(1, 3.841459), (2, 5.991465), (3, 7.814728), (4, 9.487729), (5, 11.070498), (6, 12.591587), (7, 14.067140), (8, 15.507313), (10, 18.307038), (20, 31.410433)] {
            assert!((chi_square_95(k) - want).abs() < 2e-6, "k = {k}: {} against {want}", chi_square_95(k));
        }
        // Two degrees of freedom is an exponential: the limit is -2 ln(0.05) exactly.
        assert!((chi_square_95(2) + 2.0 * 0.05f64.ln()).abs() < 1e-12);
        assert!(chi_square_95(0).is_nan());
    }

    /// QUALITY is the squared misfit divided by the 95 % chi-square value for (tools + ties - 3),
    /// the scale the reference suite's quality curve is on (docs/multimin_ref_spec.md section K2).
    /// Pinned from both sides: a model whose only tie is unity and a model that also holds the
    /// pore-volume tie and bound water in both zones give different divisors for the same four
    /// tools, so a fixed divisor, or one that counted only the tools, would pass one and fail the
    /// other; and with three equations there is no quality value, never a zero or an infinity.
    #[test]
    fn quality_is_the_misfit_on_the_chi_square_scale_of_tools_plus_ties_less_three() {
        let run = |comps: Vec<Component>, keys: &[&str]| -> (Vec<f32>, Vec<f32>) {
            let n = 12usize;
            let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
            let conn = Connection::open_in_memory().unwrap();
            crate::db::create_schema(&conn).unwrap();
            let wid = uuid::Uuid::new_v4();
            let well = wid.to_string();
            crate::db::insert_well(&conn, wid, "MM-QUALITY", None, None, None).unwrap();
            // Logs no rock in the model can rebuild exactly, and different at every depth.
            let ramp = |lo: f32, hi: f32| -> Vec<f32> { (0..n).map(|i| lo + (hi - lo) * i as f32 / (n - 1) as f32).collect() };
            crate::db::insert_standard_curves_as_opened_project(&conn, wid, depth, ramp(40.0, 110.0), vec![2.0; n], ramp(0.30, 0.12), ramp(2.20, 2.62), ramp(70.0, 95.0), vec![f32::NAN; n]).unwrap();
            let db = Mutex::new(conn);
            let sigma = |k: &str| match k {
                "RHOB" => 0.03,
                "NPHI" => 0.03,
                "DT" => 2.0,
                _ => 6.0,
            };
            let res = run_sandimin(
                &db,
                &SandiminRequest {
                    input_set: None,
                    output_set: None,
                    custody: crate::workflow::test_run_custody(),
                    components: comps,
                    tools: keys.iter().map(|k| ToolSpec { key: k.to_string(), curve: k.to_string(), sigma: sigma(k) }).collect(),
                    apply_well_ids: vec![well.clone()],
                    output_prefix: "MM".into(),
                    unity: true,
                    fluid: None,
                    ftemp_curve: None,
                    recon_qc: false,
                    normalized: false,
                    sw_model: SwModel::LinearDw,
                    porosity_source: PorositySource::Cec,
                    enforce_porosity: true,
                    enforce_bndwat: true,
                    enforce_water_mud: true,
                    sigma_constraint: 0.01,
                    zone: None,
                    fluid_responses: None,
                    neutron_excavation: false,
                },
                None,
            );
            assert!(res.error.is_none() && res.wells[0].error.is_none(), "{:?} {:?}", res.error, res.wells[0].error);
            assert!(res.outputs.iter().any(|o| o == "MM_QUALITY"), "{:?}", res.outputs);
            let c = db.lock().unwrap();
            let cols = fetch_curve_frame(&c, &well, &["MM_RECON".to_string(), "MM_QUALITY".to_string()]).unwrap().1;
            (cols["MM_RECON"].clone(), cols["MM_QUALITY"].clone())
        };
        let mut shared = lib_get("Water Sxo");
        shared.zone = String::new();
        let four = ["RHOB", "NPHI", "DT", "GR"];
        let on_scale = |recon: &[f32], quality: &[f32], tools: f64, freedom: usize, what: &str| {
            let factor = (tools / chi_square_95(freedom)).sqrt();
            let mut checked = 0;
            for (r, q) in recon.iter().zip(quality) {
                assert_eq!(r.is_finite(), q.is_finite(), "{what}: a solved depth has both");
                if r.is_finite() {
                    assert!(*r > 0.05, "{what}: the fixture has a real misfit: {r}");
                    assert!((*q as f64 - *r as f64 * factor).abs() < 1e-4 * (1.0 + *q as f64), "{what}: quality {q}, misfit {r}, factor {factor}");
                    checked += 1;
                }
            }
            assert!(checked >= 6, "{what}: {checked} depths checked");
        };

        // 1. Unity is the only tie: 4 tools + 1 tie - 3 = 2.
        let (recon, quality) = run(vec![lib_get("Quartz"), lib_get("Illite"), shared.clone()], &four);
        on_scale(&recon, &quality, 4.0, 2, "unity only");

        // 2. Unity, the pore-volume tie, and bound water in both zones: 4 tools + 4 ties - 3 = 5.
        let (recon, quality) = run(vec![lib_get("Quartz"), lib_get("Illite"), lib_get("Water Sxo"), lib_get("Water Sw"), lib_get("BoundWater")], &four);
        on_scale(&recon, &quality, 4.0, 5, "unity, pore volume and two bound-water ties");

        // 3. Two tools and unity are three equations: a misfit, and no quality value.
        let (recon, quality) = run(vec![lib_get("Quartz"), shared], &["RHOB", "NPHI"]);
        assert!(recon.iter().any(|r| r.is_finite()), "the run still solves");
        assert!(quality.iter().all(|q| q.is_nan()), "three equations give no quality value: {quality:?}");
    }

    /// A minimum volume is a hard lower bound, held by solving the same problem measured from the
    /// minimums (docs/multimin_ref_spec.md section E4). Pinned from both sides: where the logs
    /// ask for less than the minimum the component sits exactly on it and the rest of the rock is
    /// the best fit around it - checked against the one-variable problem solved by hand - and
    /// where the logs ask for more the minimum changes nothing. A solve that clipped the volume up
    /// afterwards would hold the minimum and miss the best fit; one that ignored the minimum
    /// would pass the second half alone.
    #[test]
    fn a_minimum_volume_is_held_and_the_rest_of_the_rock_is_solved_around_it() {
        // Three minerals on the unity plane and two logs: density-like and gamma-ray-like rows.
        let a = vec![vec![2.65 / 0.02, 2.55 / 0.02, 3.00 / 0.02], vec![20.0 / 5.0, 180.0 / 5.0, 90.0 / 5.0]];
        let logs = |v: [f64; 3]| -> Vec<f64> { a.iter().map(|row| row.iter().zip(v).map(|(x, y)| x * y).sum()).collect() };
        let (unity, hi) = (vec![1.0; 3], vec![1.0; 3]);
        let lo = [0.0, 0.0, 0.05];

        // 1. The logs come from a rock with 1 % of the third mineral; the minimum is 5 %.
        let b = logs([0.59, 0.40, 0.01]);
        let held = solve_boxed_lsq(&a, &b, Some(&unity), &lo, &hi, 3).unwrap();
        assert!(held.converged);
        assert!((held.v[2] - 0.05).abs() < 1e-12, "the mineral sits on its minimum: {}", held.v[2]);
        assert!((held.v.iter().sum::<f64>() - 1.0).abs() < 1e-12, "unity holds: {:?}", held.v);
        // With v2 = 0.05 and v0 + v1 = 0.95 the misfit is a parabola in v0; its minimum by hand.
        let (d, c): (Vec<f64>, Vec<f64>) = a.iter().zip(&b).map(|(row, bi)| (row[0] - row[1], bi - 0.95 * row[1] - 0.05 * row[2])).unzip();
        let by_hand = d.iter().zip(&c).map(|(d, c)| d * c).sum::<f64>() / d.iter().map(|d| d * d).sum::<f64>();
        assert!((held.v[0] - by_hand).abs() < 1e-9, "the rest is the best fit around the minimum: {} against {by_hand}", held.v[0]);
        let free = solve_bounded_lsq(&a, &b, Some(&unity), &hi, 3).unwrap();
        assert!((free.v[2] - 0.01).abs() < 1e-9, "without the minimum the logs give 1 %: {}", free.v[2]);

        // 2. The logs ask for 20 %: the minimum is not reached and the answer is the free one.
        let b = logs([0.40, 0.40, 0.20]);
        let above = solve_boxed_lsq(&a, &b, Some(&unity), &lo, &hi, 3).unwrap();
        let free = solve_bounded_lsq(&a, &b, Some(&unity), &hi, 3).unwrap();
        for (x, y) in above.v.iter().zip(&free.v) {
            assert!((x - y).abs() < 1e-9, "a minimum the rock already exceeds changes nothing: {:?} against {:?}", above.v, free.v);
        }
        assert!((above.v[2] - 0.20).abs() < 1e-9);

        // 3. A maximum on another mineral still binds at its own value while the minimum is held:
        // the box is measured from the minimums, and its far side has to move with it.
        let capped = [1.0, 0.30, 1.0];
        let b_cap = logs([0.25, 0.70, 0.05]);
        let both = solve_boxed_lsq(&a, &b_cap, Some(&unity), &lo, &capped, 3).unwrap();
        assert!((both.v[1] - 0.30).abs() < 1e-9, "the capped mineral sits on its maximum, not short of it: {}", both.v[1]);
        assert!(both.v[2] >= 0.05 - 1e-12 && (both.v.iter().sum::<f64>() - 1.0).abs() < 1e-12, "{:?}", both.v);

        // 4. With no minimum at all this is the same call, to the last bit.
        let same = solve_boxed_lsq(&a, &b, Some(&unity), &[0.0; 3], &hi, 3).unwrap();
        assert_eq!(same.v.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), free.v.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
    }

    /// A minimum that cannot be honoured stops the run and names the component and the box.
    #[test]
    fn a_minimum_volume_that_cannot_be_honoured_is_refused_by_name() {
        let dry = || vec![lib_get("Quartz"), lib_get("Orthoclase"), lib_get("Water Sxo"), lib_get("Water Sw")];
        let refused = |comps: Vec<Component>, model: SwModel, phrase: &str| {
            let (res, _) = wet_shale_run(comps, 0.0, model, 0.30, 0.20);
            let message = res.error.clone().unwrap_or_default();
            assert!(message.contains(phrase), "expected a refusal naming '{phrase}', got: {message}");
            assert!(message.contains("Min"), "the refusal names the box to change: {message}");
        };
        let with = |index: usize, min: f64, max: Option<f64>| {
            let mut comps = dry();
            comps[index].min_vol = min;
            if let Some(max) = max {
                comps[index].max_vol = max;
            }
            comps
        };
        refused(with(2, 0.05, None), SwModel::LinearDw, "is a fluid and has a minimum volume");
        refused(with(1, 0.30, Some(0.20)), SwModel::LinearDw, "above its maximum");
        refused(with(1, -0.10, None), SwModel::LinearDw, "between 0 and 1");
        let mut two = dry();
        two[0].min_vol = 0.60;
        two[1].min_vol = 0.40;
        refused(two, SwModel::LinearDw, "leaves no room");
        let mut wet = wet_shale_parts(5.0);
        wet[0].min_vol = 0.05;
        refused(wet, SwModel::Indonesia, "the model has a wet clay/shale");
    }

    /// One rock for the special-fluid test: quartz 0.50, wet shale 0.30, pore volume 0.20. The
    /// unflushed zone holds water; in the flushed zone 0.03 of the pore volume is a special fluid
    /// with round, heavy responses. The logs are built the way the reference's own results show
    /// (docs/multimin_ref_spec.md section E3): the nuclear logs see the special fluid, and the
    /// flushed-zone resistivity is the equation with the special fluid LEFT OUT. `in_model` puts
    /// the special fluid in the model or leaves it out; `density` is its typed density.
    fn special_fluid_run(in_model: bool, density: f64) -> (SandiminResult, HashMap<String, f32>) {
        let props = FluidProps { m: 1.8, n: 1.8, ..live_oil_props("WATER") };
        let fc = fluid_calc(&props);
        let mut special = lib_get("Special Sxo");
        for (key, value) in [("RHOB", 4.0), ("NPHI", 0.0), ("GR", 0.0), ("DT", 189.0), ("U", 1000.0)] {
            special.endpoints.insert(key.to_string(), value);
        }
        let mut parts = wet_shale_parts(5.0);
        parts.insert(3, special);
        // [quartz, wet shale, flushed water, special, unflushed water]
        let truth = [0.50, 0.30, 0.17, 0.03, 0.20];
        let log = |key: &str| parts.iter().zip(truth).filter(|(c, _)| c.zone != "U").map(|(c, v)| c.endpoints[&key.to_string()] * v).sum::<f64>() as f32;
        let reference = IndonesiaWet { shale: 1, rsh: 5.0, k: 1.0, m: 1.8, n: 1.8, a: 1.0 };
        let rt = indonesia_root_c(&reference, &truth, &[4], &[4], fc.cw).powi(-2) as f32;
        let rxo = indonesia_root_c(&reference, &truth, &[2], &[2], fc.cmf).powi(-2) as f32;
        let n = 6usize;
        let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let wid = uuid::Uuid::new_v4();
        let well = wid.to_string();
        crate::db::insert_well(&conn, wid, "MM-SPECIAL", None, None, None).unwrap();
        crate::db::insert_standard_curves_as_opened_project(&conn, wid, depth.clone(), vec![log("GR"); n], vec![rt; n], vec![log("NPHI"); n], vec![log("RHOB"); n], vec![log("DT"); n], vec![f32::NAN; n]).unwrap();
        crate::equations::write_computed_curves_batch(&conn, &well, &depth, &[("RXO_SPC", &vec![rxo; n][..])]).unwrap();
        let db = Mutex::new(conn);
        let mut comps = parts.clone();
        comps[3].endpoints.insert("RHOB".to_string(), density);
        if !in_model {
            comps.remove(3);
        }
        let res = run_sandimin(
            &db,
            &SandiminRequest {
                input_set: None,
                output_set: None,
                custody: crate::workflow::test_run_custody(),
                components: comps,
                tools: vec![
                    ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.0264 },
                    ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.014 },
                    ToolSpec { key: "GR".into(), curve: "GR".into(), sigma: 6.0 },
                    ToolSpec { key: "CT".into(), curve: "RES_DEEP".into(), sigma: 0.0 },
                    ToolSpec { key: "CXO".into(), curve: "RXO_SPC".into(), sigma: 0.0 },
                ],
                apply_well_ids: vec![well.clone()],
                output_prefix: "MM".into(),
                unity: true,
                fluid: Some(props),
                ftemp_curve: None,
                recon_qc: false,
                normalized: false,
                sw_model: SwModel::Indonesia,
                porosity_source: PorositySource::WetClayPorosity,
                enforce_porosity: true,
                enforce_bndwat: true,
                enforce_water_mud: true,
                sigma_constraint: 1e-4,
                zone: None,
                fluid_responses: None,
                neutron_excavation: false,
            },
            None,
        );
        let mut means = HashMap::new();
        if res.error.is_none() {
            let c = db.lock().unwrap();
            let mut names: Vec<String> = ["MM_PHIE", "MM_PHIT", "MM_SWT", "MM_SXOT", "MM_VSH", "MM_RECON", "VOL_QUARTZ", "VOL_WATER_SXO"].iter().map(|s| s.to_string()).collect();
            if in_model {
                names.push("VOL_SPECIAL_SXO".to_string());
            }
            let cols = fetch_curve_frame(&c, &well, &names).unwrap().1;
            for name in names {
                let v: Vec<f32> = cols[&name].iter().copied().filter(|x| x.is_finite()).collect();
                means.insert(name, if v.is_empty() { f32::NAN } else { v.iter().sum::<f32>() / v.len() as f32 });
            }
        }
        (res, means)
    }

    /// A special fluid is pore space filled with something that is neither water nor
    /// hydrocarbon. What it does in each equation was read off the reference's own results
    /// (docs/multimin_ref_spec.md section E3), and each rule is in this one rock: the nuclear logs
    /// see it with its typed responses; it is part of the flushed pore volume that balances the
    /// unflushed one; the conductivity equation leaves it out; it counts as water for the mud rule
    /// and for the flushed-zone saturation; and its responses are never computed. Pinned from both
    /// sides: with the special fluid in the model the rock comes back and the logs are rebuilt, and
    /// with it left out of the model the same logs cannot be rebuilt.
    #[test]
    fn a_special_fluid_fills_flushed_pore_space_is_left_out_of_the_conductivity_equation_and_counts_as_water() {
        let near = |got: f32, want: f32, what: &str| assert!((got - want).abs() < 2e-3, "{what}: got {got}, want {want}");
        let (res, out) = special_fluid_run(true, 4.0);
        assert!(res.error.is_none() && res.wells[0].error.is_none(), "{:?} {:?}", res.error, res.wells[0].error);
        near(out["VOL_QUARTZ"], 0.50, "quartz");
        near(out["MM_VSH"], 0.30, "wet shale");
        near(out["VOL_SPECIAL_SXO"], 0.03, "the special fluid");
        near(out["VOL_WATER_SXO"], 0.17, "flushed-zone water");
        near(out["MM_PHIE"], 0.20, "effective porosity is the unflushed pore volume");
        near(out["MM_PHIT"], 0.20 + 0.30 * 0.30, "total porosity adds the shale's own");
        near(out["MM_SWT"], 1.0, "a water-bearing rock");
        near(out["MM_SXOT"], 1.0, "the special fluid counts as water in the flushed zone");
        assert!(out["MM_RECON"] < 0.01, "every log is rebuilt, the flushed resistivity included: misfit {}", out["MM_RECON"]);

        let (_, without) = special_fluid_run(false, 4.0);
        assert!(without["MM_RECON"] > 0.1, "without the special fluid in the model the logs cannot be rebuilt: misfit {}", without["MM_RECON"]);

        // Its responses are typed, never computed, and no density typed is a refusal.
        let mut special = lib_get("Special Sxo");
        special.endpoints.insert("RHOB".to_string(), 4.0);
        let comps = vec![lib_get("Quartz"), lib_get("Water Sxo"), special, lib_get("Water Sw")];
        assert!(seen_fluids(&comps, true).iter().all(|(i, _)| *i != 2), "a special fluid is never given a computed response");
        let zs = classify(&comps);
        assert_eq!((zs.x_fluids.clone(), zs.x_cond.clone(), zs.x_spc.clone()), (vec![1, 2], vec![1], vec![2]), "pore volume, but not in the conductivity equation");
        let (refused, _) = special_fluid_run(true, 0.0);
        let message = refused.error.clone().unwrap_or_default();
        assert!(message.contains("special fluid with no density") && message.contains("RHOB"), "{message}");
        let mut unflushed = lib_get("Special Sxo");
        unflushed.zone = "U".into();
        unflushed.endpoints.insert("RHOB".to_string(), 4.0);
        let mut parts = wet_shale_parts(5.0);
        parts.push(unflushed);
        let (refused, _) = wet_shale_run(parts, 0.0, SwModel::Indonesia, 0.30, 0.20);
        let message = refused.error.clone().unwrap_or_default();
        assert!(message.contains("special fluid outside the flushed zone") && message.contains("Special Sxo"), "{message}");
    }

    /// A wet-shale rock run through the whole solver. `oil` is the oil fraction of the pore space
    /// (the same in both zones). Returns the result and the mean of each named curve.
    fn wet_shale_run(mut comps: Vec<Component>, oil: f64, model: SwModel, shale_volume: f64, pore: f64) -> (SandiminResult, HashMap<String, f32>) {
        let props = FluidProps { m: 1.8, n: 1.8, ..live_oil_props("OIL") };
        let cw = fluid_calc(&props).cw;
        if oil > 0.0 {
            comps.insert(3, lib_get("Oil Sxo"));
            comps.push(lib_get("Oil Sw"));
        }
        let truth: Vec<f64> = comps
            .iter()
            .map(|c| match (c.kind.as_str(), c.fluid_type.as_str()) {
                ("fluid", "oil") => pore * oil,
                ("fluid", _) => pore * (1.0 - oil),
                ("clay", _) => shale_volume,
                _ => 1.0 - shale_volume - pore,
            })
            .collect();
        let zs = classify(&comps);
        let log = |key: &str| comps.iter().zip(&truth).filter(|(c, _)| c.zone != "U").map(|(c, v)| c.endpoints[&key.to_string()] * v).sum::<f64>() as f32;
        // The resistivity the equation gives this rock; both zones read it, as under oil-base mud.
        let reference = IndonesiaWet { shale: 1, rsh: 5.0, k: 1.0, m: 1.8, n: 1.8, a: 1.0 };
        let rt = indonesia_root_c(&reference, &truth, &zs.u_fluids, &zs.u_water, cw).powi(-2) as f32;
        let n = 6usize;
        let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let wid = uuid::Uuid::new_v4();
        let well = wid.to_string();
        crate::db::insert_well(&conn, wid, "MM-WETSHALE", None, None, None).unwrap();
        crate::db::insert_standard_curves_as_opened_project(&conn, wid, depth, vec![log("GR"); n], vec![rt; n], vec![log("NPHI"); n], vec![log("RHOB"); n], vec![log("DT"); n], vec![f32::NAN; n]).unwrap();
        let db = Mutex::new(conn);
        let res = run_sandimin(
            &db,
            &SandiminRequest {
                input_set: None,
                output_set: None,
                custody: crate::workflow::test_run_custody(),
                components: comps,
                tools: vec![
                    ToolSpec { key: "RHOB".into(), curve: "RHOB".into(), sigma: 0.0264 },
                    ToolSpec { key: "NPHI".into(), curve: "NPHI".into(), sigma: 0.014 },
                    ToolSpec { key: "GR".into(), curve: "GR".into(), sigma: 6.0 },
                    ToolSpec { key: "CT".into(), curve: "RES_DEEP".into(), sigma: 0.0 },
                    ToolSpec { key: "CXO".into(), curve: "RES_DEEP".into(), sigma: 0.0 },
                ],
                apply_well_ids: vec![well.clone()],
                output_prefix: "MM".into(),
                unity: true,
                fluid: Some(props),
                ftemp_curve: None,
                recon_qc: false,
                normalized: false,
                sw_model: model,
                porosity_source: PorositySource::WetClayPorosity,
                enforce_porosity: true,
                enforce_bndwat: true,
                enforce_water_mud: true,
                sigma_constraint: 1e-4,
                zone: None,
                fluid_responses: None,
                neutron_excavation: false,
            },
            None,
        );
        let mut means = HashMap::new();
        if res.error.is_none() {
            let c = db.lock().unwrap();
            let names: Vec<String> = ["MM_PHIE", "MM_PHIT", "MM_SWE", "MM_SWT", "MM_VSH", "MM_RECON", "VOL_QUARTZ"].iter().map(|s| s.to_string()).collect();
            let cols = fetch_curve_frame(&c, &well, &names).unwrap().1;
            for name in names {
                let v: Vec<f32> = cols[&name].iter().copied().filter(|x| x.is_finite()).collect();
                means.insert(name, if v.is_empty() { f32::NAN } else { v.iter().sum::<f32>() / v.len() as f32 });
            }
        }
        (res, means)
    }

    /// A wet clay/shale is solved with the Indonesia equation inside the inversion, and it needs no
    /// hydrocarbon to do so (docs/multimin_ref_spec.md E2). Its porosity counts toward total
    /// porosity as bound water. Pinned from both sides: with the right shale resistivity the rock
    /// the logs were built from comes back and the logs are rebuilt; with a shale four times more
    /// resistive the same logs give another porosity, so a solve that ignored the shale term of
    /// the equation fails one half or the other.
    #[test]
    fn a_wet_shale_is_solved_with_the_indonesia_equation_inside_the_inversion() {
        let near = |got: f32, want: f32, what: &str| assert!((got - want).abs() < 2e-3, "{what}: got {got}, want {want}");
        let (res, out) = wet_shale_run(wet_shale_parts(5.0), 0.0, SwModel::Indonesia, 0.30, 0.20);
        assert!(res.error.is_none() && res.wells[0].error.is_none(), "{:?} {:?}", res.error, res.wells[0].error);
        near(out["VOL_QUARTZ"], 0.50, "quartz");
        near(out["MM_VSH"], 0.30, "wet shale");
        near(out["MM_PHIE"], 0.20, "effective porosity is the free water");
        near(out["MM_PHIT"], 0.20 + 0.30 * 0.30, "total porosity adds the shale's own porosity");
        near(out["MM_SWE"], 1.0, "a water-bearing rock");
        near(out["MM_SWT"], 1.0, "a water-bearing rock, total");
        assert!(out["MM_RECON"] < 0.01, "the logs are rebuilt: misfit {}", out["MM_RECON"]);
        assert!(!res.outputs.iter().any(|o| o.contains("SWE_INDO")), "no closed form was applied afterwards, so there is no unclipped twin: {:?}", res.outputs);

        // Density and neutron hold porosity near the truth whatever the shale resistivity is, so
        // the sharp sign that the shale term is in the fit is that the logs can no longer be rebuilt.
        let (_, other) = wet_shale_run(wet_shale_parts(20.0), 0.0, SwModel::Indonesia, 0.30, 0.20);
        assert!(other["MM_RECON"] > 0.1, "with another shale resistivity the logs cannot be rebuilt: misfit {}", other["MM_RECON"]);
        assert!((other["MM_PHIE"] - 0.20).abs() > 0.005, "and the porosity moves: {}", other["MM_PHIE"]);
    }

    /// With hydrocarbon the same equation carries the water saturation, so it is recovered too.
    #[test]
    fn a_wet_shale_model_with_oil_gets_its_water_saturation_from_the_same_equation() {
        let (res, out) = wet_shale_run(wet_shale_parts(5.0), 0.6, SwModel::Indonesia, 0.20, 0.30);
        assert!(res.error.is_none() && res.wells[0].error.is_none(), "{:?} {:?}", res.error, res.wells[0].error);
        assert!((out["MM_PHIE"] - 0.30).abs() < 5e-3, "effective porosity {}", out["MM_PHIE"]);
        assert!((out["MM_SWE"] - 0.40).abs() < 1e-2, "water saturation {}", out["MM_SWE"]);
        assert!((out["MM_VSH"] - 0.20).abs() < 5e-3, "wet shale {}", out["MM_VSH"]);
    }

    /// What a wet clay/shale cannot be combined with is refused by name, with the control to fix.
    #[test]
    fn a_wet_shale_model_that_cannot_be_solved_is_refused_by_name() {
        let refusal = |comps: Vec<Component>, model: SwModel| wet_shale_run(comps, 0.0, model, 0.30, 0.20).0.error.unwrap_or_default();
        let no_resistivity = refusal(wet_shale_parts(0.0), SwModel::Indonesia);
        assert!(no_resistivity.contains("has no resistivity") && no_resistivity.contains("Shale resistivity"), "{no_resistivity}");
        let wrong_equation = refusal(wet_shale_parts(5.0), SwModel::LinearDw);
        assert!(wrong_equation.contains("the saturation equation is not Indonesia"), "{wrong_equation}");
        let mut with_bound_water = wet_shale_parts(5.0);
        with_bound_water.push(lib_get("BoundWater"));
        let twice = refusal(with_bound_water, SwModel::Indonesia);
        assert!(twice.contains("a wet clay/shale and a bound-water component"), "{twice}");
        let mut two = wet_shale_parts(5.0);
        let mut second = two[1].clone();
        second.name = "Wet Shale 2".into();
        two.insert(2, second);
        let several = refusal(two, SwModel::Indonesia);
        assert!(several.contains("more than one wet clay/shale"), "{several}");
    }

    /// A SandiMin run records the unit of each curve it writes. Until it did, a plot refused
    /// every SandiMin result as a curve of unknown quantity, and the pane's own reconstruction
    /// scatter dropped each tool without a word. Pinned from both sides: a rebuilt log and the
    /// grain density take the unit of the log the run READ - a constant would pass on a g/cc
    /// well and be wrong on the next - and where that log states no unit none is recorded, so
    /// the plot still refuses that one curve while every other curve of the run plots. A run
    /// states units for the curves it produced and for no other: a zone run whose model drops a
    /// tool rewrites that tool's curves to clear them, and must not take their units with it.
    /// An older project gets the same units once, when it is opened - from the run that
    /// produced a curve where the run that holds it only cleared it, through a restore, never
    /// over a unit already stated, and never for a curve that is not SandiMin's.
    #[test]
    fn a_sandimin_run_records_the_unit_of_each_curve_it_writes_and_a_rebuilt_log_takes_the_unit_of_the_log_it_read() {
        let (quartz, illite) = (lib_get("Quartz"), lib_get("Illite"));
        let mut water = lib_get("Water Sxo");
        water.name = "Water".into();
        water.zone = String::new();
        let comps = [quartz.clone(), illite.clone(), water.clone()];
        // One well of quartz 0.6, illite 0.2, water 0.2 with a zone of two samples.
        // `density_unit` is what the imported density log says it is in.
        let project = |density_unit: Option<&str>| -> (Mutex<Connection>, String) {
            let log = |key: &str| comps.iter().zip([0.6, 0.2, 0.2]).map(|(c, v)| c.endpoints[key] * v).sum::<f64>() as f32;
            let n = 6usize;
            let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
            let conn = Connection::open_in_memory().unwrap();
            crate::db::create_schema(&conn).unwrap();
            let wid = uuid::Uuid::new_v4();
            crate::db::insert_well(&conn, wid, "SANDI-UNIT", None, None, None).unwrap();
            crate::db::insert_standard_curves_as_opened_project(&conn, wid, depth, vec![log("GR"); n], vec![10.0; n], vec![log("NPHI"); n], vec![log("RHOB"); n], vec![80.0; n], vec![f32::NAN; n]).unwrap();
            let well = wid.to_string();
            conn.execute("UPDATE curve_meta SET unit = ?1 WHERE well_id = ?2 AND upper(mnemonic) = 'RHOB'", duckdb::params![density_unit, well]).unwrap();
            crate::db::upsert_md_zone(&conn, &well, "Sand A", 2001.0, 2002.0).unwrap();
            (Mutex::new(conn), well)
        };
        // The per-tool rebuilt logs are on; the normalised volumes as asked.
        let run = |db: &Mutex<Connection>, well: &str, tools: &[(&str, f64)], prefix: &str, normalized: bool, zone: Option<&str>| -> SandiminResult {
            let res = run_sandimin(
                db,
                &SandiminRequest {
                    input_set: None,
                    output_set: None,
                    custody: crate::workflow::test_run_custody(),
                    components: comps.to_vec(),
                    tools: tools.iter().map(|(key, sigma)| ToolSpec { key: key.to_string(), curve: key.to_string(), sigma: *sigma }).collect(),
                    apply_well_ids: vec![well.to_string()],
                    output_prefix: prefix.into(),
                    unity: true,
                    fluid: None,
                    ftemp_curve: None,
                    recon_qc: true,
                    normalized,
                    sw_model: SwModel::default(),
                    porosity_source: PorositySource::default(),
                    enforce_porosity: true,
                    enforce_bndwat: true,
                    enforce_water_mud: true,
                    sigma_constraint: 0.01,
                    zone: zone.map(str::to_string),
                    fluid_responses: None,
                    neutron_excavation: false,
                },
                None,
            );
            assert!(res.error.is_none() && res.wells[0].error.is_none(), "the run failed: {:?} {:?}", res.error, res.wells.first().and_then(|w| w.error.clone()));
            res
        };
        const ALL: [(&str, f64); 3] = [("RHOB", 0.0264), ("NPHI", 0.014), ("GR", 6.0)];
        let unit = |db: &Mutex<Connection>, well: &str, name: &str| crate::db::curve_unit_for(&db.lock().unwrap(), well, name);
        let plots = |db: &Mutex<Connection>, well: &str, name: &str| crate::plotting::resolve_one_curve(&db.lock().unwrap(), well, name).map(|found| found.map(|curve| curve.quantity));
        // An older project: no unit recorded and the upgrade not yet made. Returns what it gave.
        let opened_as_older = |db: &Mutex<Connection>| -> usize {
            let conn = db.lock().unwrap();
            conn.execute("DELETE FROM curve_unit", []).unwrap();
            conn.execute_batch("CREATE TABLE IF NOT EXISTS project_meta (key VARCHAR PRIMARY KEY, value VARCHAR);").unwrap();
            conn.execute("DELETE FROM project_meta WHERE key = ?1", duckdb::params![OUTPUT_UNITS_KEY]).unwrap();
            backfill_output_units(&conn).unwrap()
        };

        // Every curve of the run has its unit, and each is the unit of what the curve is.
        let (db, well) = project(Some("g/cc"));
        let res = run(&db, &well, &ALL, "SM", true, None);
        for name in &res.outputs {
            assert!(unit(&db, &well, name).is_some(), "{name} was written with no unit; the run wrote {:?}", res.outputs);
        }
        for name in ["VOL_QUARTZ", "VOL_WATER", "VOL_QUARTZ_NORM", "SM_PHIE", "SM_PHIT", "SM_SWE", "SM_SWT", "SM_VSH", "SM_VSH_NORM", "SM_NPHI_REC"] {
            assert_eq!(unit(&db, &well, name).as_deref(), Some("v/v"), "{name} is a fraction");
        }
        for name in ["SM_RECON", "SM_QUALITY", "SM_RHOB_DIF", "SM_GR_DIF", "SM_SW_METHOD"] {
            assert_eq!(unit(&db, &well, name).as_deref(), Some("-"), "{name} has no dimension");
        }
        let gamma: Option<String> = db.lock().unwrap().query_row("SELECT unit FROM curve_meta WHERE well_id = ?1 AND upper(mnemonic) = 'GR'", duckdb::params![well], |row| row.get(0)).unwrap();
        assert!(gamma.is_some(), "the fixture's gamma ray states a unit");
        assert_eq!(unit(&db, &well, "SM_GR_REC"), gamma, "a rebuilt gamma ray is in the gamma ray's unit");
        assert_eq!(unit(&db, &well, "SM_RHOB_REC").as_deref(), Some("g/cc"));
        assert_eq!(unit(&db, &well, "SM_RHOG").as_deref(), Some("g/cc"), "the grain density is in the density log's unit");
        // So a plot reads them.
        assert_eq!(plots(&db, &well, "SM_PHIE").unwrap().as_deref(), Some("fraction"));
        assert_eq!(plots(&db, &well, "VOL_QUARTZ").unwrap().as_deref(), Some("fraction"));
        assert_eq!(plots(&db, &well, "SM_RHOB_REC").unwrap().as_deref(), Some("bulk_density"));
        assert_eq!(plots(&db, &well, "SM_RECON").unwrap().as_deref(), Some("dimensionless"));

        // The other side: the unit is the log's own, not a constant.
        let (metric, metric_well) = project(Some("kg/m3"));
        run(&metric, &metric_well, &ALL, "SM", true, None);
        assert_eq!(unit(&metric, &metric_well, "SM_RHOB_REC").as_deref(), Some("kg/m3"));
        assert_eq!(unit(&metric, &metric_well, "SM_RHOG").as_deref(), Some("kg/m3"));
        // And a log that states no unit gives none: not known is not guessed, for that curve only.
        let (bare, bare_well) = project(None);
        run(&bare, &bare_well, &ALL, "SM", true, None);
        assert_eq!(unit(&bare, &bare_well, "SM_RHOB_REC"), None);
        assert_eq!(unit(&bare, &bare_well, "SM_RHOG"), None);
        let refused = plots(&bare, &bare_well, "SM_RHOB_REC").unwrap_err();
        assert!(refused.contains("no declared source unit"), "{refused}");
        assert_eq!(unit(&bare, &bare_well, "SM_PHIE").as_deref(), Some("v/v"), "the other curves of that run keep their units");
        assert_eq!(unit(&bare, &bare_well, "SM_GR_REC"), gamma);
        // A run's own output family is read before the volumes: a prefix of VOL is not all fractions.
        let (vol, vol_well) = project(Some("g/cc"));
        run(&vol, &vol_well, &ALL, "VOL", true, None);
        assert_eq!(unit(&vol, &vol_well, "VOL_RHOB_REC").as_deref(), Some("g/cc"));
        assert_eq!(unit(&vol, &vol_well, "VOL_RECON").as_deref(), Some("-"));
        assert_eq!(unit(&vol, &vol_well, "VOL_QUARTZ").as_deref(), Some("v/v"));

        // A project whose SandiMin curves were written before units were recorded gets the same
        // units when it is opened - once, and never over a unit that is already stated. A curve
        // something else wrote gets none, whatever its name looks like.
        let before: Vec<(String, Option<String>)> = res.outputs.iter().map(|name| (name.clone(), unit(&db, &well, name))).collect();
        {
            let conn = db.lock().unwrap();
            let depth: Vec<f32> = (0..6).map(|i| 2000.0 + i as f32 * 0.5).collect();
            crate::equations::write_computed_curves_batch(&conn, &well, &depth, &[("VOL_NOT_SANDIMIN", &[0.5f32; 6]), ("SM_NOT_SANDIMIN_REC", &[1.0f32; 6])]).unwrap();
            conn.execute("DELETE FROM curve_unit", []).unwrap();
            crate::db::declare_curve_units(&conn, &well, &[("VOL_QUARTZ".to_string(), "%".to_string())]).unwrap();
            assert_eq!(backfill_output_units(&conn).unwrap(), before.len() - 1, "every curve but the one already stated");
        }
        for (name, was) in &before {
            let want = if name == "VOL_QUARTZ" { Some("%".to_string()) } else { was.clone() };
            assert_eq!(unit(&db, &well, name), want, "{name} after the project was opened");
        }
        assert_eq!(unit(&db, &well, "VOL_NOT_SANDIMIN"), None, "a curve SandiMin did not write is not its to label");
        assert_eq!(unit(&db, &well, "SM_NOT_SANDIMIN_REC"), None);
        {
            let conn = db.lock().unwrap();
            conn.execute("DELETE FROM curve_unit", []).unwrap();
            assert_eq!(backfill_output_units(&conn).unwrap(), 0, "it is done once for a project");
        }
        assert_eq!(unit(&db, &well, "SM_PHIE"), None);

        // A zone run whose model reads no gamma ray. It rewrites the whole-well run's gamma-ray
        // curves to clear them inside the zone, so they are now held under ITS name - and it
        // must not take their units with it. The grain density it writes itself.
        let (zoned, zoned_well) = project(Some("g/cc"));
        run(&zoned, &zoned_well, &ALL, "SM", true, None);
        let second = run(&zoned, &zoned_well, &ALL[..2], "SM", false, Some("Sand A"));
        let holder = |name: &str| -> i64 {
            zoned.lock().unwrap().query_row("SELECT max(s.version) FROM computed_curves c JOIN log_sets s ON s.set_id = c.set_id WHERE c.well_id = ?1 AND upper(c.curve_name) = ?2", duckdb::params![zoned_well, name], |row| row.get(0)).unwrap()
        };
        assert_eq!((holder("SM_PHIE"), holder("SM_GR_REC"), holder("SM_RHOG")), (2, 2, 2), "the zone run holds the curves it cleared as well as its own: {:?}", second.outputs);
        let after_zone_run = |what: &str| {
            assert_eq!(unit(&zoned, &zoned_well, "SM_GR_REC"), gamma, "{what}: the cleared rebuilt gamma ray keeps the gamma ray's unit");
            assert_eq!(unit(&zoned, &zoned_well, "SM_GR_DIF").as_deref(), Some("-"), "{what}: its residual keeps none");
            assert_eq!(unit(&zoned, &zoned_well, "SM_RHOG").as_deref(), Some("g/cc"), "{what}: the grain density is in the density log's unit");
            assert_eq!(unit(&zoned, &zoned_well, "SM_RHOB_REC").as_deref(), Some("g/cc"), "{what}");
            assert_eq!(unit(&zoned, &zoned_well, "SM_PHIE").as_deref(), Some("v/v"), "{what}");
        };
        after_zone_run("as written");
        // The same project opened as an older one: the run that holds those curves cannot speak
        // for them, so their units come from the run that produced them.
        assert!(opened_as_older(&zoned) > 0);
        after_zone_run("after the upgrade");

        // A restored version is held under a restore's name and carries the restored run's record.
        let first_set: String = zoned.lock().unwrap().query_row("SELECT CAST(set_id AS VARCHAR) FROM log_sets WHERE well_id = ?1 AND module = 'sandimin' AND version = 1", duckdb::params![zoned_well], |row| row.get(0)).unwrap();
        crate::ancestry::restore_log_set(&zoned.lock().unwrap(), &first_set).unwrap();
        let module: String = zoned.lock().unwrap().query_row("SELECT s.module FROM computed_curves c JOIN log_sets s ON s.set_id = c.set_id WHERE c.well_id = ?1 AND upper(c.curve_name) = 'SM_GR_REC' LIMIT 1", duckdb::params![zoned_well], |row| row.get(0)).unwrap();
        assert_eq!(module, "restore", "the restored curves are held by the restore");
        assert!(opened_as_older(&zoned) > 0);
        after_zone_run("after a restore and the upgrade");
    }
}
