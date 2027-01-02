# the reference suite Multimin — extracted specification (from the reference install helpset, 2026-07-19)

Research basis for SandiBumi generalized multimin (multimin2) the reference suite-parity work.
Sources: `C:\Program Files\AspenTech\the reference install\doc\helpset\{MultiminModel, RF04_Multimin, PT07_Multimin, MultiminAnalysis, RF03_LogsMods}`.

## A. Flushed (X) / Unflushed (U) zone model

- One unknown vector v per depth frame: mineral volumes (single set, common to both zones) + TWO parallel fluid sets:
  X-zone (flushed): X Oil, X Gas, X OBM Filtrate, X BndW, X Irred Water, X FreeW, X Special Fluid, X Isolated, X Parallel.
  U-zone (unflushed): U Oil, U Gas, U BndW, U Irred Water, U FreeW, U Special Fluid, U Isolated, U Parallel.
- Limits: max 30 volumes, max 50 equations. nvol <= nequations + ntool_constraints.
- Zone assignment: only deep resistivity (CT) sees the U zone; ALL other tools respond to X-zone fluids. CXO sees X-zone fluids.
- Default response example (Quartz/Illite/Kaolinite + X Oil/X BndW/X FreeW + U Oil/U BndW/U FreeW):
  - RHO_COR: 2.65, 2.78, 2.62, 0.6341, 1.049, 1.049, 0,0,0 (G/C3)
  - TNPH_COR: -0.05, 0.247, 0.451, 0.9807, 0.9529, 0.9529, 0,0,0 (V/V)
  - DT: 50.4, 85.34, 85.34, 189, 189, 189, 0,0,0 (US/F)
  - U (PEF*rhoe): 5.04, 11.12, 5.38, 0.09142, 0.7806, 0.7806, 0,0,0 (B/C3)
  - GR_COR: 1, 160, 104, 0, 0, 9.6(KCl mud), 0,0,0 (GAPI)
  - CT: 0,0,0, 0,0,0, 0, 18.51, 4.298 (MH/M)
  - CXO: 0,0,0, 0, 18.51, 22.52, 0,0,0 (MH/M)
- General linear form: t_k = sum_i P[k][i] * v_i (X components; deep conductivity uses U fluids).
- X-zone Geometric Factor (optional): PRED = sum(min responses) + X*sum(X-fluid resp) + (1-X)*sum(U-fluid resp); X in [0,1]; default 1 for all logs, 0 for CT (fixed), 1 for CXO (fixed).

### Derived outputs (exact)
```
VOL_UWAT  = U irred + U free (+special/iso/par)
VOL_XWAT  = X irred + X free (+special/iso/par)
PHIE_X = VOL_XWAT + VOL_XOIL + VOL_XGAS + VOL_OBMFILT
PHIE   = VOL_UWAT + VOL_UOIL + VOL_UGAS
PHIT_X = PHIE_X + VOL_XBNDWAT ; PHIT = PHIE + VOL_UBNDWAT
SWE  = VOL_UWAT/PHIE ; SWT = (VOL_UWAT+VOL_UBNDWAT)/PHIT
SXOE = VOL_XWAT/PHIE_X ; SXOT = (VOL_XWAT+VOL_XBNDWAT)/PHIT_X
VOL_MOVEDHC = (VOL_UOIL+VOL_UGAS) - (VOL_XOIL+VOL_XGAS)
VOL_WETCLAY = sum(dry clay) + VOL_UBNDWAT
```
Predicted logs: CT_PRED/CXO_PRED, RT_REC = 1000/CT_PRED etc., R0 (Sw=1 deep resistivity).

## B. Volume constraints table

Row semantics: sum_i(coef_i * v_i) <Type> Result.
Types:
- `==` hard equality, no DOF added.
- `Tool` = BOTH a hard equality AND a pseudo-measurement with uncertainty 0.01 (enters incoherence). Only Tool rows add a degree of freedom.
- `>=` / `<=` hard inequalities, no uncertainty, no DOF.

Program constraints (auto):
| Row | Meaning |
|---|---|
| UNITY | sum(minerals) + sum(U fluids) = 1 (X fluids excluded). Always. Tool. U=0.01 |
| POROSITY | sum(X fluids) - sum(U fluids) = 0. Always. Tool. U=0.01 |
| IRR WATER | X irred = U irred (when present). Tool. |
| X BNDWAT | sum_clays(k_clay * v_dryclay) - VOL_XBNDW = 0. Tool. (DW model + clays) |
| U BNDWAT | same with VOL_UBNDW. Tool. |
| WATER MUD | sum(X waters) - sum(U waters) >= 0 (WBM with non-water X phase). Inequality. |
| OIL MUD | mirror <= (OBM). OIL MUD GAS: X gas <= U gas (OBM). |

Bound-water clay coefficient (exact):
```
k_clay = alpha * 0.096 * CEC_clay[meq/g] * rho_clay[g/cc scaled] / (T_degC + 298)
alpha = sqrt(0.35 mol/L / n) if salinity n < 20455 ppm NaCl else 1   (expansion ON)
```
Verified: Illite CEC=0.25, rho=2.78, T=64.4C -> 0.1841; Kaolinite CEC=0.1, rho=2.62 -> 0.0694.
Also k = WCLP/(1-WCLP) (Illite WCLP 0.1555, Kaolinite 0.06489).
X row uses alpha from RMF salinity, U row from RW salinity.

User constraints: up to 5, any linear combination, Type any, coefficients V or L.

## C. Volume properties

- Grain Density (always, G/C3, dry) — synced bidirectionally with Core Grain Density response.
- CEC [meq/g] (Dual Water / Waxman-Smits; only clays + special minerals).
- Wet Clay Porosity [V/V] — alternative parameterization.
- Porosity Source radio: CEC entered -> WCLP computed, or vice versa.
- WCLP tie: WCLP = (RHOG - RHOB)/(RHOG - RHOB_UFREW); RHOG = (RHOB - WCLP*RHOB_UFREW)/(1-WCLP).
- Non-DW models (Juhasz/Indonesia/Simandoux/NormDW): CEC row -> "Resistivity" (wet clay resistivity -> CT/CXO response of that clay), WCLP -> Wet Cl/Sh Porosity + Bound Water Fraction (applied AFTER minimization).

## D. Volume bounds

Hard box constraints, always honored exactly. Defaults: all 0..1; every fluid (X and U) upper bound 0.5.

## E. Methods tab

Columns: Method | Log | Uncertainty | M (V/L; CT/CXO also I) | Units | Active Log | Output Wet.
- Neutron methods: LINEAR MATRIX (default), Classic Matrix, per-vendor nonlinear fits phi_T = a + b*phiN + 10^(c + d*phiN).
- Sonic: WYLLIE LINEAR / RHG NONLINEAR.
- GR: LINEAR / MASSIC (GR = sum(rho_i*v_i*GR_i)/RHO_pred — density weighted).
- CT & CXO (same method both): DUAL WATER LINEAR/NONLINEAR, ARCHIE LINEAR/NONLINEAR, WAXMAN-SMITS, NORMALIZED DW, JUHASZ, INDONESIA, SIMANDOUX (all NONLINEAR variants).
- Uncertainty M: V constant (default ~1.5% of normal range), L log, I (CT/CXO only) computed: U_Cxo = 0.03*Cmf^(1/w), U_Ct = 0.03*Cfw^(1/w).
- Weight in incoherence = 1/U^2.
- Active Log = No -> excluded from minimization, predicted anyway -> synthetic log <LOG>_SYNTH.
- Output Wet -> <log>_WET synthetic with HC replaced by free water.
- Neutron excavation-effect correction checkbox (Segesman & Liu 1971), default ON with neutron.

