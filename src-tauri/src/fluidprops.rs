//! Log responses of reservoir fluids from temperature, pressure, salinity and hydrocarbon gravity.
//!
//! What the density, neutron and photoelectric tools read in water, oil and gas is not a constant:
//! water at 250 degF is four per cent lighter than at surface, and an oil holding its solution gas
//! is far lighter than the stock-tank oil its API gravity describes. A typed endpoint is right at
//! one depth at best. This module computes the three responses a mineral solver needs, per fluid,
//! from published correlations. `docs/multimin_ref_spec.md` section F3 lists every source, what was
//! checked against the reference software's own computed responses, and how closely it agreed.
//!
//! A leaf module on purpose: no project types, no database, so the arithmetic can be compiled and
//! tested alone. Units in: temperature degF, pressure psi (absolute), salinity ppm NaCl-equivalent,
//! oil gravity degAPI (stock tank), gas gravity relative to air. Units out: g/cc, fraction, barns/cc.

/// What the logging tools read in one fluid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FluidResponse {
    /// True density at reservoir conditions (g/cc). Not what the density tool reads - see `rho_tool`.
    pub rho_reservoir: f64,
    /// What the density tool reads (g/cc): the electron density index run through the tool's
    /// limestone calibration. This is the density endpoint. In gas at low pressure it is negative,
    /// which is the calibration, not an error.
    pub rho_tool: f64,
    /// Hydrogen index (fraction) - the neutron endpoint.
    pub hi: f64,
    /// Volumetric photoelectric cross-section U (barns/cc) - the U endpoint, and the endpoint a PEF
    /// tool mixes with.
    pub u: f64,
}

impl FluidResponse {
    /// False when any member is not a number a solver can use.
    pub fn is_usable(&self) -> bool {
        self.rho_reservoir.is_finite() && self.rho_tool.is_finite() && self.hi.is_finite() && self.u.is_finite()
    }
}

/// Electron density index (g/cc) to the density tool's reading (g/cc). The tool is calibrated so
/// fresh-water-filled limestone reads its true bulk density, which gives this line (Schlumberger
/// Log Interpretation Principles/Applications, density log chapter).
fn tool_density(rho_e: f64) -> f64 {
    1.0704 * rho_e - 0.1883
}

// ---------------------------------------------------------------------------------------------
// Water
// ---------------------------------------------------------------------------------------------

/// Formation volume factor of GAS-SATURATED water: reservoir volume per unit volume at surface.
///
/// The fresh-water part is the three-term polynomial in pressure whose coefficients are quadratic
/// in temperature, published with the Hewlett-Packard Petroleum Fluids Pac (1982) as a fit of the
/// Dodson and Standing (1944) charts; the bracket is the salinity factor of Numbere, Brigham and
/// Standing (1977). Gas-saturated, not gas-free: formation water carries dissolved methane, and the
/// two coefficient sets differ by about 0.7 per cent in volume.
fn water_fvf(sal_ppm: f64, t_f: f64, p_psi: f64) -> f64 {
    const A: [[f64; 3]; 3] = [
        [0.9911, 6.35e-5, 8.5e-7],
        [-1.093e-6, -3.497e-9, 4.57e-12],
        [-5.0e-11, 6.429e-13, -1.43e-15],
    ];
    let term = |k: usize| A[k][0] + A[k][1] * t_f + A[k][2] * t_f * t_f;
    let fresh = term(0) + term(1) * p_psi + term(2) * p_psi * p_psi;
    let pct = sal_ppm * 1e-4; // weight per cent
    let d = t_f - 60.0;
    fresh * (1.0 + pct * (5.1e-8 * p_psi + (5.47e-6 - 1.95e-10 * p_psi) * d - (3.23e-8 - 8.5e-13 * p_psi) * d * d))
}