Default uncertainties (RF04 6.9): Unity 0.01, EquivFluids 0.01, RHOB 26.4 kg/m3 (0.0264 g/cc), NPHI 0.014 v/v, DT 6.4 us/m (1.951 us/ft), U 0.32 b/cc, GR 6 API, Th 0.5 ppm, K 0.2%, Ur 1.0 ppm, Vp/Vs 0.11 km/s, CT/CXO calculated, EPT 0.6 ns/m, EATT 50 dB/m, Sigma 1.10 cu, user-defined 0.015, core poro 0.005, core grain density 0.010 g/cc, XRD 0.050 w/w.

### Dual-water saturation parameters
- m (cementation), n (saturation), w = 0.75*m + 0.25*n (internal, linearized pass).
- CBW conductivity Method Model: Cbw = 0.0007*(T_C + 8.5)*(T_C + 298); Cxbw = Cbw/alpha_x, Cubw = Cbw/alpha_u.
- DW response equations (exact):
```
Nonlinear: Ct = phiT^(m-n) * (vubw+vufw)^(n-1) * (vubw*Cubw + vufw*Cufw)
Linear:    Ct^(1/w) = vubw*Cubw^(1/w) + vufw*Cufw^(1/w)
```
(phiT = sum U-zone fluids; same form for CXO with X volumes.)
- Nonlinear runs: solve w-linearized model first, then full m,n nonlinear engine.
- Pyrite correction option (freq-dependent, U zone 35 Hz, X zone 1000 Hz, valid to ~7% pyrite).

### E2. Wet clay/shale and the Indonesia equation inside the inversion (2026-12-23)

**What the reference states** (its Indonesia saturation-parameters and outputs help, paraphrased).
The Indonesia model works in effective porosity with WET clays or shales: the component's
responses are those of the shale as it sits in the ground, there are no bound-water volumes, and
the bound-water program constraints do not exist. Each wet clay/shale carries a resistivity, typed
by the analyst. The clay exponent has three presets and a custom form a + b Vcl. A total porosity
is still wanted, so each wet clay/shale has a porosity of its own, and a fraction of it (a
multiplier applied after the minimisation) is counted as bound water:

- effective porosity = free fluids + sum(shale volume x shale porosity x (1 - bound fraction))
- bound water = sum(shale volume x shale porosity x bound fraction)
- total porosity = effective porosity + bound water
- SWE = (free water + the unbound shale water) / effective porosity; SWT adds the bound water.

**What was measured** on one study's saved models and stored results. The reference stores its own
predicted conductivity beside its volumes, so its volumes were put through candidate forms of the
equation and compared with it. On 18 intervals in 18 wells, fitted freely, the form came out as

    sqrt(C) = [ Vsh^(1 - Vsh/2) / sqrt(Rsh) + phi^(m/2) sqrt(Cw / a) ] Sw^(n/2)

to 1e-5 or better in sqrt(C) on 17 of them (the 18th holds a result from a different model). Three
things follow that the help does not say outright:

1. The exponent typed in the model as custom a = 2, b = -1 is the full form: those are the
   coefficients of the SQUARED equation, and in the square-root form they halve to 1 - Vsh/2.
   So `indonesia_k` = -b with a = 2, and full / simple / tar sand are k = 1 / 0 / 2.
2. The fit is weighted in sqrt(C), with the automatic uncertainty 0.03 sqrt(Cw). Weighting the
   same residual in C does not reproduce the reference's volumes (wet shale off by 0.09 rms).
3. Unity and the tie between the two zones' pore volumes hold exactly in the reference's results
   (to 1e-7 and to the last digit), although both are listed with an uncertainty of 0.01.

With those three, an independent solve reproduced the reference's volumes to 0.0003 or better on
22 of 27 sampled intervals. On the other five the two differ at isolated depths, where the
reference stopped at zero porosity and the independent answer has a lower misfit.

**What SandiMin does.** A clay component may be ticked Wet (`Component.wet`), with a resistivity
(`resistivity`, no default) and a bound fraction (`bound_fraction`, default 1). Then:

- The conductivity tools are read through the equation above INSIDE the inversion
  (`solve_with_indonesia`), in sqrt(C), instead of a linear dual-water row followed by a closed-form
  saturation. No hydrocarbon is needed, so a water-bearing model is solved the same way.
- The equation cannot be made linear, so the solve iterates (Levenberg-Marquardt on the bounded
  linear solver). Its misfit has more than one valley - a shaly answer with no porosity and a
  cleaner one with porosity - so the search runs from three starting points and keeps the lowest
  misfit. Where the reference stops in the shaly valley, SandiMin's answer therefore differs, and
  fits the logs better.
- PHIE, PHIT, SWE, SWT and SXOT follow the four output rules above. VSH is the wet shale volume.
- For the ties to be exact the constraint uncertainty must be small (1e-4 reproduces the
  reference; the default 0.01 does not).

Measured on a real well's six wet-shale intervals against the exact reference export, depth by
depth: 4808 of 4859 depths within 0.001 on every volume (two intervals at every depth). Of the 51
that differ, SandiMin's misfit is the lower one at 48, and at the other 3 it is higher by at most
0.06 on a misfit above 5.

**Refused by name, not assumed:** a wet clay/shale with no resistivity; more than one wet
clay/shale (how several shales share one term is not stated); a wet clay/shale beside a
bound-water component; a wet clay/shale with a saturation equation other than Indonesia.

**Not included.** The shale porosity derived from grain density per depth (the reference offers
it; SandiMin uses the typed value, which moves total porosity by up to 0.002); a custom exponent
with a other than 2; several wet clays/shales. The special fluid and the minimum volume followed
on 2026-12-28 (E3 and E4).

### E3. The special fluid (2026-12-28)

A special fluid is pore space filled with something that is neither water nor hydrocarbon. The
reference suite's own use is whole-mud invasion: barite in the flushed zone, which raises the
density and the photoelectric logs. What it does in each equation is not all stated in the help,
so it was read off the reference suite's own stored results: its volumes of the 24 intervals that
hold a special fluid were put through each candidate relation and compared with its own outputs
and predicted logs. The data stays outside this repository.

| Question | What the results show | Evidence |
|---|---|---|
| Do the nuclear tools see it? | Yes, linearly, with its typed responses | Regressing the predicted-log residual on the special-fluid volume over 21,307 samples returns its typed photoelectric response to 0.02 % (1065.2 against 1065) and its density to 3 % |
| Is it pore volume? | Yes. The flushed fluids including it equal the unflushed fluids, and the rock closes on either zone | Exact in all 24 intervals |
| Is it in the Indonesia equation? | No. It adds neither conductivity nor pore volume there: the flushed term is the equation on the flushed water alone | 12 wet-shale intervals, 2,137 samples: leaving it out matches the predicted flushed conductivity to 0.00002 in sqrt(C), the precision of the unflushed-side control. Counting it as conducting water misses by 0.002, as pore volume that is not water by 0.008 |
| Is it in the dual-water equation? | Yes, as a water of ZERO conductivity: it counts in the pore volume and in the total water saturation, and adds nothing to the conducting sum | 11 dual-water intervals, 9,692 samples, at each depth's own temperature: this form matches the rebuilt flushed resistivity to 0.0002 in log10 in every interval. Conducting as water misses by up to 0.08 (5th percentile) and left out altogether by up to 0.13 (95th); where the special fluid is only a trace all three agree |
| Is it water for the saturation outputs? | Yes. The flushed water volume includes it and the flushed saturation stays 1 where it is present | Sample by sample |
| Are its responses computed? | Never. They are always the typed ones | Stated in the help |
| Is it water for the mud rule? | Yes | Stated in the help; the results cannot separate it |

SandiMin implements exactly these, for a special fluid in the FLUSHED zone:

- a fluid with `fluid_type: "special"`. Its responses are the typed ones; computed fluid responses
  skip it.
- it is in the flushed pore volume: in the tie that makes the two zones hold the same pore volume,
  and in the flushed-zone saturation, where it counts as water.
- the linear conductivity rows give it no coefficient, and the Indonesia term for the flushed zone
  is built on the flushed fluids without it (`ZoneSets::x_cond`).
- the dual-water equation (E5) counts it in the pore volume and in the total water saturation and
  gives it no conductivity (`dual_water_c`, its `silent` volumes).
- the mud rule counts it with the flushed waters.

**No response is shipped for it.** The library row `Special Sxo` has every slot empty (provenance
code `N`). The reference suite's default is barite; those numbers are not copied here, and the
model types its own. **Refused by name:** a special fluid with no density when a density log is
in the model; a special fluid outside the flushed zone, because nothing above establishes what
one would do there. A special fluid that conducts is not offered at all: a fluid's conductivity
is never typed in SandiMin, and the 24 intervals all carry a conductivity of 0.

Pinned by
`a_special_fluid_fills_flushed_pore_space_is_left_out_of_the_conductivity_equation_and_counts_as_water`.

### E5. The dual-water equation inside the inversion (2026-12-29)

The reference suite's non-linear dual-water method solves this equation as part of the inversion:

    C = phit^m Swt^n / a [ Cw + (Swb / Swt)(Cbw - Cw) ]
      = phit^(m-1) Swt^(n-1) (free Cw + bound Cbw) / a

`phit` is the zone's pore volume, `Swt` its water over that, `Swb` its bound water over that. The
flushed zone is the same equation with the flushed fluids, the filtrate conductivity and the
flushed bound-water conductivity. It is fitted in C^(1/w), w = 0.75 m + 0.25 n, with the automatic
uncertainty 0.03 Cw^(1/w) - the same domain and weight the linear row has always used.

**Read off the reference suite's own results** (data outside this repository). At its own volumes
and at each depth's own temperature, the equation reproduces its rebuilt deep and flushed
resistivity:

| | Intervals | Samples | Equation above | Linear row |
|---|---|---|---|---|
| One well, dual-water intervals | 6 | 3,567 | within 0.0001 in log10 (5th to 95th percentile) | off by 0.005 to 0.019 at the median, up to 0.09 |

The first attempt at this check used one temperature per interval and showed a scatter of 0.013:
the water conductivities follow the temperature curve, and the check has to as well.

**The linear row is a different mixing law, not this equation in another form.** It mixes
C^(1/w) by volume; the equation mixes C by volume and carries the pore volume and the saturation
with their own exponents. With no hydrocarbon the two differ by 1 to 5 % in resistivity, which is
what moved total porosity in the water-bearing intervals.

**SandiMin:** the non-linear dual-water model (`dual_water_nonlinear`) now solves this equation
inside the inversion (`CondModel::DualWater`, `dual_water_c`), with the same search the Indonesia
equation uses (`solve_with_readings`). The search starts from the one-pass linear dual-water
answer - linear first, then the equation - and from what the other logs say alone, and keeps the
lower misfit. Every step comes out of the boxed solve, so maximums, minimums (E4) and unity hold
throughout.

- A model with no unflushed hydrocarbon runs. It used to be refused, because the saturation step
  that follows the inversion needs a hydrocarbon to split; with the equation inside the inversion
  there is nothing left to split.
- With a hydrocarbon the split is the inversion's own as well: no saturation is recomputed from
  the resistivity afterwards (section E7, which replaced the first version of this rule).
- The linear dual-water model (`linear_dw`) is unchanged.

Pinned by
`the_dual_water_conductivity_is_the_equation_and_a_special_fluid_is_a_water_that_does_not_conduct`,
`the_dual_water_equation_is_solved_inside_the_inversion_and_a_water_only_model_runs` and
`inside_the_dual_water_solve_a_special_fluid_does_not_conduct_and_a_minimum_volume_is_held`.

### E6. Archie inside the inversion (2026-12-29)

The reference suite's non-linear Archie method is Archie on TOTAL porosity and TOTAL water
saturation, solved as part of the inversion:

    C = phit^m Swt^n Cw / a

`Swt` counts every water of the zone, bound water included, and all of it conducts as the zone's
free water (formation water in the unflushed zone, filtrate in the flushed one). That makes it the
E5 equation with `Cbw = Cw`, fitted in the same domain, C^(1/w) with w = 0.75 m + 0.25 n.

**Read off the reference suite's own model files and results** (data outside this repository).

- The model files: in all 27 Archie models the bound water's flushed-zone conductivity is typed
  equal to the free water's, and the resistivity uncertainty is 0.03 Cw^(1/w) with
  w = 0.75 m + 0.25 n. That holds for all three (m, n) pairs in use, including one model whose
  Archie exponents differ from its dual-water ones: the Archie pair is the one that counts.
- The results, at the reference's own volumes and each depth's own temperature:

| Candidate | Intervals within 0.0003 (log10, 95th percentile), of 25 (19,854 samples) |
|---|---|
| Total porosity, total water saturation, all water at Cw | 25, deep and flushed |
| Effective porosity, free water only | 3 |
| Total porosity, free water only | 3 |
| Dual water, bound water at its own conductivity | 3 |

The three intervals the other candidates also fit hold almost no bound water, so nothing separates
the candidates there. Elsewhere they miss by 0.04 to more than one decade.

**SandiMin:** `archie_total` now solves this equation inside the inversion. It is the E5 reading
(`CondModel::DualWater`) with the bound-water conductivity set to the zone's free-water
conductivity, so the search, the starting points, the bounds and the minimums are E5's.

- A model with no unflushed hydrocarbon runs. It used to be refused.
- With a hydrocarbon the split is the inversion's own, as in E5 and E7.
- **A special fluid read by the flushed resistivity is refused.** None of the 27 models holds one,
  so how it conducts under this method has not been read off anything; E3's two answers (left out
  under Indonesia, a water of zero conductivity under dual water) already disagree, and a third is
  not assumed. The refusal names `dual_water_nonlinear` as the way through.
- `archie_effective` is unchanged: it is a saturation step after the solve, on effective porosity.

Pinned by
`archie_on_total_porosity_is_solved_inside_the_inversion_with_bound_water_conducting_as_formation_water`.

### E7. The split is the inversion's own (2026-12-29)

With the dual-water or the Archie equation inside the inversion (E5, E6), the water/hydrocarbon
split the inversion finds is the answer. Nothing is recomputed from the resistivity afterwards.
This replaces the first version of E5 and E6, which kept the closed-form saturation step for a
model that holds an unflushed hydrocarbon.

**Why the step had to go.** It took the pore volume the inversion solved and split it again with
the saturation that reproduces the deep resistivity exactly. That overruled the inversion in two
ways:

- The other logs no longer had a say. Where density, neutron and resistivity disagree, the
  inversion balances them; the step gave the resistivity the last word.
- The maximum of a fluid no longer held. In coal, where the resistivity is very high, the step put
  oil at 0.75 to 0.90 of the rock against a maximum of 0.5.

**Read off the reference suite's own results** (data outside this repository). Its stored total
water saturation is the saturation its own stored volumes give, sample for sample, and its
hydrocarbon volumes stop at their maximum. In the coal samples above it holds oil at exactly 0.5
and does not reproduce the resistivity, which is what an inversion does and a closed form cannot.

| Every interval whose model holds oil or gas | Step kept | Step removed |
|---|---|---|
| Intervals, samples | 68, 74,281 | same |
| Total water saturation, interval mean within 0.005 of the reference | 59 | 62 |
| within 0.010 | 64 | 68 |
| Largest interval difference | 0.0136 | 0.0080 |
| Rebuilt deep resistivity, interval median within 0.005 (log10) | 63 | 66 |
| Rebuilt flushed resistivity | 54 | 59 |
| Fluid volumes above their maximum | present | none in 78,595 oil samples |