/// Electrons per unit mass (Z/A) and photoelectric index of water and of sodium chloride. A brine's
/// photoelectric index is the ELECTRON-weighted mean of the two, because Pe is a per-electron
/// quantity; mixing it by weight or by volume is the error the PEF-to-U conversion exists to avoid.
const ZA_WATER: f64 = 10.0 / 18.0153;
const ZA_NACL: f64 = 28.0 / 58.443;
const PE_WATER: f64 = 0.358;
const PE_NACL: f64 = 4.65;

/// Water (formation water or mud filtrate) at `t_f`, `p_psi` and `sal_ppm` NaCl-equivalent.
///
/// 1. surface density of the brine, 1 + 0.695e-6 per ppm, divided by the volume factor;
/// 2. electron density index 1.11 x true density (2 Z/A of water);
/// 3. hydrogen index = density x the fraction that is water, 1 - salinity.
pub fn water(sal_ppm: f64, t_f: f64, p_psi: f64) -> FluidResponse {
    let w = sal_ppm * 1e-6;
    let rho_reservoir = (1.0 + 6.95e-7 * sal_ppm) / water_fvf(sal_ppm, t_f, p_psi);
    let rho_e = 1.11 * rho_reservoir;
    let pe = ((1.0 - w) * ZA_WATER * PE_WATER + w * ZA_NACL * PE_NACL) / ((1.0 - w) * ZA_WATER + w * ZA_NACL);
    FluidResponse { rho_reservoir, rho_tool: tool_density(rho_e), hi: rho_reservoir * (1.0 - w), u: pe * rho_e }
}

// ---------------------------------------------------------------------------------------------
// Oil
// ---------------------------------------------------------------------------------------------

/// Oil holding the solution gas it can dissolve at `t_f` and `p_psi` - that is, oil at its bubble
/// point at reservoir pressure. Vasquez and Beggs (1980): solution gas-oil ratio, then the oil
/// formation volume factor, then the stock-tank oil and its dissolved gas put into that volume.
///
/// The correlation is published as TWO coefficient sets split at 30 degAPI, and 30 itself belongs
/// to the heavy set. `gas_sg` is the gas gravity at a 100 psig separator, which is the gravity the
/// correlation was fitted on.
pub fn oil(api: f64, gas_sg: f64, t_f: f64, p_psi: f64) -> FluidResponse {
    let (c1, c2, c3, b1, b2, b3) = if api <= 30.0 {
        (0.0362, 1.0937, 25.7240, 4.677e-4, 1.751e-5, -1.811e-8)
    } else {
        (0.0178, 1.1870, 23.9310, 4.670e-4, 1.100e-5, 1.337e-9)
    };
    let rs = c1 * gas_sg * p_psi.powf(c2) * (c3 * api / (t_f + 460.0)).exp(); // scf/STB
    let bo = 1.0 + b1 * rs + (t_f - 60.0) * (api / gas_sg) * (b2 + b3 * rs);
    let sg = 141.5 / (131.5 + api);
    // 0.0136 lb/ft3 per scf/STB of unit-gravity gas, in g/cc.
    let rho_reservoir = (sg + 0.0136 * 16.018463e-3 * gas_sg * rs) / bo;
    // 2 Z/A of a CH2 chain is 1.1406; its photoelectric index is 0.119.
    let rho_e = 1.1406 * rho_reservoir;
    let hi = 9.0 * rho_reservoir * (4.0 - 2.5 * rho_reservoir) / (16.0 - 2.5 * rho_reservoir);
    FluidResponse { rho_reservoir, rho_tool: tool_density(rho_e), hi, u: 0.119 * rho_e }
}

// ---------------------------------------------------------------------------------------------
// Gas
// ---------------------------------------------------------------------------------------------