No interval moved away by more than 0.005, and no sample failed to converge.

**What is left in those intervals** is not the split. With the reference's own water and oil
values typed in place of the computed ones, one interval went from 0.0055 to 0.0009 on total
water saturation: see the fourth limit in F3.

**SandiMin:** `post_solve` is off whenever the equation is inside the inversion, with or without a
hydrocarbon. Such a run writes no unlimited twin (`SWT_DW`, `SWT_ARCH`, ...) and states no
back-out rule, because no root is clipped and no back-out is applied: the saturations are read
from the volumes. `archie_effective`, the Simandoux equations, `juhasz` and `waxman_smits` are
unchanged - they are still a saturation step after a linear solve.

Pinned by
`with_the_equation_inside_the_inversion_the_split_is_the_inversions_own_and_a_fluid_keeps_its_maximum`.

### E4. A minimum volume (2026-12-28)

The reference suite's user constraints are rows of the constraint table: a coefficient per volume,
a type and a value. The 19 intervals here that use one all hold the same row: coefficient 1 on
one mineral, type `<=`, value 0.05.

**The stored type reads the other way round from how it looks.** A row is stored as
`value <= sum(coefficient x volume)`. So this one is a MINIMUM: the mineral is at least 0.05 of
the rock. Read from the reference suite's own results, not from the notation: over 18 intervals
and 18,265 samples that mineral is never below 0.0500, is exactly 0.0500 in 11,223 samples, and
rises to 0.86 elsewhere. The built-in mud rule is stored the same way (`<=`, value 0, flushed
waters +1), and the help states it as flushed waters minus unflushed waters at least zero.

SandiMin has this as `Component.min_vol`, the Min column beside Max: a hard lower bound on one
mineral or clay. It is solved, not clipped: with v = lo + s u and s = 1 - (sum of the minimums on
the unity plane), u is on the unity plane inside 0 <= u <= (hi - lo)/s, and the residual is
(sA)u - (b - A lo), which is the problem the bounded solver already solves (`solve_boxed_lsq`).
With every minimum at zero it is the same call as before.

**Refused by name:** a minimum on a fluid (the saturation equations move the fluids after the
solve); a minimum above the component's maximum; minimums that add up to the whole rock; a
minimum in a model with a wet clay/shale (that search starts from points that do not honour one).

**Not included.** A general constraint over several volumes, a constraint read from a log, and a
tool-type constraint with an uncertainty. None of the 543 models here uses one.

Pinned by `a_minimum_volume_is_held_and_the_rest_of_the_rock_is_solved_around_it` and
`a_minimum_volume_that_cannot_be_honoured_is_refused_by_name`.

## F. Fluid properties tab

Inputs: Mud Type WATER/OIL, KCl% of mud, Formation Temp (148 F default ex.), Formation Pressure (3600 psi),
RW sample + temp (0.43 ohmm @ 77F -> 13048 ppm NaCl, 0.9948 g/cc), RMF sample + temp (0.1 ohmm @ 62F -> 84646 ppm, 1.0410 g/cc),
Oil API (36.8 -> 0.8408 g/cc stock tank), Gas SG (0.685 -> 0.2022 g/cc reservoir), Condition Number Cutoff (linear, default 10).
Calculate Fluid Responses = Yes: computes bound-water constraint multipliers, CT/CXO I-uncertainties, all fluid response cells
(RMF -> Cmf -> X FreeW/X BndW conductivity + nuclear responses; RW -> Cwf -> U fluids; API/GasSG/T/P -> HC density/HI/Pe; KCl% -> GR of filtrate).
= No: cells become user-editable (orange).

### F2. What the mud base changes (read from the reference suite's own help, 2026-12-22)

The run-time MUDBASE (WATER or OIL), not the model's own Mud Type entry, decides how an analysis is
treated. Four things follow, paraphrased here with the help topic each one comes from:

| What the help states | Topic |
|---|---|
| Water-base mud needs an RMF input; under oil-base mud RMF does not apply. | Analysis, MUDBASE |
| Under oil-base mud the flushed-zone waters (irreducible and free) are formation water, and the flushed-zone alpha is computed from the formation-water salinity. | Additional information, bound water |
| The interval uncertainty of CXO is a function of Cmf under water-base mud and of RW under oil-base mud. | Model, equation uncertainties |
| OIL MUD: sum(X waters) - sum(U waters) <= 0, the mirror of WATER MUD. Present when oil-base mud is chosen and a water phase (free water or special fluid) is modelled in the flushed zone. Inequality, not a tool constraint. | Model, program constraints |

So under oil-base mud the water in the flushed zone is the formation water: its conductivity is Cw,
its alpha comes from the formation-water salinity, and the auto CXO uncertainty is 0.03 Cw^(1/w).
SandiMin follows all four (`sandimin.rs::fluid_calc_at` and the mud rule in the solve). Not carried
over: the X OBM Filtrate volume and OIL MUD GAS. The nuclear responses of the flushed-zone water are
typed endpoints unless Compute fluid responses is on, in which case they follow the same rule: the
formation water's salinity under oil-base mud, the filtrate's under water-base mud (F3).

A study with no Rxo tool can give the CXO input the deep resistivity. That is only self-consistent
under this rule: with the filtrate's conductivity left in, one reading is explained with two waters.

### F3. Computed fluid responses (2026-12-23)

The reference suite can compute what the density, neutron and U logs read in each fluid at every
depth, from formation temperature, formation pressure, water resistivity, oil gravity and gas
gravity, in place of one typed value per interval (its fluid-properties option; section J is the
chain as its help prints it). SandiMin does the same when Compute fluid responses is on
(`fluidprops.rs`, wired in `sandimin.rs`). It replaces the RHOB, NPHI and U endpoints (U is also what
a PEF tool mixes with) of every fluid those logs read: a flushed-zone or shared water, bound water,
oil and gas. A fluid exclusive to the unflushed zone is read by deep conductivity only and is left
alone. Sonic, gamma ray and every other endpoint stay typed.

**Where each step comes from.** The help states the chain and several constants but leaves four
steps as a name only: the water volume factor, the gas Z factor, the gas electron-density factor and
the U of water and of gas. Each is filled from the published correlation the help names, or from
standard log-response physics, and then checked against numbers.

| Step | Form used | Source |
|---|---|---|
| Salinity from Rw | Arps to 75 degF (6.77 degF constant), then the inverse in section J | reference help; Bateman and Konen (1977) |
| Water volume factor Bw | gas-saturated water, Bw = A1 + A2 P + A3 P^2 with each A quadratic in T, times the salinity factor | Hewlett-Packard Petroleum Fluids Pac (1982), a fit of Dodson and Standing (1944); salinity factor of Numbere, Brigham and Standing (1977) |
| Water density | (1 + 0.695e-6 S) / Bw; electron density 1.11 x; tool density 1.0704 rho_e - 0.1883 | reference help. The help prints the surface-density constant rounded to 7e-7; 0.695e-6 is the usual brine rule and is what the numbers follow |
| Water hydrogen index | density x (1 - 1e-6 S) | reference help |
| Water U | electron-weighted mean of the photoelectric index of water (0.358) and of NaCl (4.65), times electron density | Schlumberger chartbook mineral and fluid table; Pe mixes per electron |
| Oil solution gas and volume factor | Vasquez and Beggs (1980), both coefficient sets, 30 degAPI in the heavy set, as published | Vasquez and Beggs, JPT June 1980 |
| Oil density, HI, U | (stock-tank density + dissolved gas) / Bo; electron density 1.1406 x; HI = 9 rho (4 - 2.5 rho)/(16 - 2.5 rho); U = 0.119 rho_e | reference help; Schlumberger Log Interpretation Principles |
| Gas Z factor | eight-constant equation of state fitted to the Standing-Katz chart | Dranchuk, Purvis and Robinson (1974) |
| Gas pseudo-critical T and P | Tpc = 187 + 330 g - 71.5 g^2 degR, Ppc = 706 - 51.7 g - 11.1 g^2 psia | Standing (1977), wet-gas fit |
| Gas density | real-gas law with M = 28.97 g and R = 8.314 | reference help |
| Gas electron density and U | the alkane CnH(2n+2) of the same molar mass: electron density 2 (8n+2)/M x density; Pe from carbon and hydrogen at (Z/10)^3.6 | hydrogen-to-carbon ratio matched to gravity, which is how the help describes it |
| Gas hydrogen index | 2.2 x density | reference help |

**What was checked, and how closely it agreed.** The reference suite writes the responses it
computed into each saved model, beside the temperature, pressure, resistivity and gravities it
computed them from. Those pairs from one study's saved models were used as the check; no client
value is in this repository, and the unit tests pin the arithmetic on round synthetic inputs.

| Fluid | Cases | Range covered | Largest difference found |
|---|---|---|---|
| Formation water, tool density and hydrogen index | 417 | 89 to 301 degF, 300 to 28,000 ppm, one pressure | 3.5e-9 g/cc and 2.8e-9 |
| Formation water, U | 417 | same | median 1.9e-6 barns/cc; the upper tail is models whose U cell was typed by hand |
| Mud filtrate, tool density and hydrogen index | 283 | 89 to 301 degF, one salinity (about 85,000 ppm) | 6.6e-5 g/cc and 3.1e-5 |
| Gas, tool density and hydrogen index | 82 | 103 to 275 degF, one gravity, one pressure | 1.6e-5 g/cc and 3.3e-5 |
| Oil, hydrogen index and U from its density | 67 | 89 to 273 degF, one gravity pair, one pressure | 6.4e-14 and, at the median, 3.0e-15 |
| Oil, reservoir density | 67 | same | published form reads 0.003 to 0.023 g/cc LOWER than the reference suite |

Four limits of that check, stated because each is a place the agreement is not evidence:

1. **Pressure.** Every case sits at one pressure. The water and gas forms carry pressure explicitly
   and are published, but their pressure dependence was not checked against the reference suite.
2. **Gravity.** One oil gravity (above 30 degAPI) and one gas gravity. The heavy-oil coefficient set
   and the gas electron-density rule at other gravities are as published and not checked.
3. **Oil density.** The reference suite's own oil densities do not follow the form its help prints.
   They behave as if the gas gravity were absent from the temperature term of the volume factor, and
   its last constant were applied to a gas-oil ratio in different units. Vasquez and Beggs as
   published has the gas gravity there, and so does the help's own equation. SandiMin implements the
   published form, so its oil reads lighter than the reference suite's by the amount in the table
   (0.004 to 0.028 g/cc on the density tool). That is a decision for the owner, not a rounding
   detail: matching the reference suite's numbers would mean shipping a form no source states.

4. **The neutron log beside a hydrocarbon.** In a model that holds a hydrocarbon, the reference
   suite's water seemed to read lower on the neutron log (by 0.006 to 0.017) than the same water
   in a water-only model. It is not the water: it is the neutron excavation effect, which is not
   a fluid response at all. Section F5 has it.

**Which water.** The nuclear tools read the flushed zone. Under water-base mud the water there is
the filtrate (salinity from Rmf, or the measured filtrate salinity); under oil-base mud it is the
formation water (F2). A shared water or bound water is flushed-zone water when the model separates
the two zones, and formation water when it has one water only. The reference suite's saved models
give bound water the same three responses as the free water of its zone in every model that has
both, and SandiMin does the same.

**What has no default.** Formation pressure, oil gravity and gas gravity. A blank one is refused by
name. A pressure curve is read in its declared unit (psi, kPa, MPa or bar; psig gets one atmosphere
added) or the well is refused, the temperature curve's rule. A depth where the pressure curve has no
value uses the fixed pressure. A depth where a correlation returns no number is left unsolved.

**Not computed.** Sonic, gamma ray (including the potassium a KCl mud puts in the filtrate),
electromagnetic propagation and capture cross-section of the fluids; the oil-base-mud filtrate as a
volume of its own. The oil is taken as holding all the gas it can dissolve at reservoir pressure and
temperature, which is the reference chain's own assumption; an undersaturated oil is denser.

### F4. A typed clay-bound-water conductivity (2026-12-23)

The reference suite offers the clay-bound-water conductivity three ways (its saturation-model
help, paraphrased): computed from formation temperature, typed as a value with the temperature it
belongs to, or read from a log. When a typed value's temperature differs from the formation
temperature it is referred to the formation temperature. When the diffuse-layer expansion is
allowed, a typed value is the UNFLUSHED zone's, and the flushed zone takes it in the ratio
alpha_u / alpha_x.

SandiMin had the computed form only, Cbw = 0.0007 (T+8.5)(T+298). It now also takes a typed value
(`FluidProps.cwb`, with `cwb_temp_f`):

- A typed value wins over the computed one. Blank, zero, negative or not a number is not a value
  and the computed one is used, as before.
- It is the unflushed zone's value as typed, so it is not divided by alpha_u. The flushed zone gets
  typed x alpha_u / alpha_x.
- Its temperature defaults to the formation temperature. At any other temperature - another typed
  temperature, or each depth under a temperature curve - it is carried by the computed form's own
  temperature term: typed x Cbw(T) / Cbw(T typed). **The help does not state this conversion.**
  The term chosen keeps the analyst's ratio to the theory value at every depth. An Arps-style
  conversion would differ from it by about 3 per cent for every 10 degC between the two
  temperatures (ratio 1.120 against 1.082 from 100 to 110 degC).
- Not included: the conductivity read from a log.

**Why it matters.** The computed form is the theory value for a clean sodium clay. A value picked
on the shale itself, so that the model's shale resistivity matches the log's, is usually lower.
Of one study's saved models that carry bound water, 443 of 492 use a typed value, and the typed
value is a median 0.61 times the computed one. In all 443 the typed temperature equals the model's
formation temperature, so those models do not exercise the temperature conversion above.

With the computed value in place of a much lower typed one, the solver explains the same
resistivity with less bound water, so less clay and more free water. Measured on a real well, two
water-bearing intervals whose typed value is under half the computed one: wet clay 0.63 and 0.45
with the computed value, 0.88 and 0.67 with the typed one, against 0.87 and 0.68 in the reference
interpretation. Across that well's six intervals total porosity went from between -5.4 and +1.0
per cent of the reference to between -1.6 and -0.1 per cent in five of them; the sixth, a
4 per cent porosity basement interval, stayed 0.002 porosity units low.

### F5. The neutron excavation effect (2026-12-29)

**What the reference states** (its model help, the neutron log excavation effect correction on
the methods tab, paraphrased). Where gas, light hydrocarbon or very saline water takes the place
of fresh water in the pores, a neutron log reads lower than the hydrogen that is left would
explain; ignored, it gives too low a porosity. The correction is ticked whenever a neutron log is
in the model and can be unticked. The help gives no equation. It cites Schlumberger, Log
Interpretation Principles/Applications, 1987, pages 5-51 to 5-53, and Segesman and Liu, The
Excavation Effect, SPWLA 12th Annual Logging Symposium, 1971.

**What was measured** on one study's saved models and stored results. The reference stores its
rebuilt neutron log beside its volumes, so the rebuilt log less the sum of volume times hydrogen
index is what the correction took away. The published form is

    dN = - K (2 phi^2 SwH + 0.04 phi) (1 - SwH)

and every part of it was read off those results:

| Question | Answer | Read from |
|---|---|---|
| Which models carry the term | Every model that holds oil or gas, at samples with and without hydrocarbon. No water-only model, although its water's hydrogen index is below one too | 69 of the 70 models with a hydrocarbon that hold enough samples to score (the other holds a result older than its model); 51 water-only models, 4,404 samples, where what is left is 0.000000 and the term would be 0.002 |
| `phi` | The fluids the neutron log reads: flushed-zone free water, bound water, oil, gas and a special fluid. A wet clay's own water is not in it | With bound water, 8,091 samples with no hydrocarbon; without it in the wet-clay models; the special fluid in one model, 78 samples |
| `SwH` | Their volume-weighted hydrogen index, each fluid at its own value, a special fluid at its typed one | same |
| K | 1, rising to 1.046 in calcite: K = 1 + 0.046 x calcite / (quartz + calcite). Clay does not count. Orthoclase, biotite, kaolinite, chlorite and a wet clay are 1 | 8,091 samples: what the rule leaves is 0.000001 of neutron at the 99th percentile; in pure calcite K is 1.0460 to 1.0463 |
| Is anything clipped | No. Where the fluids' hydrogen index is above one (an oil above 1.0 filling most of the pore space) the term changes sign and adds | 322 samples with that index between 1.000 and 1.020: 0.00002 to 0.00004 of neutron left with the term, 0.0002 to 0.0014 without |
| Gas | The same form | one model, 43 samples with gas: 0.9998 of the term |

Two things the results cannot say. The share that drives K was read where the only minerals
other than calcite were quartz, so calcite over (quartz + calcite) and calcite over ALL minerals
are the same number there. And no model holds dolomite beside a hydrocarbon.

With oil in the sample the term closes when the oil's hydrogen index is about 0.002 above the one
SandiMin computes, the same number within each interval. That is the oil density difference of
F3, limit 3, and not part of this effect.

**What SandiMin does** (`NeutronReading`, `ExcavationLith` in `sandimin.rs`). With Neutron
excavation effect on (`SandiminRequest.neutron_excavation`), and only in a model that holds oil
or gas the neutron log reads:

- The neutron log is read as sum(v HI) - K (2 H + 0.04)(phi - H), where H = sum(v HI) over the
  fluids the neutron log reads. It is the published form with SwH = H / phi written out, which
  leaves no division. Nothing is clipped.
- K is 1 plus each mineral's excess over 1, weighted by its share of the MINERALS. Calcite's
  excess is 0.046; every other mineral's is 0. Clays and fluids are not counted.
- The response is not linear in the volumes, so the neutron log leaves the linear rows and joins
  the search the conductivity equations use (section H2). Its plain row is kept as where the
  search starts. In a model with no equation for the conductivity logs it is the only non-linear
  reading, and the search starts from the linear answer.
- The rebuilt neutron log (`_NPHI_REC`), the misfit and the quality carry the term.
- Off, or in a water-only model, the solve is the same to the last bit as before.

**Refused by name, not assumed:** dolomite in a model that holds a hydrocarbon, with the effect
on. A limestone and a dolomite coefficient are published with the form above; the limestone one
is what the results give for calcite, and the dolomite one has no result to be checked against,
so it is not typed in from memory of a book. The run says so and names the box to untick.

**Default.** On for a new model in the pane, as in the reference. A saved set from before this
existed has no such field and loads with it off, because that is how it was solved.

**Why it matters.** Without the term, the shortfall in the neutron log has to be explained by
the volumes: more gas and less water than the rock holds. On a synthetic quartz rock holding
0.10 water and 0.15 gas, the same two logs give 0.054 water and 0.181 gas without it.

**Measured against the reference interpretation**, every interval of one field study whose
model holds oil or gas, run with the effect off and then on: 71 intervals, 76,471 samples, 38
wells (three more hold a stored result older than their model and are left out). No interval
failed and no sample was left not converged.

| Interval mean against the reference | Off | On |
|---|---|---|
| Total water saturation, within 0.002 | 43 of 71 | 70 of 71 |
| Total water saturation, median difference | 0.0014 | 0.0002 |
| Total porosity, median difference | 0.00055 | 0.00002 |
| Effective porosity, median difference | 0.00039 | 0.00003 |

| Rebuilt log against the reference's, median over the intervals | Off | On |
|---|---|---|
| Density, g/cc | 0.00065 | 0.00003 |
| Neutron | 0.00047 | 0.00002 |
| Gamma ray, API | 0.111 | 0.003 |
| Deep resistivity, log10 | 0.0019 | 0.00006 |
| Flushed resistivity, log10 | 0.0032 | 0.00014 |
| Quality | 0.0079 | 0.00035 |

The interval left outside 0.002 on saturation (0.0076) is one whose stored saturation was
changed after the reference run. What remains elsewhere is the oil density of F3, limit 3. The
68 intervals also run before took 1,320 s against 1,693 s, so the search costs no time.

## G. Extra output logs

1. Linear Logs: user equations, result = sum(mult_i * VOL_i) (Mode Volume) or over weights (Mode Weight); output name + units.
2. Synthetic Logs: from Active=No rows (<LOG>_SYNTH) and Output Wet (<log>_WET).
3. Normalized Mineral Volumes: VOL_<MIN>_NORM = VOL_MIN / sum(non-fluid volumes); per-mineral Yes/No, default No.

## H. Solver

Objective (incoherence): Delta^2 = sum_k [ (t_k - f_k(v))/U_k ]^2, including Tool-constraint pseudo-measurements.
Linear: convex QP  min (t-Pv)' U (t-Pv)  s.t. hard box bounds + hard linear eq/ineq constraints.
Engine: dual QP of Goldfarb & Idnani (1983) / Powell (1985). Nonlinear: linearize -> linear solve for start, then SQP (Powell VF02 + watchdog).
Verification: DOF check + conflict check; condition number = log10(SVD norm ratio) of A = P'UP; >8 suspect, >10 unstable (linear cutoff default 10).
Per-frame quality logs: CONDNUM; QUALITY = sqrt(Delta^2 / chi2_95%(ntool-3)) (<1 good); NFUN (iteration count).
Predicted per-volume errors = sqrt(diag(A^-1)) * QUALITY.

### H2. How long SandiMin's non-linear search may run (2026-12-29)

This is about SandiMin's own search (`search_with_readings`), not the reference's engine above.
The search steps along the tangent of the conductivity equation with damping, and stops when a
step no longer moves a volume or lowers the misfit. It had a limit of 200 steps, and a search
still moving there was reported as not converged.

**What was measured** on one field study, every interval solved with the Indonesia equation
inside the inversion: 179 intervals, 161,622 samples.

- At 200 steps, 756 samples in 132 intervals were reported as not converged (one in two hundred).
- Traced on one well, those searches were not wandering. Each step still lowered the misfit, and
  the step at 100 was 3.4 times the step at 200: a slow, steady approach. The last step still
  moved a volume by 0.0002 (median; 0.008 at most), and two starts of the same sample ended
  0.0001 apart (median; 0.003 at most). They were cut short, on the way to one minimum.
- They are the samples the model fits worst - a shale whose resistivity the equation cannot
  reach. A tangent search closes on its minimum quickly where the fit is good and slowly where a
  large misfit remains, because the tangent leaves out the curvature that the misfit multiplies.
- With the limit at 20,000: no sample is left not converged. 3,229 searches needed more than 200
  steps: half of them 305 or fewer, 99 in 100 of them 1,770 or fewer, the slowest 6,214.
- What it moves: on one well, 20 of 5,000 samples by more than 0.00001, the largest 0.0028 on
  the wet shale volume and 0.0014 on porosity. No interval mean of PHIT, PHIE or SWT moved by
  more than 0.000005, and no interval's misfit rose.
- What it costs: nothing measurable. One well's intervals took 211 s against 210 s, since one
  sample in two hundred runs longer and the rest are untouched.

**What SandiMin does.** The limit is 20,000 steps (`SEARCH_STEPS`), three times the slowest
search seen. A search still moving at the limit is reported as not converged, as before. The
stopping rule and the starting points are unchanged, so a search that finished before ends at the
same point, and of a sample's starts the lowest misfit is still the one kept.