/// Gas compressibility factor Z at pseudo-reduced temperature and pressure: the eight-constant
/// equation of state Dranchuk, Purvis and Robinson (1974) fitted to the Standing-Katz chart.
/// It is implicit in Z, so it is solved by damped substitution; non-convergence returns NaN
/// rather than the last iterate, because a Z that did not converge is not a Z.
pub fn z_factor(t_pr: f64, p_pr: f64) -> f64 {
    const A: [f64; 8] =
        [0.31506237, -1.0467099, -0.57832729, 0.53530771, -0.61232032, -0.10488813, 0.68157001, 0.68446549];
    let mut z = 1.0f64;
    for _ in 0..500 {
        let r = 0.27 * p_pr / (z * t_pr);
        let r2 = r * r;
        let next = 1.0
            + (A[0] + A[1] / t_pr + A[2] / t_pr.powi(3)) * r
            + (A[3] + A[4] / t_pr) * r2
            + A[4] * A[5] * r.powi(5) / t_pr
            + A[6] * r2 / t_pr.powi(3) * (1.0 + A[7] * r2) * (-A[7] * r2).exp();
        if !next.is_finite() {
            return f64::NAN;
        }
        if (next - z).abs() < 1e-12 {
            return next;
        }
        z = 0.5 * (z + next);
    }
    f64::NAN
}

/// Molar mass of air (g/mol) and the gas constant (J/mol/K) as the pair that goes with it.
const M_AIR: f64 = 28.97;
const R_GAS: f64 = 8.314;