**Not included.** A search that uses the curvature would take fewer steps on these samples. It is
not needed while the slow ones cost no measurable time.

## I. Default wireline response endpoints (RF04 6.2) — the reference suite values

Internal units metric: RHOB kg/m3, DT us/m, NPHI frac, U barns/cc, GR API, Th/U ppm, K %, Sigma c.u., EPT ns/m.
Clays are DRY-clay responses. `*` = computed at runtime from fluid properties. U-zone fluids: all responses 0 except DT.

| Component | RHOB | NPHI | DT us/m | U(PEF) | GR | Th | K% | Ur | Sigma | EPT | CEC meq/g | CoreRhoG |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| Quartz | 2650 | -0.050 | 165.35 | 5.04 | 1.0 | 0 | 0 | 0.10 | 4.71 | 7.2 | 0 | 2650 |
| Silt | 2650 | -0.050 | 165.35 | 5.04 | 1.0 | 0 | 0 | 0.10 | 4.71 | 7.2 | 0 | 2650 |
| Calcite | 2710 | 0.000 | 156.8 | 14.13 | 11.0 | 0 | 0 | 1.40 | 7.44 | 9.7 | 0 | 2710 |
| Dolomite | 2847 | 0.025 | 142.7 | 9.6 | 8.0 | 0 | 0 | 0.90 | 6.92 | 8.7 | 0 | 2870 |
| Halite | 2037 | -0.018 | 219.8 | 9.63 | 5.0 | 0.2 | 0 | 0 | 750 | 8.2 | 0 | 2170 |
| Orthoclase K | 2570 | -0.006 | 175.5 | 8.71 | 171 | 1.10 | 10.21 | 0.40 | 15.34 | 7.6 | 0 | 2570 |
| Anorthite Ca | 2760 | -0.01 | 147.6 | 8.57 | 8 | 0 | 0 | 0.1 | 9.36 | 7.6 | 0 | 2760 |
| Albite Na | 2610 | -0.005 | 180.8 | 5.57 | 8.0 | 0 | 0.50 | 0 | 11.40 | 7.7 | 0 | 2620 |
| Anhydrite | 2977 | -0.02 | 164.0 | 14.95 | 5.0 | 0.2 | 0 | 0.4 | 16.0 | 8.4 | 0 | 2960 |
| Ankerite | 3080 | 0.050 | 150.0 | 25.80 | 8.0 | 0 | 0 | 0 | 22 | 0 | 0 | 3080 |
| Gypsum | 2350 | 0.576 | 172.3 | 9.46 | 5.0 | 0 | 0 | 0 | 20.0 | 6.8 | 0 | 2320 |
| Pyrite | 4987 | -0.019 | 123.4 | 82.22 | 5.0 | 0 | 0 | 0 | 90.0 | 0 | 0 | 5000 |
| Galena | 6390 | -0.03 | 128.6 | 10000 | 10 | 0 | 0 | 0 | 13.13 | 7.2 | 0 | 6390 |
| Rutile | 4120 | 0.09 | 108.6 | 40.60 | 10 | 0 | 0 | 0 | 194.2 | 7.2 | 0 | 4120 |
| Siderite | 3960 | 0.184 | 143.7 | 72.2 | 6.0 | 0.40 | 0 | 0.50 | 54.21 | 9.0 | 0 | 3960 |
| Muscovite | 2840 | 0.21 | 160.76 | 11.43 | 130 | 0 | 7.80 | 0.70 | 95.27 | 8.9 | 0 | 2810 |
| Biotite | 3220 | 0.11 | 162.1 | 22.42 | 127 | 1.50 | 7.20 | 0.70 | 54.10 | 7.7 | 0 | 3020 |
| Glauconite (dry) | 2850 | 0.51 | 162.1 | 19.10 | 150 | 3.0 | 5.94 | 5.40 | 89.60 | 8.0 | 0.20 | 2960 |
| Illite (dry) | 2780 | 0.247 | 280.0 | 11.12 | 160 | 12.3 | 4.48 | 4.80 | 40.56 | 8.0 | 0.25 | 2780 |
| Kaolinite (dry) | 2620 | 0.451 | 280.0 | 5.38 | 104 | 19.3 | 0.08 | 3.20 | 20.12 | 8.0 | 0.10 | 2620 |
| Chlorite Mg (dry) | 2670 | 0.44 | 280.0 | 16.82 | 56 | 6.90 | 0.42 | 2.90 | 11.42 | 8.0 | 0.15 | 2670 |
| Chlorite Fe (dry) | 3420 | 0.5 | 280.0 | 21.55 | 56 | 6.9 | 0.42 | 2.9 | 43.72 | 8.0 | 0.15 | 3420 |
| Smectite (dry) | 2630 | 0.218 | 280.0 | 7.61 | 168 | 26.0 | 0.58 | 7.10 | 20.22 | 8.0 | 1.00 | 2630 |
| Anthracite | 1520 | 0.38 | 344.5 | 0.26 | 10 | 0 | 0 | 0 | 0 | 0 | 0 | 1520 |
| Lignite | 1220 | 0.52 | 524.9 | 0.26 | 10 | 0 | 0 | 0 | 0 | 0 | 0 | 1220 |
| Kerogen | 1200 | 0.5 | 420 | 0.26 | 100 | 0 | 0 | 10 | 0 | 0 | 0 | 1200 |
| Heavy Mineral | 4510 | 0.01 | 314.3 | 1070 | 40000 | 9365 | 0 | 1338 | 0 | 7.2 | 0 | 4510 |
| X Oil | * | * | 620.1 | * | 0 | 0 | 0 | 0 | 21.0 | 5.0 | | |
| X Gas | * | * | 820.2 | * | 0 | 0 | 0 | 0 | 5.0 | 3.3 | | |
| X Bnd/Irr/Free Water | * | * | 620.1 | * | 0 (FreeW GR/K from KCl mud) | | | | 50.0 | * | | |
| X Special Fluid (barite) | 4084 | -0.002 | 620.1 | 1065 | 0 | 0 | 0 | 0 | 19.9 | 0 | | |
| U fluids (all) | 0 | 0 | 620.1 (gas 820.2) | 0 | 0 | 0 | 0 | 0 | 0 | 0 | | |

DT us/ft conversion: /3.2808. E.g. Quartz 50.4, Calcite 47.8, Dolomite 43.5, Illite 85.34, water 189, oil 189, gas 250.

## J. Fluid property correlations (RF04 5.09-5.16)

- Density chain per fluid: reservoir rho_r -> electron rho_e -> tool-apparent rho_a = 1.0704*rho_e - 188.3 (kg/m3).
- Oil (Vasquez-Beggs): Rs = C1*gg*P^C2*exp(C3*go/(T+C4)); Bo; rho_roil = (C1*go + C2*gg*Rs)/Bo; rho_eoil = 1.1406*rho_roil.
- Gas (Dranchuk/Standing-Katz Z): rho_rgas = C1*gg*P/(Z*(C2+T)); rho_egas = f(gg)*rho_rgas.
- Water: S = 10^((3.562 - log10(R75 - 0.0123))/0.955) ppm; rho_rwat = 1000*(1+7e-7*S)/Bw; rho_ewat = 1.11*rho_rwat.
- HI: oil 0.009*rho_roil*(4-0.0025*rho_roil)/(16-0.0025*rho_roil); gas 2.2e-3*rho_rgas; water rho_rwat*(1-1e-6*S)/1000.
- U: oil 0.000119*rho_eoil.
- CBW conductivity: Cbw = 0.0007*(T_C+8.5)*(T_C+298).
- KCl mud: GR_xfw = 4.8*KCL_MUD wt%; K_xfw = 0.524*KCL_MUD.
- Arps: conductivity temperature conversion via (T+21.5) ratios (the reference suite standard).

## K. Output-log suite (tp_multimin)

VOL_<comp> per component; aggregates PHIE/PHIT/PHIE_X/PHIT_X, SWE/SWT/SXOE/SXOT/SWT_BND/SXOT_BND,
VOL_MOVEDHC, VOL_WETCLAY, VOL_UWAT/VOL_XWAT; predicted log per equation + CT_PRED/CXO_PRED/RT_REC/RXO_REC/R0;
QUALITY, CONDNUM, NFUN; lithology (dominant mineral); optional per-volume uncertainty logs; synthetic <LOG>_SYNTH,
wet <log>_WET; normalized VOL_<min>_NORM; extra saturations SO_XT/SG_XT/SO_UT/SG_UT etc.

### K2. The quality curve (2026-12-28)

The reference suite's QUALITY is the squared misfit on a chi-square scale:

    QUALITY = sqrt( D2 / X95(N - 3) )

- D2 is the sum over the live tools of ((measured - rebuilt) / uncertainty)^2.
- N is the number of live tools plus the number of ties held as tool-type constraints.
- X95(k) is the value a chi-square variable with k degrees of freedom stays under 95 % of the time.
- Below 1, the logs are rebuilt within their uncertainties at the 95 % level.

**Checked on the reference suite's own results** (data outside this repository). SandiMin's misfit
curve is sqrt(D2 / tools), so where the two solve the same volumes (RECON / QUALITY)^2 has to be
X95(N - 3) / tools:

| Models | Tools | Tool-type ties | N - 3 | X95 / tools | Measured, sample by sample |
|---|---|---|---|---|---|
| Wet shale, Indonesia (6 intervals, 4,843 samples) | 6 | unity, pore volume | 5 | 1.8451 | median 1.844 to 1.846, 5th to 95th percentile 1.843 to 1.848 |
| Dual water (6 intervals) | 6 | unity, pore volume, flushed and unflushed bound water | 7 | 2.3445 | median 2.33 to 2.45 (the volumes differ slightly there) |

The subtraction is 3 in models of 4 components and of 5 alike, so it is not the number of
unknowns. It is the reference suite's convention and is kept as it is.

**SandiMin writes `<prefix>_QUALITY`** beside `<prefix>_RECON`, from the same squared misfit. The
ties it counts are the ones the reference counts: unity, the pore-volume tie, and one bound-water
tie for each zone that has bound water. A bound-water volume shared by both zones stands for the
reference's two and counts twice. With three equations or fewer there is no chi-square value and
the curve is empty at that depth. X95 is computed (`chi_square_95`), not tabulated.

**Not written:** the condition number and the iteration count. The first needs a decomposition
the solver does not do; the second belongs to the reference suite's own search and has no
counterpart here.

Pinned by `quality_is_the_misfit_on_the_chi_square_scale_of_tools_plus_ties_less_three` and
`the_chi_square_limit_matches_the_standard_table`.

### K3. Normalised volumes, normalised clay and grain density (2026-12-30)

Section G lists the normalised volumes as an extra output and section C the grain density. What
each one IS was read off the reference suite's own results on one field study: one well, twelve
intervals between tops, 8,431 samples, read whole. SandiMin writes the normalised volumes and the
normalised clay when "Normalised volumes" is ticked, and the grain density in every run whose
model can state one (since 2027-01-02; until then it was behind the same tick).

**Which components an interval's model holds was taken from the results, not from the curve
list.** Volume curves left by older runs sit in the same set (a chlorite volume in an interval
whose current model has none), and with them counted the solids of a depth add up to more than
one. The current model is the set of solid volumes that closes to one with the porosity; on all
twelve intervals exactly one set does, to 8e-8. A check of these outputs against a stored
volume set must do the same, or it compares against the wrong rock.

**A normalised volume is the component's share of the model's non-fluid components.**
`VOL_X_NORM = VOL_X / (sum of the minerals and clays of the model)`. A wet clay/shale counts
WHOLE, its own water included, exactly as it does in the unity equation. Largest difference from
the reference's curves: 1e-7, over 23,889 values.

- In a model with a wet clay/shale that sum is `1 - PHIE`. In a model with a dry clay it is
  `1 - PHIT`. Both were checked and both are exact - and neither porosity is the rule: a rule
  written as "divide by 1 - PHIT" is right in every dry-clay interval and wrong in every wet-clay
  one, by up to 0.12 of a volume on this well.
- A fluid has no normalised volume.

**The normalised clay (`VSH_NORM`) is the clay component's share**, the sum of the clays over
the same sum. It is NOT the shale volume divided by anything: `VSH / (1 - PHIE)` misses by up to
0.067 and `VSH / (sum of the non-fluid components)` by up to 0.28, where the clay's share differs
by 1e-7. In a dry-clay model VSH is the wet clay (dry clay plus its bound water), and the
normalised clay is the DRY clay's share.

**The grain density is the density of the dry solids, weighted by their volumes.**
`RHOG = sum(density x dry volume) / sum(dry volume)`. Fitted per interval by least squares with
the densities free, the fit returns each component's own dry density from the model to four
decimals, with a misfit in RHOG of 3e-7.

- A dry clay enters by the dry density the model holds for it.
- **A wet clay/shale enters by its DRY part and its DRY density** (the reference keeps both: a
  dry-part volume and a dry-clay density). SandiMin's wet clay/shale holds its density as it sits
  in the ground and no dry density, so for such a model SandiMin writes NO grain density and says
  which component stands in the way. Working one out from the wet density needs the density of
  the clay's own water, which the model does not state; do not assume one.
- The comparison of the solved grain density with core grain density uses the same rule, so a
  wet-clay model is no longer compared with core at all, and the well says why. Before, it was
  compared using the wet density as if it were a grain density.
- A whole-well run clears the normalised volumes and the grain density an earlier run wrote and
  it does not produce. The write replaces only the names it writes, so a grain density of the
  previous model would otherwise stay beside the new volumes.

Pinned from both sides by
`normalised_volumes_are_shares_of_the_models_solids_and_a_wet_clay_states_no_grain_density`.

## L. Solver notes for reimplementation (from PT07/RF04 deep pass)

- The DUAL WATER LINEAR trick: with w = 0.75m + 0.25n, the CT row becomes LINEAR in volumes:
  `Ct^(1/w) = v_ubw*Cubw^(1/w) + v_ufw*Cufw^(1/w)` — transform the measured conductivity and the fluid
  conductivity endpoints by ^(1/w) before assembling the row; minerals/HC get 0. Same for CXO with X volumes/Cmf.
  the reference suite's NONLINEAR mode = linear solve first, then SQP refinement (Powell VF02 + watchdog) — linear is a
  supported production method on its own.
- CT/CXO row uncertainty (already in transformed units): U_Cxo = 0.03*Cmf^(1/w), U_Ct = 0.03*Cfw^(1/w).
- QUALITY = sqrt(Delta^2 / chi2_95(ntool-3)); < 1 good. CONDNUM = log10(cond(A)) via SVD, A = P'UP.
- Model switching: primary model + up to 10 secondary (expression, model) pairs; reserved SKIP/NONE/IGNORE
  (IGNORE = bad-hole abandon). Probabilistic mode: weights W_i = P_i * prod(1-W_j), normalized.
- Archie linear = same w-transform with Cbw := Cfw. Waxman-Smits/Indonesia/Simandoux/Juhasz: nonlinear only.
- Uncertainty philosophy: default = ~1.5% of the tool's normal logged range; weight = 1/U^2.

## UI color semantics (for cloning)
gray = derived/not editable; orange = editable override; yellow = CBW-sourced CT/CXO cells; red = missing mandatory response; white = editable.
"-" in a cell restores the default. V/L method columns hidden behind a "Volume Method Columns" checkbox.