/// Gas at `t_f` and `p_psi`. Pseudo-critical temperature and pressure from gas gravity are
/// Standing's (1977) fit for wet (condensate) gas, then Z, then the real-gas law.
///
/// The electron density and the photoelectric index need the gas's hydrogen-to-carbon ratio, which
/// gravity alone fixes if the gas is treated as the alkane CnH(2n+2) of the same molar mass - n is
/// 1 for methane and rises with gravity. Hydrogen index is 2.2 x density, the standard rule for a
/// light hydrocarbon.
pub fn gas(gas_sg: f64, t_f: f64, p_psi: f64) -> FluidResponse {
    let t_pc = 187.0 + 330.0 * gas_sg - 71.5 * gas_sg * gas_sg; // degR
    let p_pc = 706.0 - 51.7 * gas_sg - 11.1 * gas_sg * gas_sg; // psia
    let z = z_factor((t_f + 459.67) / t_pc, p_psi / p_pc);
    let molar = M_AIR * gas_sg;
    let kelvin = (t_f - 32.0) / 1.8 + 273.15;
    let rho_reservoir = molar * (p_psi * 6.894757) / (z * R_GAS * kelvin) / 1000.0;
    let carbons = (molar - 2.016) / 14.027;
    let electrons = 8.0 * carbons + 2.0;
    let rho_e = 2.0 * electrons / molar * rho_reservoir;
    // Per-electron photoelectric index of an element is (Z/10)^3.6.
    let pe = (6.0 * carbons * 0.6f64.powf(3.6) + (2.0 * carbons + 2.0) * 0.1f64.powf(3.6)) / electrons;
    FluidResponse { rho_reservoir, rho_tool: tool_density(rho_e), hi: 2.2 * rho_reservoir, u: pe * rho_e }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(got: f64, want: f64, tol: f64, what: &str) {
        assert!((got - want).abs() <= tol, "{what}: got {got}, want {want}");
    }

    fn same(got: FluidResponse, want: [f64; 4], what: &str) {
        close(got.rho_reservoir, want[0], 1e-9, &format!("{what} reservoir density"));
        close(got.rho_tool, want[1], 1e-9, &format!("{what} tool density"));
        close(got.hi, want[2], 1e-9, &format!("{what} hydrogen index"));
        close(got.u, want[3], 1e-9, &format!("{what} U"));
    }

    // The expected numbers below come from an independent implementation of the same published
    // chain, which was itself checked against the reference software's computed responses
    // (docs/multimin_ref_spec.md section F3). They pin the arithmetic, so a constant that moves
    // fails here by name.

    #[test]
    fn water_gets_lighter_with_heat_and_heavier_with_salt_and_pressure() {
        same(water(30_000.0, 200.0, 3000.0), [0.9873298831, 0.9847900766, 0.9577099866, 0.51464345], "brine");
        same(water(1_000.0, 120.0, 1500.0), [0.9919339502, 0.9902603713, 0.9909420162, 0.3982540721], "fresh water");
        same(water(150_000.0, 250.0, 5000.0), [1.047926215, 1.056787245, 0.890737283, 1.076330775], "strong brine");
        let base = water(30_000.0, 200.0, 3000.0);
        assert!(water(30_000.0, 260.0, 3000.0).rho_tool < base.rho_tool, "hotter water must be lighter");
        assert!(water(90_000.0, 200.0, 3000.0).rho_tool > base.rho_tool, "saltier water must be heavier");
        assert!(water(30_000.0, 200.0, 6000.0).rho_tool > base.rho_tool, "squeezed water must be heavier");
        // Salt adds density and photoelectric absorption but removes hydrogen.
        assert!(water(90_000.0, 200.0, 3000.0).hi < base.hi);
        assert!(water(90_000.0, 200.0, 3000.0).u > base.u);
    }

    #[test]
    fn oil_carries_its_solution_gas_and_thirty_api_belongs_to_the_heavy_set() {
        same(oil(35.0, 0.7, 200.0, 3000.0), [0.6914762716, 0.6559221629, 0.9904493127, 0.09385504241], "35 API");
        same(oil(30.0, 0.7, 200.0, 3000.0), [0.7398090153, 0.7149315247, 1.011872819, 0.1004153134], "30 API");
        same(oil(22.0, 0.65, 150.0, 1500.0), [0.8406452392, 0.838042293, 1.033416993, 0.1141019552], "22 API");
        // Far below stock-tank density, which is what makes a typed 0.85 wrong in a live oil.
        let stock_tank = 141.5 / (131.5 + 35.0);
        assert!(oil(35.0, 0.7, 200.0, 3000.0).rho_reservoir < stock_tank - 0.1);
        // More pressure dissolves more gas, so the oil gets lighter, not heavier.
        assert!(oil(35.0, 0.7, 200.0, 4500.0).rho_reservoir < oil(35.0, 0.7, 200.0, 3000.0).rho_reservoir);
        // The published split: 30.0 uses the heavy set, anything above it the light set, and the
        // two sets do not meet - so which side 30 falls on is a number, not a nicety.
        let just_above = oil(30.0001, 0.7, 200.0, 3000.0).rho_reservoir;
        assert!((oil(30.0, 0.7, 200.0, 3000.0).rho_reservoir - just_above).abs() > 0.005);
    }

    #[test]
    fn gas_follows_the_standing_katz_chart_and_reads_near_zero_on_the_density_tool() {
        close(z_factor(1.5, 3.0), 0.7764498876, 1e-9, "Z at Tpr 1.5, Ppr 3");
        close(z_factor(2.0, 5.0), 0.96150579, 1e-9, "Z at Tpr 2, Ppr 5");
        close(z_factor(1.2, 2.0), 0.5502454421, 1e-9, "Z at Tpr 1.2, Ppr 2");
        same(gas(0.65, 200.0, 3000.0), [0.1422604934, -0.00085486913, 0.3129730854, 0.01729365143], "0.65 gas");
        same(gas(0.8, 150.0, 1500.0), [0.1056277229, -0.05103726327, 0.2323809904, 0.01312792945], "0.80 gas");
        // An ideal gas at vanishing pressure.
        close(z_factor(1.5, 1e-6), 1.0, 1e-6, "Z at no pressure");
        // Denser with pressure, lighter with heat.
        assert!(gas(0.65, 200.0, 5000.0).rho_reservoir > gas(0.65, 200.0, 3000.0).rho_reservoir);
        assert!(gas(0.65, 280.0, 3000.0).rho_reservoir < gas(0.65, 200.0, 3000.0).rho_reservoir);
        assert!(gas(0.65, 200.0, 3000.0).is_usable());
        // Pure methane: one carbon, so the per-electron index is the methane value.
        let methane = gas(16.043 / M_AIR, 200.0, 3000.0);
        close(methane.u / ((methane.rho_tool + 0.1883) / 1.0704), 0.0954, 2e-4, "methane photoelectric index");
    }
}
