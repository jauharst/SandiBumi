//! Machine-learning bridge (Phase 10-4): supervised regression / classification and
//! unsupervised clustering / dimensionality reduction over well-log curves, powered by
//! scikit-learn through the same subprocess protocol as `python_engine.rs` (JSON header
//! line + raw little-endian f32 blocks on stdin/stdout, stderr's last line = the error).
//!
//! Division of labour: Rust owns data plumbing — pooling complete samples across wells,
//! masking missing values, scattering predictions back onto each well's full depth grid
//! (NaN where any input was missing) and writing `computed_curves`. Python owns the
//! models. Supervised tasks fit on labelled TRAIN wells and predict on APPLY wells;
//! unsupervised tasks fit directly on the pooled APPLY samples — which makes clustering
//! field-wide by construction (one model, globally consistent cluster ids).
//!
//! Cluster ids are reordered by ascending mean of the FIRST feature curve, matching the
//! native k-means/GMM facies modules (put GR first → class 0 = cleanest).

use crate::equations::fetch_curve_frame_from_set;

/// The log set ML output lands in when the caller names none — the value that used to be
/// hardcoded, so an older payload writes exactly where it always did.
const DEFAULT_ML_SET: &str = "ML";
use crate::python_engine::{find_python, hide_console};
use duckdb::Connection;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;

/// Python side of the bridge. Keep messages ASCII (Windows console encodings) and keep
/// the algorithm ids in sync with the catalog in `src/ui/mlDialog.ts`.
/// ONE definition of every supported supervised estimator, embedded verbatim in the training runner
/// and in the leaderboard runner.
///
/// SB-MLA-026. Declared twice and independently, the two drifted, and every divergence flattered or
/// misrepresented the ranking the user chooses from: the leaderboard ranked `degree = 3` polynomial
/// regression **as a straight line**, ran the gradient-boosting fallback at 100 iterations against
/// the run's 300, and built `SVC` without `probability=True` — not a cosmetic difference, because
/// that flag makes scikit-learn fit internal Platt scaling and changes the estimator. The leaderboard
/// also accepted no parameter map at all, so a user's own hyperparameters were ranked as defaults.
///
/// A ranking of models nobody will fit is not a degraded ranking; it is a ranking of the wrong
/// things, presented cleanly. Syncing two copies would have fixed those three and left the mechanism
/// that produced them, so there is one copy and both runners concatenate it.
const ML_BUILD_MODEL: &str = r#"
EFFECTIVE = {}

# SB-MLA-012. Set when an estimator is swapped for another because its library is missing. Recorded
# here rather than only in a free-text note, because a note is prose and the `algorithm` a model row
# stores is what a later reader matches on.
SUBSTITUTION = {}

# SB-MLA-057. The values a log file uses to mean "no reading". A parameter is a THRESHOLD or a
# LIMIT, and one of these arriving as a threshold is never a threshold - it is an absence that lost
# its type somewhere upstream. They are worth refusing by name because they compute: -999.25 as a
# DBSCAN eps produces one enormous cluster and no error at all.
NULL_SENTINELS = (-999.25, -999.0, -9999.0, -99999.0, -9999.25)

# SB-MLA-030. What a `_PROB` curve actually IS, per estimator. These are not interchangeable and a
# reader cannot tell them apart from the track: a calibrated posterior answers "how likely is this
# class", a Platt-scaled SVM distance answers "how far inside the margin is it", and a k-NN vote
# fraction answers "how many of the seven nearest agreed" - which on k=7 can only ever take seven
# values. The dossier records that both IP and Geolog emit relative-only probabilities and SAY so;
# emitting one under the same convention as a posterior without saying so is the interoperability
# defect this closes.
PROB_MEANING = {
    "rf": "the fraction of trees voting for the winning class - a vote share, not a calibrated "
          "posterior, and it is optimistic near the training data",
    "knn": "the fraction of the k nearest neighbours agreeing on the winning class - it can only "
           "take k+1 distinct values, so it is coarse by construction",
    "gaussian_nb": "the winning class's posterior under the naive-Bayes independence assumption - "
                   "calibrated only to the extent the inputs really are independent, which log "
                   "curves are not",
    "logreg": "the winning class's logistic posterior - the best calibrated of these, and still "
              "conditional on the model being right",
    "svm": "the winning class's Platt-scaled score - a monotone squashing of distance from the "
           "decision boundary fitted by internal cross-validation, NOT a posterior",
}

def P(p, key, default):
    """Read a parameter, and RECORD what was actually used (SB-MLA-001).

    A re-run cannot be reconstructed from a record that omits a value that changed the answer,
    and the value that changed the answer is very often one nobody supplied - `seed` above all,
    which is the single parameter with the largest effect on a clustering result. So every read
    goes through here and every default is recorded AS a default, naming where it came from.
    Reading `P(p, key, default)` directly is the defect this exists to prevent; there should be
    no `p.get` left in either runner.

    SB-MLA-057 is enforced here too, for the same reason: this is the ONE door every parameter
    comes through, so a check here cannot be forgotten by the next parameter somebody adds.
    "No value" is already a distinct state - it returns the declared default and is recorded as
    defaulted - so a missing-data sentinel arriving as a value can only be a mistake.
    """
    v = dict.get(p, key) if p else None
    if v is None or v == "":
        EFFECTIVE[key] = {"value": default, "defaulted": True, "source": "ml.rs build_model default"}
        return default
    if isinstance(v, float) and v != v:
        fail("parameter '" + key + "' is not-a-number. Leave it blank to use the default (" +
             str(default) + ") - blank is a real state here and means 'use the default', which NaN "
             "cannot say.")
    if isinstance(v, (int, float)) and not isinstance(v, bool) and float(v) in NULL_SENTINELS:
        fail("parameter '" + key + "' was given " + str(v) + ", which is a missing-data sentinel, "
             "not a setting. It would compute rather than fail. Leave it blank to use the default (" +
             str(default) + ").")
    EFFECTIVE[key] = {"value": v, "defaulted": False}
    return v

def P_used(key, value):
    """Note the value a parameter was CLAMPED to, beside the one that was asked for. A request
    the code silently narrowed is a parameter the record would otherwise misstate."""
    if key in EFFECTIVE and EFFECTIVE[key].get("value") != value:
        EFFECTIVE[key]["used"] = value

def whole_number_refusal(yv):
    """A class curve holds whole numbers. A target that does not is not one, and is refused.

    A classifier takes its target as class numbers, so a value is cut down to its whole part: run as
    a discrete log, a density of 2.35 g/cc becomes class 2 and the whole log a two-class problem
    (values under 2 against values from 2), which fits, scores well and means nothing. It happens
    when Predicting is left on Discrete and the Target curve is changed to a continuous log.
    """
    yv = np.asarray(yv, dtype=np.float64)
    off = np.abs(yv - np.round(yv)) > 1e-6
    if np.any(off):
        fail("the target is not a class curve: %d of its %d values are not whole numbers (for "
             "example %.4g). Predicted as a discrete log every value would be cut down to its whole "
             "part. Set Predicting to Continuous in the Model section, or choose a class curve as "
             "the Target curve" % (int(np.sum(off)), int(len(yv)), float(yv[off][0])))

def one_class_refusal(yf):
    """A classifier's target must hold at least two classes on the rows it can be fitted on.

    With one class there is nothing to tell apart. Three estimators fit it anyway, answer that class
    at every depth and score 100 % on fitted, cross-validated and blind rows alike - a constant
    curve under a perfect score - and two fail inside scikit-learn under its own words. The usual
    cause is not the target: a row is used only where EVERY input has a value, and an input that is
    blank exactly where the other class lies (a curve with coal or bad hole taken out, against a
    coal or bad-hole flag) removes that class from the table.
    """
    classes = np.unique(yf)
    if len(classes) < 2:
        fail("the target holds one class (%s) on the %d rows this run can use, so there is nothing to "
             "tell apart and a fit would answer that class at every depth. A row is used only where "
             "every input curve has a value: check on the Data QC tab whether an input is blank "
             "exactly where the other class lies, and take that curve out of Input curves or choose "
             "another Target curve" % (", ".join(str(int(c)) for c in classes), int(len(yf))))

def row_capped(est, p, n_rows, seed, classifier):
    """A support-vector fit on at most `max_rows` rows, drawn without replacement.

    The cost of a support-vector fit grows with about the SQUARE of the rows, so on a pooled field
    table it is the row count, not the iteration limit, that decides whether the fit can finish.
    The draw is a SHARE and not a count so that cross-validation, which fits on part of the rows,
    draws the same share of each fold and never asks for more rows than a fold holds. For a
    classifier the share is taken of EACH class, and a class keeps at least five rows (or all it
    has): a facies with forty rows in a table of two hundred thousand would otherwise miss the draw,
    and the model would never answer it.

    The wrapper exists only while fitting. The runner takes the fitted estimator out of it (its
    `fitted_`) before anything is predicted or saved, so a saved model is plain scikit-learn: a
    class defined in a runner script cannot be found again by the runner that applies the model.
    """
    cap = int(P(p, "max_rows", SVM_DEFAULT_MAX_ROWS))
    if cap <= 0 or not n_rows or int(n_rows) <= cap:
        return est
    from sklearn.base import BaseEstimator, clone

    class RowCapped(BaseEstimator):
        def __init__(self, estimator=None, share=1.0, seed=0, stratify=False):
            self.estimator = estimator
            self.share = share
            self.seed = seed
            self.stratify = stratify

        def fit(self, X, y):
            rng = np.random.RandomState(self.seed)
            y = np.asarray(y)
            if self.stratify:
                parts = []
                for c in np.unique(y):
                    rows = np.flatnonzero(y == c)
                    take = min(len(rows), max(5, int(round(self.share * len(rows)))))
                    parts.append(rng.choice(rows, size=take, replace=False))
                idx = np.sort(np.concatenate(parts))
            else:
                idx = np.sort(rng.choice(len(y), size=max(1, int(round(self.share * len(y)))), replace=False))
            self.fitted_ = clone(self.estimator).fit(X[idx], y[idx])
            self.n_rows_read_ = int(len(idx))
            if hasattr(self.fitted_, "classes_"):
                self.classes_ = self.fitted_.classes_
            return self

        def predict(self, X):
            return self.fitted_.predict(X)

        def predict_proba(self, X):
            return self.fitted_.predict_proba(X)

    return RowCapped(est, cap / float(n_rows), seed, classifier)

def unwrap_row_cap(model, n_fit, metrics):
    """After the fit: the plain fitted estimator, and what the draw read, said in the result."""
    if not hasattr(model, "n_rows_read_"):
        return model
    said = ("fitted on %d of %d rows, drawn at random without replacement - a support-vector fit on "
            "every row of a table this size does not finish. Raise 'rows fitted at most' to fit on "
            "more (0 = every row)" % (model.n_rows_read_, int(n_fit)))
    metrics["note"] = (metrics["note"] + "; " + said) if metrics.get("note") else said
    return model.fitted_

def build_model(task, algo, p, seed, n_rows=None):
    p = p or {}
    if task == "regression":
        if algo == "rf":
            from sklearn.ensemble import RandomForestRegressor
            return RandomForestRegressor(n_estimators=int(P(p, "n_estimators", 200)),
                                         max_depth=int(P(p, "max_depth", 0)) or None,
                                         random_state=seed, n_jobs=-1), None
        if algo == "gbdt":
            try:
                from xgboost import XGBRegressor
                return XGBRegressor(n_estimators=int(P(p, "n_estimators", 300)),
                                    learning_rate=float(P(p, "learning_rate", 0.1)),
                                    max_depth=int(P(p, "max_depth", 4)),
                                    random_state=seed, verbosity=0), None
            except ImportError:
                from sklearn.ensemble import HistGradientBoostingRegressor
                # SB-MLA-012. The substitution is recorded as the algorithm ACTUALLY used, not under
                # the requested id. One name over two methods is the failure: `gbdt` meaning
                # XGBoost's gradient boosting on one machine and scikit-learn's histogram gradient
                # boosting on another is two different regularisations, two sets of defaults and two
                # different answers, filed under a single label - so a model's stored `algorithm`
                # would not identify the estimator that produced its curve.
                SUBSTITUTION["requested"] = algo
                SUBSTITUTION["used"] = "sklearn_hist_gbdt"
                return HistGradientBoostingRegressor(max_iter=int(P(p, "n_estimators", 300)),
                                                     learning_rate=float(P(p, "learning_rate", 0.1)),
                                                     max_depth=int(P(p, "max_depth", 4)) or None,
                                                     random_state=seed), \
                    "xgboost not installed - used sklearn HistGradientBoosting (install xgboost to fit it; Prerequisites shows how)"
        if algo == "svr":
            from sklearn.svm import SVR
            from sklearn.compose import TransformedTargetRegressor
            from sklearn.preprocessing import StandardScaler as _TargetScaler
            # Two bounds, see SVM_DEFAULT_MAX_ROWS and SVM_DEFAULT_MAX_ITER in ml.rs: the ROWS the
            # fit reads, and the iterations it may take on them. Hitting the second raises
            # ConvergenceWarning, which `fit_model` catches and reports by name, so a truncated fit
            # is never quoted as a score.
            core = SVR(C=float(P(p, "C", 10.0)), epsilon=float(P(p, "epsilon", 0.1)),
                       max_iter=int(P(p, "max_iter", SVM_DEFAULT_MAX_ITER)))
            # The TARGET is standardised for the fit and the prediction is turned back. C and
            # epsilon are amounts of the target: epsilon 0.1 on a density in g/cc is a tube wider
            # than a good model's whole error, and on a permeability in mD it is nothing. Scaled,
            # both mean the same on every target: epsilon is in standard deviations of it.
            scaled = TransformedTargetRegressor(regressor=core, transformer=_TargetScaler())
            return row_capped(scaled, p, n_rows, seed, False), None
        if algo == "knn":
            from sklearn.neighbors import KNeighborsRegressor
            # Here beside the ensembles rather than instead of them, because it answers a different
            # question. A tree ensemble predicts an average of averages: smooth, and it will never
            # return a value the training data did not roughly contain but also never returns one it
            # DID contain - it regresses toward the mean and flattens exactly the contrast a
            # synthetic curve is made to recover. k-NN returns a blend of MEASURED target values
            # from rock with similar inputs, which is what a propagated log is supposed to be.
            #
            # n_neighbors and weights are scikit-learn's OWN documented defaults (5, "uniform").
            # These are algorithm settings and not petrophysical ones, so the library's default is
            # the citable choice; "distance" is offered because in a standardised space an
            # unweighted mean treats a near-identical rock and a marginal one alike.
            w = str(P(p, "weights", "uniform")) or "uniform"
            if w not in ("uniform", "distance"):
                fail("unknown k-NN weighting '" + w + "' - use uniform or distance")
            return KNeighborsRegressor(n_neighbors=max(1, int(P(p, "k_neighbors", 5))),
                                       weights=w), None
        if algo == "ann":
            from sklearn.neural_network import MLPRegressor
            hidden = tuple(int(t) for t in str(P(p, "hidden", "64,32")).replace(" ", "").split(",") if t)
            return MLPRegressor(hidden_layer_sizes=hidden or (64, 32),
                                max_iter=int(P(p, "max_iter", 500)), random_state=seed), None
        if algo == "linear":
            from sklearn.linear_model import LinearRegression
            deg = int(P(p, "degree", 1))
            if deg > 1:
                from sklearn.pipeline import make_pipeline
                from sklearn.preprocessing import PolynomialFeatures
                return make_pipeline(PolynomialFeatures(deg), LinearRegression()), None
            return LinearRegression(), None
    elif task == "classification":
        if algo == "svm":
            from sklearn.svm import SVC
            # Same bound as SVR above, and it matters more here: `probability=True` fits an internal
            # Platt-scaling cross-validation on top, so the work is several times the plain fit. A
            # classification fit converges in far fewer iterations than a regression one (measured
            # ~960 on 3,000 samples against SVR's tens of thousands), so the shared default bites
            # this algorithm much more gently.
            core = SVC(C=float(P(p, "C", 10.0)), probability=True, random_state=seed,
                       max_iter=int(P(p, "max_iter", SVM_DEFAULT_MAX_ITER)))
            return row_capped(core, p, n_rows, seed, True), None
        if algo == "knn":
            from sklearn.neighbors import KNeighborsClassifier
            return KNeighborsClassifier(n_neighbors=int(P(p, "n_neighbors", 7))), None
        if algo == "rf":
            from sklearn.ensemble import RandomForestClassifier
            return RandomForestClassifier(n_estimators=int(P(p, "n_estimators", 200)),
                                          random_state=seed, n_jobs=-1), None
        if algo == "gnb":
            from sklearn.naive_bayes import GaussianNB
            return GaussianNB(), None
        if algo == "logreg":
            from sklearn.linear_model import LogisticRegression
            return LogisticRegression(C=float(P(p, "C", 1.0)), max_iter=1000), None
    return None, None
"#;

// ---------------------------------------------------------------------------
// SB-MLA-035 — a transformed quantity is a distinct quantity
// ---------------------------------------------------------------------------

/// The suffix a log-space prediction carries. It is part of the MNEMONIC, not a flag on the curve:
/// a flag can be lost, ignored or not looked at, and a name travels with the curve into the log
/// view, the LAS export, the workbook and the deck.
pub(crate) const LOG10_SUFFIX: &str = "_LOG10";

/// Marks the back-transform inside the runner's suffix slot. It is NOT a mnemonic suffix and never
/// reaches a curve name: `out_names` maps it to the base name itself, because the back-transform is
/// the quantity the user asked for and the log-space prediction is the derived one. A control
/// character keeps it from ever colliding with a real suffix (`""`, `_PROB`, `1`..`n`).
const BACK_SUFFIX: &str = "\u{1}BACK";

/// The suffix a SPECTRALLY TEXTURED prediction carries (round-3 item 5).
///
/// Jauhar, 2026-08-07, asked for two versions and got a name for each, which is the same argument
/// `LOG10_SUFFIX` makes: the difference between these two curves cannot live in a dialog the reader
/// never saw. `_SIM` rather than `_SPEC` because the property that matters to whoever picks the
/// curve up is not that a spectrum was involved — it is that the detail was SIMULATED. The plain
/// prediction keeps the base name, so the defensible curve is the one you get by default and the
/// textured one has to be asked for by name.
pub(crate) const SIM_SUFFIX: &str = "_SIM";

/// The k-NN neighbour BAND — the smallest and largest MEASURED target value among the k nearest
/// rocks — and the mean distance to them.
///
/// Three curves rather than one summary number because they answer the reader's three questions in
/// the order they get asked: what is the value, how tightly did the rock that supports it agree,
/// and was there any such rock at all. `_DIST` is the one this product has never had — every
/// predicted curve it writes has been quotable with no statement of whether the model had ever seen
/// anything like the interval it was predicting, which is how a synthetic log gets read as a
/// measured one.
///
/// **`_MIN`/`_MAX` are not a confidence interval.** They are the observed range of real values in
/// the neighbourhood, so the band is lopsided wherever the neighbourhood is, and it must never be
/// re-described as the prediction ± anything — that would claim a fitted distribution nobody fitted.
pub(crate) const BAND_MIN_SUFFIX: &str = "_MIN";
pub(crate) const BAND_MAX_SUFFIX: &str = "_MAX";
pub(crate) const BAND_DIST_SUFFIX: &str = "_DIST";

/// The unit a quantity is in, from wherever the catalog happens to record it.
///
/// Four stores can answer, consulted in order of how SPECIFIC the answer is: a unit DECLARED by
/// whatever wrote the curve (`curve_unit`), then the unit an import recorded for the mnemonic
/// (`curve_meta`), then the unit an equation declared for its output, then the canonical unit of
/// the family the mnemonic belongs to — which is the unit SandiBumi stores that family in, so it is
/// a fact about the store rather than a guess about the data.
///
/// Field-wide rather than per-well on purpose: the transform is applied to ONE pooled training set,
/// so "what unit is this quantity in" is a question about the quantity, not about a well.
fn catalog_unit(conn: &Connection, curve: &str) -> Option<String> {
    let c = curve.trim().to_uppercase();
    if c.is_empty() {
        return None;
    }
    let one = |sql: &str| -> Option<String> {
        conn.query_row(sql, duckdb::params![c], |r| r.get::<_, Option<String>>(0))
            .ok()
            .flatten()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    one("SELECT unit FROM curve_unit WHERE upper(curve_name) = ? AND unit IS NOT NULL LIMIT 1")
        .or_else(|| one("SELECT unit FROM curve_meta WHERE upper(mnemonic) = ? AND unit IS NOT NULL LIMIT 1"))
        .or_else(|| {
            one("SELECT output_units FROM equations WHERE upper(output_curve) = ? AND output_units IS NOT NULL LIMIT 1")
        })
        .or_else(|| crate::curves::family_for(&c).map(|f| f.canonical_unit.to_string()))
}

/// Applies the target transform to the assembled training rows, dropping any sample the transform
/// has no answer for and reporting how many.
///
/// Rows are dropped from `x`, `y` and `groups` TOGETHER. They are three parallel views of the same
/// samples — drop a row from `y` alone and every feature after it belongs to a different depth, and
/// the model fits confidently on scrambled pairs.
///
/// A permeability of exactly 0 is a real reading (a seal) and has no logarithm. It is dropped and
/// COUNTED rather than floored to some small number: a floor is an invented parameter, it would
/// anchor the low end of the fit, and the count is the honest thing to show the user.
fn apply_target_transform(kind: &str, d: usize, x: &mut Vec<f32>, y: &mut Vec<f32>, groups: &mut Vec<f32>) -> usize {
    if kind != "log10" {
        return 0;
    }
    let keep: Vec<bool> = y.iter().map(|v| v.is_finite() && *v > 0.0).collect();
    let dropped = retain_rows(&keep, d, x, y, groups);
    for v in y.iter_mut() {
        *v = v.log10();
    }
    dropped
}

/// Keeps the rows marked in `keep` in `x`, `y` and `groups` TOGETHER, and returns how many went.
fn retain_rows(keep: &[bool], d: usize, x: &mut Vec<f32>, y: &mut Vec<f32>, groups: &mut Vec<f32>) -> usize {
    let dropped = keep.iter().filter(|k| !**k).count();
    if dropped > 0 {
        let mut nx: Vec<f32> = Vec::with_capacity((keep.len() - dropped) * d);
        for (i, k) in keep.iter().enumerate() {
            if *k {
                nx.extend_from_slice(&x[i * d..(i + 1) * d]);
            }
        }
        *x = nx;
        let mut i = 0;
        groups.retain(|_| {
            i += 1;
            keep[i - 1]
        });
        let mut j = 0;
        y.retain(|_| {
            j += 1;
            keep[j - 1]
        });
    }
    dropped
}

/// Rows of a CLASS target that are not whole numbers are left out of a classification, and counted.
///
/// A class curve that passed through a depth re-frame carries a few values between two classes at
/// its edges: a coal flag read 0.3334 at 283 of 462,853 depths on one field study. Such a value is
/// evidence of neither class. The classifier used to cut it down to its whole part, which put every
/// one of them in the lower class without a word; refusing the run for them instead would refuse a
/// flag nobody thinks of as damaged. So they are left out and the run says how many.
///
/// **Only where they are the minority.** Where MORE than half the rows are not whole numbers the
/// target is not a class curve with ragged edges, it is a continuous log - a density run under
/// Discrete - and nothing is dropped: the runner then refuses it by name (`whole_number_refusal`).
/// Half is the meaning of "most", not a tuned cutoff: the two populations met in practice sit at
/// 0.06 % and 99.99 %.
fn drop_fractional_class_rows(d: usize, x: &mut Vec<f32>, y: &mut Vec<f32>, groups: &mut Vec<f32>) -> usize {
    let keep: Vec<bool> = y.iter().map(|v| (v - v.round()).abs() <= 1e-6).collect();
    let fractional = keep.iter().filter(|k| !**k).count();
    if fractional == 0 || fractional * 2 > keep.len() {
        return 0;
    }
    retain_rows(&keep, d, x, y, groups)
}

/// What a run says about the class rows it left out.
fn fractional_class_rows_note(left_out: usize) -> String {
    format!(
        "{left_out} training sample(s) of the target are not whole numbers and were left out - a value between two classes, as a class curve carries at its edges after a depth re-frame, is evidence of neither class, and cutting it down would have put it in the lower one"
    )
}

/// The unit a transformed prediction is in, and the unit its back-transform is in.
///
/// `log10(mD)` rather than `mD`, and `log10` alone where the target's own unit is unknown — an
/// unknown unit must not be allowed to erase the one thing that IS known about the quantity.
fn transformed_unit(kind: &str, target_unit: Option<&str>) -> String {
    match (kind, target_unit.map(str::trim).filter(|u| !u.is_empty())) {
        ("log10", Some(u)) => format!("log10({u})"),
        ("log10", None) => "log10".to_string(),
        (_, Some(u)) => u.to_string(),
        _ => String::new(),
    }
}

// ---------------------------------------------------------------------------
// SB-MLA-003 — a saved model identifies the exact training rows
// ---------------------------------------------------------------------------

/// A content fingerprint of the assembled training matrix: the feature names in order, the feature
/// values, the target values, the well index of each row, and the row order.
///
/// `trained_on` plus `n_train` narrows a re-run but does not pin it. The same wells at a later log
/// set version are DIFFERENT ROWS with the same names and very possibly the same count — an edited
/// curve, a re-run of the module that produced the target, a changed mask. A hash is the only record
/// that distinguishes "these are the rows" from "these are the wells", and it is what makes the
/// provenance claim checkable rather than merely asserted.
///
/// FNV-1a/64, written out rather than taken as a dependency. The threat model is an ACCIDENT — two
/// training sets that differ and are reported as the same — not an adversary constructing a
/// collision, so a cryptographic digest would buy nothing a project this size can spend. `DefaultHasher`
/// is explicitly not stable across Rust releases, which for a value written into a project file
/// would mean the same rows hashing differently after a toolchain upgrade.
///
/// Two canonicalisations, both required for "numerically identical must hash identically": every
/// NaN collapses to one bit pattern (an f32 NaN has millions), and −0.0 collapses to 0.0.
fn training_fingerprint(features: &[String], d: usize, x: &[f32], y: &[f32], groups: &[f32]) -> String {
    struct Fnv(u64);
    impl Fnv {
        fn eat(&mut self, bytes: &[u8]) {
            for b in bytes {
                self.0 ^= *b as u64;
                self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        fn val(&mut self, v: f32) {
            // NaN -> one canonical NaN; -0.0 -> 0.0. Without both, two numerically identical
            // matrices can hash differently, and a re-fit that changed nothing reads as a
            // different training set — which would make the whole record untrustworthy.
            let c = if v.is_nan() { f32::NAN } else if v == 0.0 { 0.0 } else { v };
            self.eat(&c.to_le_bytes());
        }
    }
    let mut h = Fnv(0xcbf2_9ce4_8422_2325);
    // The names ride along because the same numbers under different mnemonics are a different
    // training set — and a feature list reordered is a different model (the ordering contract).
    for f in features {
        h.eat(f.as_bytes());
        h.eat(b"\x1f");
    }
    h.eat(&(d as u64).to_le_bytes());
    h.eat(&(y.len() as u64).to_le_bytes());
    for v in x {
        h.val(*v);
    }
    for v in y {
        h.val(*v);
    }
    for g in groups {
        h.val(*g);
    }
    format!("{:016x}", h.0)
}

// ---------------------------------------------------------------------------
// SB-MLA-009 — blind-well performance travels with the curve
// ---------------------------------------------------------------------------

/// What a curve must be able to say about the model that made it: how well that model performed on
/// data it was not fitted on, by what protocol, and over how many wells.
///
/// A net-pay number computed from a predicted permeability whose blind-well R² was 0.31 is a
/// different claim from one computed from a measured permeability, and nothing downstream can tell
/// which it received unless the curve says so. The cautionary case is a delivered project where a
/// predicted NPHI reached a training correlation of 0.99 against a blind-well range of 0.31–0.70 —
/// a factor of three between the number an analyst sees by default and the number that describes
/// what the curve can actually predict.
///
/// So where no blind evaluation was performed this returns `performed: false` WITH NO NUMBER. The
/// requirement is explicit that the absence must be carried rather than filled: a training metric
/// standing in for a blind one is the 0.99 above, and it is worse than a blank because it reads as
/// an answer.
///
/// Built once, in the fitting run, and stored in the model's metrics — so the apply path copies it
/// verbatim instead of re-deriving it. Two derivations of one fact is two things to keep in step.
fn blind_record(metrics: &serde_json::Value, split: Option<&SplitReport>, task: &str) -> serde_json::Value {
    let clf = task == "classification";
    let key = if clf { "accuracy_blind" } else { "r2_blind" };
    let name = if clf { "accuracy" } else { "R2" };
    let value = metrics.get(key).and_then(|v| v.as_f64());
    match (split, value) {
        (Some(sp), Some(v)) => with_constant_answer(metrics, clf, serde_json::json!({
            "performed": true,
            "metric": name,
            "value": v,
            // The protocol is part of the claim, not a footnote. A random-row split scores the
            // model on depths a few centimetres from ones it was fitted on, so its number does not
            // answer "will this work on the next well" — and quoting it as if it did is the whole
            // reason this field exists.
            "protocol": if sp.mode == "sample" { "random rows, stratified" } else { "whole wells" },
            "answers_new_well": sp.mode != "sample",
            "n_blind_wells": sp.blind_wells.len(),
            "n_blind_rows": sp.blind_rows,
            "n_fit_rows": sp.fit_rows,
            "seed": sp.seed,
        })),
        _ => serde_json::json!({
            "performed": false,
            "why": "no blind test was requested for this fit, so nothing here describes how the model travels to data it was not fitted on. The cross-validation score is over folds of the same wells.",
        }),
    }
}

/// Puts the score of the constant answer beside a classifier's blind accuracy.
///
/// A classifier's blind accuracy cannot be read alone on an uneven target, and the blind record is
/// what a saved model shows on its row and what every curve it writes carries. So the score of
/// answering the commonest class at every depth travels with it. Nothing is added for a
/// regression, or where the runner stated no constant answer.
fn with_constant_answer(metrics: &serde_json::Value, clf: bool, mut rec: serde_json::Value) -> serde_json::Value {
    if let Some(t) = metrics.get("accuracy_trivial_blind").and_then(|t| t.as_f64()).filter(|_| clf) {
        rec["constant_answer"] = serde_json::json!(t);
    }
    rec
}

// ---------------------------------------------------------------------------
// SB-MLA-010 — the deliverable carries the ML provenance block
// ---------------------------------------------------------------------------

/// One ML-produced log set live on a well, described the way a deliverable has to describe it.
///
/// Every field is a string because this is a ROW in a report table, not a computation — and because
/// the alternative, letting each renderer format its own numbers, is how the PDF and the Word twin
/// come to disagree about the same study.
#[derive(Debug, Clone)]
pub struct MlProvenanceRow {
    pub curves: String,
    pub model: String,
    pub algorithm: String,
    /// ORDERED. The order is part of the apply contract, so a provenance block that reordered it
    /// would document a model nobody could rebuild.
    pub features: String,
    pub target: String,
    pub training: String,
    /// The SB-MLA-009 statement, in words — including "not blind-tested", which is the case this
    /// block exists for.
    pub blind: String,
    pub log_set: String,
    pub run_date: String,
    pub train_hash: String,
}

/// Renders the blind record as the sentence a deliverable prints.
///
/// The Rust counterpart of `mlDialog.ts::readBlind`'s tooltip wording — the two are deliberately
/// separate because a screen tooltip and a printed report are different registers, but they must
/// agree on the FACTS, and above all on the same refusal: where nothing was held back, both say so
/// and neither shows a training score in its place.
fn blind_sentence(blind: Option<&serde_json::Value>) -> String {
    let Some(b) = blind else {
        return "not recorded (this curve predates the blind-performance record)".into();
    };
    if b.get("performed").and_then(|v| v.as_bool()) != Some(true) {
        return "not blind-tested - nothing was held back, so there is no measurement of how this model performs on data it has not seen".into();
    }
    let metric = b.get("metric").and_then(|v| v.as_str()).unwrap_or("score");
    let value = b.get("value").and_then(|v| v.as_f64()).map(|v| format!("{v:.3}")).unwrap_or_else(|| "-".into());
    let wells = b.get("n_blind_wells").and_then(|v| v.as_u64()).unwrap_or(0);
    let rows = b.get("n_blind_rows").and_then(|v| v.as_u64()).unwrap_or(0);
    if b.get("answers_new_well").and_then(|v| v.as_bool()) == Some(true) {
        format!("{metric} {value} on {wells} well(s) held back whole ({rows} samples the model never saw)")
    } else {
        // Said in full every time. A reader who takes this for a whole-well number reads it as an
        // answer to "will this work on the next well", which it is not.
        format!("{metric} {value} on {rows} random rows drawn from the same wells the model trained on - not a measure of transfer to a new well")
    }
}

/// Every ML-produced log set whose curves are CURRENTLY live on this well.
///
/// Driven from `computed_curves.set_id`, so it reports what the report will actually print rather
/// than every ML run the well has ever seen — a superseded version is not in the deliverable and
/// listing it would be a provenance block describing somebody else's numbers.
///
/// This is the point of the whole provenance group: a parameter that carries the paper it came from,
/// through the computation, into the deliverable. Until now the lineage stopped at the database.
/// One live curve that names a saved model as the thing that produced it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ModelCitation {
    pub well_name: String,
    pub set_name: String,
    pub curves: Vec<String>,
}

/// Which delivered curves would be orphaned by deleting this model (SB-MLA-007).
///
/// A saved model is the answer to "which model produced this curve", and that is the entire reason
/// artifacts exist here. Deleting one silently does not corrupt anything — the curve keeps its
/// numbers — it does something quieter and worse: the curve goes on citing a model id that resolves
/// to nothing, so the provenance block in a delivered report names a model nobody can produce. The
/// failure surfaces in front of a client, months later, as a question that cannot be answered.
///
/// Driven from `computed_curves.set_id` like `ml_provenance`, so it counts what a deliverable would
/// actually PRINT rather than every run the project has ever seen. A superseded version is not in
/// the deliverable, and refusing a deletion to protect a curve nobody will ever read would make this
/// check the thing people learn to force past.
pub fn model_citations(conn: &Connection, model_id: &str) -> Vec<ModelCitation> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT w.well_name, ls.set_name, ls.set_id
         FROM log_sets ls
         JOIN wells w ON w.well_id = ls.well_id
         WHERE ls.module LIKE 'ml:%'
           AND ls.params_json LIKE ?1
           AND EXISTS (SELECT 1 FROM computed_curves cc WHERE cc.set_id = ls.set_id)
         ORDER BY w.well_name, ls.set_name",
    ) else {
        return Vec::new();
    };
    // Matched on the id as it appears in the recorded JSON. A LIKE rather than a JSON extract
    // because the reference sits at two different depths - the ordinary path writes `model_id` at
    // the top level, the coverage path records one per segment - and a query that knew only one
    // shape would silently report "not cited" for the other.
    let needle = format!("%\"{model_id}\"%");
    let rows = stmt.query_map(duckdb::params![needle], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
    });
    let Ok(rows) = rows else { return Vec::new() };

    let mut out = Vec::new();
    for (well_name, set_name, set_id) in rows.flatten() {
        let curves: Vec<String> = conn
            .prepare("SELECT DISTINCT curve_name FROM computed_curves WHERE set_id = ?1 ORDER BY curve_name")
            .and_then(|mut s| {
                s.query_map(duckdb::params![set_id], |r| r.get::<_, String>(0))
                    .map(|it| it.flatten().collect())
            })
            .unwrap_or_default();
        if !curves.is_empty() {
            out.push(ModelCitation { well_name, set_name, curves });
        }
    }
    out
}

pub fn ml_provenance(conn: &Connection, well_id: &str) -> Vec<MlProvenanceRow> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT ls.set_id, ls.set_name, ls.module, ls.params_json, ls.inputs_json,
                strftime(ls.created_at, '%Y-%m-%d %H:%M')
         FROM log_sets ls
         WHERE ls.module LIKE 'ml:%' AND ls.well_id = ?1
           AND EXISTS (SELECT 1 FROM computed_curves cc WHERE cc.set_id = ls.set_id)
         ORDER BY ls.created_at",
    ) else {
        return Vec::new();
    };
    let rows = stmt.query_map(duckdb::params![well_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, String>(5)?,
        ))
    });
    let Ok(rows) = rows else { return Vec::new() };

    let mut out = Vec::new();
    for row in rows.flatten() {
        let (set_id, set_name, module, params_json, inputs_json, created_at) = row;
        let p: serde_json::Value =
            params_json.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or(serde_json::Value::Null);
        let curves: Vec<String> = conn
            .prepare("SELECT DISTINCT curve_name FROM computed_curves WHERE set_id = ?1 ORDER BY curve_name")
            .and_then(|mut s| {
                s.query_map(duckdb::params![set_id], |r| r.get::<_, String>(0))
                    .map(|it| it.flatten().collect())
            })
            .unwrap_or_default();
        if curves.is_empty() {
            continue;
        }
        let features: Vec<String> =
            inputs_json.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();

        // The model record answers "how much rock trained this", which the curve's own row cannot.
        // A model that has since been deleted leaves the name still on the curve, and that is the
        // truth: the curve was made by it, and it is gone.
        let model_id = p.get("model_id").and_then(|v| v.as_str());
        let info = model_id.and_then(|id| crate::db::get_ml_model(conn, id).ok().map(|(i, _)| i));
        // SB-MLA-007's second half: a curve whose model has been force-deleted must SAY the
        // reference is unresolvable. Printing the name alone reads as a live reference, and a
        // deliverable that names a model nobody can produce asserts an audit trail it cannot
        // honour - which is the whole hazard the deletion guard exists for.
        //
        // Derived HERE, at read time, rather than stamped onto the citing rows when the deletion
        // happens. Two reasons. A stamp can be missed - a project restored from a backup taken
        // before the deletion carries the curve and not the mark - whereas resolving the id every
        // time cannot go stale. And params_json is the RUN RECORD, a statement of what was
        // configured when the run happened; editing it afterwards to describe a later event is the
        // same category of error as the one being guarded against.
        let unresolved = model_id.is_some() && info.is_none();
        let model = match p.get("model_name").and_then(|v| v.as_str()) {
            Some(name) if unresolved => format!(
                "{name} - DELETED from this project, so this curve cannot be re-applied or re-examined"
            ),
            Some(name) => name.to_string(),
            None if unresolved => {
                "a model that has since been DELETED from this project (its name was not recorded)".into()
            }
            None => "not kept (this fit was not saved as a model)".into(),
        };
        let target = info
            .as_ref()
            .and_then(|i| i.target_curve.clone())
            .or_else(|| p.get("target").and_then(|v| v.as_str()).map(str::to_string))
            .unwrap_or_else(|| "-".into());
        let training = match &info {
            Some(i) => format!("{} samples from {} well(s)", i.n_train, i.trained_on.len()),
            None => p
                .get("trained_on")
                .and_then(|v| v.as_array())
                .map(|a| format!("{} well(s)", a.len()))
                .unwrap_or_else(|| "not recorded".into()),
        };
        // SB-MLA-011. Appended rather than given its own column, so the fact reaches the PDF, the
        // Word twin and the workbook without changing a table shape four renderers agree on. It
        // belongs beside the training description because it qualifies it: "300 samples from 8
        // wells" reads very differently once you know THIS well was not one of them.
        let training = match p.get("well_role").and_then(|v| v.as_str()) {
            Some(role) => format!("{training}; this well: {role}"),
            None => training,
        };
        out.push(MlProvenanceRow {
            curves: curves.join(", "),
            model,
            algorithm: module.strip_prefix("ml:").unwrap_or(&module).to_string(),
            features: if features.is_empty() { "-".into() } else { features.join(", ") },
            target,
            training,
            blind: blind_sentence(p.get("blind")),
            log_set: set_name,
            run_date: created_at,
            train_hash: p
                .get("train_hash")
                .and_then(|v| v.as_str())
                .or(info.as_ref().and_then(|i| i.train_hash.as_deref()))
                .unwrap_or("not recorded")
                .to_string(),
        });
    }
    out
}

/// The provenance block's column headings, HERE rather than in each renderer.
///
/// Same argument as `office.rs`'s shared `Sheet`s: the PDF and the Word twin are two renderings of
/// ONE decision, not two implementations that can drift. A reader comparing the two documents for a
/// study is comparing them because something disagreed, and a column that says "Trained on" in one
/// and "Training data" in the other is a disagreement about wording pretending to be one about facts.
pub const ML_PROV_HEADERS: [&str; 6] = [
    "Curve(s)",
    "Model / algorithm",
    "Inputs, in order",
    "Trained on",
    "Blind performance",
    "Log set / date / rows",
];

/// The requirement's binding sentence, printed rather than assumed.
///
/// SB-MLA-010: a report MUST NOT present a model-derived curve as though it were measured or
/// deterministically computed. A reader cannot tell from a track — a predicted PERM is a smooth,
/// plausible curve — and by the time the number has been through a net-pay cutoff and a volumetric,
/// nobody downstream can either. ASCII on purpose: the PDF writer is Helvetica/WinAnsi and replaces
/// every non-ASCII character with a hyphen, so an em dash here would print as one anyway while the
/// Word twin kept the dash — the same sentence, set differently, in two documents of one study.
pub const ML_PROV_CAVEAT: &str = "The curves listed below were PREDICTED by a fitted model, not \
     measured and not computed by a deterministic petrophysical equation. Every number derived from \
     them - net pay, porosity-thickness, hydrocarbon pore volume - inherits the blind performance \
     stated here.";

impl MlProvenanceRow {
    /// The six printed cells, in `ML_PROV_HEADERS` order.
    ///
    /// Multi-line cells: a renderer wraps on `\n`, so the composition lives here and not in the two
    /// (soon three) places that draw it.
    pub fn cells(&self) -> [String; 6] {
        [
            // The target is named beside the curve, because "PERM_EST" alone does not say what
            // quantity it stands in for — and what it stands in for is the measured thing the
            // reader will otherwise assume it is.
            if self.target == "-" {
                self.curves.clone()
            } else {
                format!("{}\n(a prediction of {})", self.curves, self.target)
            },
            format!("{}\n{}", self.model, self.algorithm),
            self.features.clone(),
            self.training.clone(),
            self.blind.clone(),
            format!("{}\n{}\n{}", self.log_set, self.run_date, self.train_hash),
        ]
    }
}

/// SB-MLA-023 / SB-MLA-024 — the product's k-means and seed definitions, EMITTED into the Python
/// runners from the Rust constants that the native engine runs on.
///
/// `facies.rs` holds the definition because it holds the implementation; this function is what stops
/// there being a second copy of it written in Python. Restating `n_init=10, max_iter=300` in the
/// runner text would compile, run and look right — and would go stale the day somebody changed the
/// native side, which is exactly the history this requirement exists to end.
///
/// Emitted as module-level Python names rather than substituted at each call site so that the value
/// appears once in the generated source too, and so the conformance test has something to read.
fn ml_shared_constants_py() -> String {
    format!(
        "# Generated from facies.rs - SandiBumi's one k-means definition (SB-MLA-023).\n\
         KMEANS_N_INIT = {}\n\
         KMEANS_MAX_ITER = {}\n\
         KMEANS_TOL = {:e}\n\
         SEED_DEFAULT = {}\n\
         # SB-MLA-021 - the class code for a sample an algorithm REJECTED, as opposed to one it was\n\
         # never given. Emitted rather than written here so the runner, the log-view block track and\n\
         # the print path cannot disagree about which code means 'not one of the clusters'.\n\
         CLUSTER_REJECT = {}\n\
         # Round-3 item 5 - the suffix the spectrally textured prediction is emitted under. Emitted\n\
         # so the runner cannot spell it differently from the name resolver that has to place it.\n\
         SIM_SUFFIX = \"{}\"\n\
         # The default bound on a support-vector fit. Emitted for the same reason as the k-means\n\
         # numbers: the dialog shows this default to the user before the run, so a copy written into\n\
         # the runner text could disagree with what was on screen.\n\
         SVM_DEFAULT_MAX_ITER = {}\n\
         SVM_DEFAULT_MAX_ROWS = {}\n",
        crate::facies::KMEANS_RESTARTS,
        crate::facies::KMEANS_MAX_ITERS,
        crate::facies::KMEANS_TOL,
        crate::facies::SEED_DEFAULT as i64,
        CLUSTER_REJECT,
        SIM_SUFFIX,
        SVM_DEFAULT_MAX_ITER,
        SVM_DEFAULT_MAX_ROWS,
    )
}

/// The default `max_iter` for SVR and SVC: the most inner iterations a support-vector fit may take.
///
/// **It is a bound the fit is expected to finish INSIDE, since 2027-01-02.** It was 500 from
/// 2026-08-08 ("iteration count max 500"), deliberately below what a fit needs, because the only
/// alternative then was scikit-learn's own `-1`: an unbounded fit on a pooled field table sat for an
/// hour with no progress and no working Cancel. At 500 the fit never finished on real data - measured
/// on a 48-well density test it scored R2 -4.86 on blind wells - so the default was a model nobody
/// could use. What bounds the TIME now is the row cap below; this number is the second bound, set
/// above what a capped fit takes: libsvm counts its own inner iterations, and measured on that test
/// a fit on 6,000 rows converged in about 26,000 of them (13 s) and one on 20,000 rows in 62,000.
///
/// Still finite, and that is pinned: a fit that cannot converge must stop and say so. An ITERATION
/// bound rather than a stopwatch, because a run must reproduce: the same count gives the same model
/// on every machine, ten minutes gives a different one on a faster laptop.
pub const SVM_DEFAULT_MAX_ITER: i64 = 100_000;

/// The most rows a support-vector fit reads by default; a larger table is fitted on a drawn share.
///
/// The cost of the fit grows with about the square of the rows, so it is the rows that decide
/// whether it finishes at all. 6,000 is the size a support-vector fit is run at in the field study
/// this was measured on; there, the capped fit scored level with gradient boosting on blind wells
/// (R2 0.898 against 0.900), and 20,000 rows took four times as long and scored no better. The draw
/// is seeded, stated in the run's result, and recorded with the run's parameters. 0 means every row.
pub const SVM_DEFAULT_MAX_ROWS: i64 = 6_000;

/// SB-MLA-021 — the class code meaning "this sample was evaluated and belongs to no cluster".
///
/// Distinct from `NaN`, which in a class curve now means one thing only: never evaluated. A sample
/// DBSCAN rejects was measured, standardized and tested, and found not to belong to anything — that
/// is a finding about the rock, and storing it as missing throws the finding away.
///
/// Negative on purpose. Cluster ids run `0..K-1` ordered by ascending first-feature mean, so a reject
/// class appended after them would sit at the shaly end of an ordering it is not part of, and anyone
/// averaging a curve by facies code would read it as the shaliest rock in the well. A negative sorts
/// below every cluster and belongs to no part of the ramp.
///
/// Both renderers treat ANY negative class as rejected rather than testing this exact value, so the
/// display cannot silently mis-colour a code it does not recognise.
pub const CLUSTER_REJECT: i64 = -1;

/// SB-MLA-005 — the runtime probe, shared by the fitting runner and the apply runner.
///
/// ONE definition, because the whole point is to compare a model's recorded runtime against the one
/// about to load it, and two probes that named their components differently would report a mismatch
/// between `scikit-learn` and `sklearn` on an identical machine.
///
/// The set is not arbitrary. `joblib` is the SERIALISER — a pickle written by one version and read
/// by another is precisely the failure this record exists to name, and it is the component most
/// often overlooked because nobody thinks of it as participating in the fit. `scipy` is in because
/// scikit-learn's solvers reach into it, `numpy` because the arrays are its, and the interpreter
/// itself because a pickle protocol is a property of it.
///
/// `xgboost` is in for a different reason from the rest: when it is present it IS the estimator for
/// `gbdt`, so a model fitted under it and applied under a later one is exactly the case the
/// requirement names — "every library that participated in fitting". When it is absent the runner
/// substitutes a scikit-learn estimator (see SB-MLA-012), and its absence from the record is then
/// correct rather than a gap.
///
/// A missing package is written as an explicit JSON **null**, never omitted and never `""`. The three
/// states are genuinely different and the comparison needs all of them: a KEY THAT IS ABSENT means
/// this build never probed that component, so nothing can be said about it; `null` means it was
/// probed and was not installed; a string is the version. Only the middle one lets the drift check
/// report the case that matters most here — a model fitted with no `xgboost` (and therefore, per
/// SB-MLA-012, a substituted scikit-learn estimator) now being applied on a machine that has it.
/// An empty string would read as "version unknown", which calls for a different response again.
///
/// The probe IMPORTS the module rather than asking `importlib.metadata` for a distribution version:
/// the distribution is `scikit-learn` and the module is `sklearn`, and a probe naming it the first
/// way while the runner named it the second would report a mismatch on an identical machine.
const ML_RUNTIME_PY: &str = r#"
def _runtime():
    import sys as _s
    out = {"python": "%d.%d.%d" % _s.version_info[:3]}
    for _n in ("numpy", "scipy", "sklearn", "joblib", "xgboost"):
        try:
            out[_n] = __import__(_n).__version__
        except Exception:
            out[_n] = None
    return out


def knn_band(model, As, y_train):
    """The neighbours' own MEASURED target values, and how far away they were.

    Shared by the fitting runner and the apply runner deliberately. A saved model exists to be
    propagated to wells it has never seen, so the band written on apply has to be the same
    quantity as the band written on the fitting wells - two implementations of "the neighbour
    range" would let a curve mean one thing in the wells that trained it and another everywhere
    else, with nothing on the plot to show which.

    `_MIN` / `_MAX` are the SMALLEST and LARGEST real target value among the K nearest rocks.
    That is not a confidence interval and not the prediction plus or minus anything: it says
    "the closest K rocks we have measured had PEF between 3.1 and 4.8". A sigma would imply a
    fitted distribution nobody fitted, and would be symmetric about the prediction, which this
    deliberately is not - a lopsided band is the honest picture of a lopsided neighbourhood.

    `_DIST` is the MEAN distance to those K neighbours in the STANDARDISED feature space, and it
    is the curve that turns a prediction into something anyone can check. Near zero means the
    training set contains rock like this and the value is an interpolation between things that
    were measured; large means nothing in the training set looks like this and the value is an
    extrapolation the model has no basis for. Every predicted curve in this product has been
    quotable without that qualifier, which is how a synthetic log gets read as a measured one.
    """
    dist, idx = model.kneighbors(As)
    nb = np.asarray(y_train, dtype=np.float64)[idx]
    return [("_MIN", np.min(nb, axis=1).astype(np.float32)),
            ("_MAX", np.max(nb, axis=1).astype(np.float32)),
            ("_DIST", np.mean(dist, axis=1).astype(np.float32))]
"#;

/// The training runner: the shared constants, the runtime probe, the shared estimator definitions,
/// then the fit-and-apply body.
fn ml_runner() -> String {
    format!("{}{ML_RUNTIME_PY}{ML_BUILD_MODEL}{ML_RUNNER_BODY}", ml_shared_constants_py())
}

/// The leaderboard runner, from the SAME estimator definitions. Composing both from one fragment is
/// what makes SB-MLA-026 structural rather than a pair of copies somebody has to remember to sync.
fn ml_eval_runner() -> String {
    format!("{}{ML_BUILD_MODEL}{ML_EVAL_RUNNER_BODY}", ml_shared_constants_py())
}

/// The apply runner, carrying the same runtime probe so its answer can be compared with the model's.
fn ml_apply_runner() -> String {
    format!("{ML_RUNTIME_PY}{ML_APPLY_RUNNER}")
}

const ML_RUNNER_BODY: &str = r#"
import sys, json
import numpy as np

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(2)

header = json.loads(sys.stdin.buffer.readline().decode("utf-8"))
task = header["task"]; algo = header["algorithm"]; p = header["params"] or {}
d = header["d"]; n_train = header["n_train"]; has_y = header["has_target"]; n_apply = header["n_apply"]
save_model = bool(header.get("save_model", False))
feature_names = header.get("features") or []
has_groups = bool(header.get("has_groups", False))
# The blind set arrives as a per-ROW mask in the binary payload, not as a list of well indices.
# Both split modes reduce to the same thing here - holding out whole wells is one particular row
# mask - so the runner has one code path and cannot behave differently for the two. Sending it as
# a payload column rather than a JSON list also keeps the header small when 30% of 200 000 rows
# are held out.
has_blind = bool(header.get("has_blind", False))
total = (n_train * d + (n_train if has_y else 0) + n_apply * d
         + (n_train if has_groups else 0) + (n_train if has_blind else 0))
raw = sys.stdin.buffer.read(4 * total)
if len(raw) != 4 * total:
    fail("truncated input stream")
off = 0
def take(count):
    global off
    a = np.frombuffer(raw, dtype=np.float32, count=count, offset=4 * off).copy()
    off += count
    return a
X = take(n_train * d).reshape(n_train, d).astype(np.float64)
y = take(n_train).astype(np.float64) if has_y else None
A = take(n_apply * d).reshape(n_apply, d).astype(np.float64)
# One well index per training row. CROSS-VALIDATION always holds out whole WELLS with it, in both
# split modes and deliberately: a random fold puts the same well on both sides, and the model has
# then seen the interval it is being scored on. So a sample-mode run still gets one score that
# cannot leak, beside the sample-blind score it asked for.
groups = take(n_train).astype(np.int64) if has_groups else None
# Which rows are blind was decided in Rust - see split_blind_wells / split_blind_samples. The
# runner never draws the split itself: it has to be reported and re-runnable whatever the
# subprocess does with it.
blind = take(n_train) > 0.5 if has_blind else None
fit_rows = ~blind if blind is not None else None

# Per-feature transforms, applied BEFORE anything else touches the matrix - before the
# standardisation basis, before the split, before the fit. A model fitted on log10(RT) is a
# different model from one fitted on RT, and every number downstream has to describe the same one.
#
# A value the transform cannot represent (a zero or negative resistivity under a log) becomes
# MISSING, never nudged by an epsilon nobody chose and never clamped. Those are already invalid
# measurements, and inventing a floor for them would put a fabricated value into the fit. The count
# is reported, because silently losing rows is how a training set shrinks without anyone noticing.
TRANSFORMS = list(header.get("feature_transforms") or [])

def apply_transform(M, kind, j):
    if kind in ("", "none"):
        return 0
    col = M[:, j]
    finite_before = int(np.sum(np.isfinite(col)))
    with np.errstate(divide="ignore", invalid="ignore"):
        if kind == "log10":
            col = np.where(col > 0, np.log10(np.where(col > 0, col, 1.0)), np.nan)
        elif kind == "ln":
            col = np.where(col > 0, np.log(np.where(col > 0, col, 1.0)), np.nan)
        elif kind == "sqrt":
            col = np.where(col >= 0, np.sqrt(np.where(col >= 0, col, 0.0)), np.nan)
        else:
            fail("unknown feature transform '" + str(kind) + "'")
    M[:, j] = col
    return finite_before - int(np.sum(np.isfinite(col)))

transform_losses = {}
if TRANSFORMS:
    if len(TRANSFORMS) != d:
        fail("got " + str(len(TRANSFORMS)) + " feature transform(s) for " + str(d) + " input curve(s)")
    for j, kind in enumerate(TRANSFORMS):
        lost = apply_transform(X, kind, j) + apply_transform(A, kind, j)
        if lost:
            nm = str(feature_names[j]) if j < len(feature_names) else ("x%d" % j)
            transform_losses[nm] = {"transform": kind, "dropped": int(lost)}

try:
    import sklearn  # noqa: F401
except ImportError:
    fail('scikit-learn is not installed for this Python - run: "%s" -m pip install scikit-learn' % sys.executable)
from sklearn.preprocessing import StandardScaler

# A model whose optimiser GAVE UP is not a model that merely scored badly, and the two are
# indistinguishable from the score alone - an MLP that hit `max_iter` without converging returned
# an R2 of -50 on real data and sat in the table looking like a candidate that had simply lost.
# scikit-learn says so, loudly, through `ConvergenceWarning`; the runner used to discard it because
# warnings go to stderr and only the LAST stderr line is read, as the error.
#
# Recorded rather than raised: the fit did produce a model and the user may still want to look at
# it. What must not happen is the number being quoted without the qualification.
import warnings as _warnings
try:
    from sklearn.exceptions import ConvergenceWarning
except ImportError:
    ConvergenceWarning = None

CONVERGED = {"ok": True, "detail": ""}

def fit_model(model, Xf, yf):
    """`model.fit`, remembering whether the optimiser finished or ran out of iterations."""
    with _warnings.catch_warnings(record=True) as caught:
        _warnings.simplefilter("always")
        model.fit(Xf, yf)
    for w in caught:
        if ConvergenceWarning is not None and issubclass(w.category, ConvergenceWarning):
            CONVERGED["ok"] = False
            # One line, bounded: it is a note in a result panel, not a traceback.
            CONVERGED["detail"] = " ".join(str(w.message).split())[:400]
    return model

seed = int(P(p, "seed", SEED_DEFAULT))
supervised = task in ("regression", "classification")
metrics = {}
norm_basis = str(header.get("norm_basis") or "data")
norm_limits = header.get("norm_limits") or []
if bool(P(p, "standardize", True)) and norm_basis == "limits":
    # SB-MLA-033. A basis that does NOT come from the samples in hand, so adding a well to the
    # build set cannot move it - and therefore cannot move every boundary in the wells that were
    # already there. Rust has already checked that every feature has a usable pair and put them
    # in feature order; nothing is inferred here.
    #
    # Carried in a StandardScaler rather than applied inline, because the scaler is what travels
    # in the joblib dump. Doing the arithmetic here and dumping scaler=None would leave the
    # artifact silently un-normalised on apply - the exact "different transform, quietly wrong
    # rather than obviously broken" failure the artifact design exists to prevent. Setting
    # mean_ = low and scale_ = high - low makes transform() compute (x - low) / (high - low),
    # which maps the declared range onto 0..1.
    lo = np.array([float(a) for a, _ in norm_limits], dtype=float)
    hi = np.array([float(b) for _, b in norm_limits], dtype=float)
    scaler = StandardScaler()
    scaler.mean_ = lo
    scaler.scale_ = hi - lo
    scaler.var_ = scaler.scale_ ** 2
    scaler.n_features_in_ = int(lo.shape[0])
    scaler.n_samples_seen_ = 0
    Xs = scaler.transform(X) if n_train else X
    As = scaler.transform(A) if n_apply else A
    metrics["norm_basis"] = "limits"
    metrics["pre_transform"] = (
        "inputs normalised onto 0..1 against FIXED limits you set, not against the samples in "
        "this run. The basis does not move when the well set changes, so a boundary found today "
        "means the same thing after another well is added. A parameter in distance units - "
        "DBSCAN eps above all - is in fractions of each curve's declared range."
    )
    metrics["standardize_basis_mean"] = [round(float(v), 6) for v in lo]
    metrics["standardize_basis_scale"] = [round(float(v), 6) for v in (hi - lo)]
    # Values outside the declared range are NOT clipped: they land below 0 or above 1 and stay
    # ordered. Clipping would quietly merge everything past the limit into one value, which on a
    # distance-based method reads as a population of identical rock.
    _oob = int(np.sum((X < lo) | (X > hi))) if n_train else 0
    if _oob:
        metrics["norm_out_of_range"] = _oob
elif bool(P(p, "standardize", True)):
    # Fitted on the FIT rows only when a blind split is in force. A scaler that has seen the
    # blind wells' mean and scale makes the blind score optimistic by construction - the same
    # leak SB-MLA-028 closed in the leaderboard, and it would arrive here through the back door.
    basis = X[fit_rows] if (supervised and fit_rows is not None) else (X if supervised else A)
    scaler = StandardScaler().fit(basis)
    Xs = scaler.transform(X) if n_train else X
    As = scaler.transform(A) if n_apply else A
    metrics["norm_basis"] = "data"
    # SB-MLA-034 / SB-MLA-032. The pre-transform is ANNOUNCED, and so is the basis it was fitted on.
    # Standardisation is not cosmetic: it is what makes a DBSCAN eps meaningful, what stops a
    # resistivity in ohm-m dominating a porosity in v/v on any distance-based method, and it is
    # fitted on a particular set of rows - so the same model applied to a different well set is
    # standing on a different mean and scale. A user reading "eps = 0.5" needs to know that 0.5 is in
    # standard deviations of THIS basis.
    # SB-MLA-033's other half. The basis is DERIVED FROM THIS SELECTION, so it moves when the
    # selection does - and every boundary expressed in it moves with it, in the wells that were
    # already there. Saying so on every data-derived run is the only warning available at fit time;
    # the size of the move is reported on a retrain, where there is a previous basis to compare to.
    metrics["pre_transform"] = (
        "inputs standardised to zero mean and unit variance, fitted on %s (%d row(s)). Any parameter "
        "in distance units - DBSCAN eps above all - is in standard deviations of that basis, not in "
        "the curves' own units. This basis is computed from the wells in THIS run: change the well "
        "set and it is recomputed, which moves every boundary expressed in it - including in the "
        "wells you did not touch. Use fixed limits if you need a basis that holds still." % (
            "the FIT rows only, so the blind wells' mean and scale never reach the model"
            if (supervised and fit_rows is not None) else
            ("the training rows" if supervised else "the wells being clustered"),
            int(len(basis)),
        )
    )
    metrics["standardize_basis_mean"] = [round(float(v), 6) for v in np.atleast_1d(scaler.mean_)]
    metrics["standardize_basis_scale"] = [round(float(v), 6) for v in np.atleast_1d(scaler.scale_)]
else:
    scaler = None
    Xs, As = X, A
    # Stated as a choice rather than left as an absence: on any distance-based method this is the
    # difference between clustering rock and clustering whichever curve has the largest numbers.
    metrics["pre_transform"] = (
        "inputs used in their own units, NOT standardised - on a distance-based method (k-means, "
        "GMM, DBSCAN, k-NN, SVM) the curve with the largest numeric range will dominate the result"
    )

def fit_xy(yv):
    """The rows the model is allowed to learn from. Everything else is being kept honest."""
    return (Xs[fit_rows], yv[fit_rows]) if fit_rows is not None else (Xs, yv)

def name_protocol(key, sentence):
    """SB-MLA-027 - a score is a claim, and a claim without its protocol is not checkable.

    R-squared over the fitted rows, over folds of the same wells, and over wells the model never saw
    are three different numbers that answer three different questions, and they are routinely quoted
    as one. Kept as DATA next to the score rather than as prose in a note, so a renderer that prints
    the number can always find the sentence that qualifies it.
    """
    metrics.setdefault("score_protocols", {})[key] = sentence

def cv_score(model, scoring, key):
    """Validation score over the FIT wells.

    Folds are whole wells (GroupKFold) whenever the caller supplied groups. A plain `cv=5`
    splits pooled samples, so consecutive depths from one well land on both sides of the fold
    and the model is scored on rock it has already seen a metre away - the number that comes
    back is a smoothness measure, not a validation. The scaler is refitted inside each fold
    for the same reason.
    """
    Xf, yf = fit_xy(y if scoring == "r2" else y.astype(int))
    if len(yf) < 30:
        return
    try:
        from sklearn.model_selection import cross_val_score, GroupKFold, KFold
        from sklearn.pipeline import make_pipeline
        gf = groups[fit_rows] if (groups is not None and fit_rows is not None) else groups
        ng = int(len(np.unique(gf))) if gf is not None else 0
        est = make_pipeline(StandardScaler(), model) if scaler is not None else model
        if ng >= 2:
            nsp = min(5, ng)
            sc = cross_val_score(est, X[fit_rows] if fit_rows is not None else X, yf,
                                 cv=GroupKFold(n_splits=nsp), groups=gf, scoring=scoring)
            metrics[key] = float(np.mean(sc))
            metrics[key + "_folds"] = "%d wells held out one at a time" % nsp if nsp == ng else "%d well groups" % nsp
            name_protocol(key, "whole wells held out (%s) - this answers 'will it work on the next well'"
                          % metrics[key + "_folds"])
        else:
            # One well: there is no blind fold to be had, and saying so is the point.
            sc = cross_val_score(est, X if fit_rows is None else X[fit_rows], yf, cv=KFold(n_splits=5, shuffle=True, random_state=seed), scoring=scoring)
            metrics[key] = float(np.mean(sc))
            metrics[key + "_folds"] = "random folds within ONE well - not a blind score"
            # SB-MLA-019. The protocol DEGRADED, and the number it produced sits under the same key a
            # sound protocol would have used. Random folds within one well score the model on rock a
            # few centimetres from rock it was fitted on, so the number is a smoothness measure, not
            # a validation - and it reads HIGH, which is the wrong direction for a caveat to fail in.
            # Flagged as data rather than left in prose so a renderer cannot print the score without
            # being able to find the qualification.
            metrics["cv_degraded"] = True
            metrics[key + "_degraded"] = True
            name_protocol(key, "random folds inside ONE well - the model is scored on rock centimetres "
                               "from rock it was fitted on, so this measures smoothness, not validity, "
                               "and it reads higher than a real blind score would")
    except Exception as e:
        metrics["cv_error"] = str(e)

def class_reading(yv, pv, yfit, side):
    """What a classifier's accuracy on these rows is worth.

    Accuracy alone cannot be read on an uneven target. With coal at 1.6 % of the rows, answering
    "no coal" at every depth is right 98.4 % of the time: a model at 0.97 on blind wells looks
    excellent and is WORSE than that answer, and it may have found one coal in ten. So two things
    are stated beside every accuracy: the score of answering the commonest class of the FITTED rows
    at every depth, on these same rows, and for each class how many of its depths the model found.
    """
    vals, cnt = np.unique(yfit, return_counts=True)
    common = int(vals[int(np.argmax(cnt))])
    metrics["commonest_class"] = common
    metrics["accuracy_trivial_" + side] = float(np.mean(yv == common))
    metrics["found_" + side] = {str(int(c)): [int(np.sum((yv == c) & (pv == c))), int(np.sum(yv == c))]
                                for c in np.unique(yv)}

def blind_score(model, kind):
    """Score on the rows held out of the fit."""
    if blind is None or not int(np.sum(blind)):
        return
    Xb, yb = Xs[blind], y[blind]
    metrics["n_blind"] = int(np.sum(blind))
    metrics["n_fit"] = int(np.sum(fit_rows))
    if groups is not None:
        metrics["n_blind_wells"] = int(len(np.unique(groups[blind])))
        metrics["n_fit_wells"] = int(len(np.unique(groups[fit_rows])))
    # SB-MLA-027. Whole wells and drawn rows are not the same claim, and only the first answers
    # "will this work on the next well" - a row split leaves the held-out samples centimetres from
    # fitted ones. The protocol is stated with the score rather than inferred from the split mode.
    whole_wells = False
    if groups is not None:
        # Disjoint well sets is the property that matters, not the requested mode: it is what makes
        # the held-out rows rock the model has never been near.
        whole_wells = not (set(np.unique(groups[blind])) & set(np.unique(groups[fit_rows])))
    if whole_wells:
        blind_protocol = (
            "%d row(s) from %d WHOLE well(s) the model never saw - this answers 'will it work on the "
            "next well'" % (int(np.sum(blind)), int(metrics.get("n_blind_wells", 0)))
        )
    else:
        blind_protocol = (
            "%d row(s) drawn out of wells the model was also fitted on - held-out samples sit "
            "centimetres from fitted ones, so this reads higher than a whole-well score would"
            % int(np.sum(blind))
        )
    # `split_balance` used to be built here, from mean and standard deviation only, and under
    # positional names because the runner is only told the feature names when it is saving a model.
    # It is built in Rust now (`balance_table`), on `distribution.rs` - the shared statistics core -
    # so the percentiles agree with every other percentile in the product by construction instead of
    # by a third implementation being kept in step by hand.
    try:
        if kind == "r2":
            pb = model.predict(Xb)
            ss_res = float(np.sum((yb - pb) ** 2)); ss_tot = max(float(np.sum((yb - np.mean(yb)) ** 2)), 1e-12)
            metrics["r2_blind"] = 1.0 - ss_res / ss_tot
            metrics["rmse_blind"] = float(np.sqrt(np.mean((yb - pb) ** 2)))
            # Mean of predicted minus measured: the part of the error a constant shift would remove.
            # RMSE cannot show it - a model that reads 0.05 high everywhere and one that scatters
            # 0.05 either way have the same RMSE and need opposite fixes.
            err = pb - yb
            metrics["bias_blind"] = float(np.mean(err))
            for kk in ("r2_blind", "rmse_blind", "bias_blind"):
                name_protocol(kk, blind_protocol)
            # The picture of that score - see `BlindPlot` in ml.rs, which takes this key OUT of the
            # metrics before anything is stored. The crossplot rows are a SAMPLE, spread evenly over
            # the blind rows (they are ordered well by well, so the first N would be one well); the
            # histogram and the per-well scores are over EVERY blind row, so they agree with the
            # scores above by construction.
            nb = int(len(yb))
            ix = np.arange(0, nb, max(1, int(np.ceil(nb / 2000.0))))[:2000]
            gb = groups[blind].astype(int) if groups is not None else np.zeros(nb, dtype=int)
            fin = lambda a: [None if not np.isfinite(v) else round(float(v), 6) for v in a]
            # Axis at the 99.5th percentile of the absolute error, so a handful of wild rows cannot
            # flatten the histogram; what falls outside is COUNTED, never drawn into the end bins.
            lim = float(np.percentile(np.abs(err), 99.5))
            if not lim > 0:
                lim = 1e-9
            counts, _ = np.histogram(err, bins=41, range=(-lim, lim))
            per = []
            for g in np.unique(gb):
                k = gb == g
                st = float(np.sum((yb[k] - np.mean(yb[k])) ** 2))
                # A well whose measured values do not vary has no R2: there is no variance to explain.
                per.append({"group": int(g), "n": int(np.sum(k)),
                            "r2": (1.0 - float(np.sum(err[k] ** 2)) / st) if st > 0 else None,
                            "rmse": float(np.sqrt(np.mean(err[k] ** 2))), "bias": float(np.mean(err[k]))})
            metrics["blind_plot"] = {
                "actual": fin(yb[ix]), "pred": fin(pb[ix]), "group": [int(v) for v in gb[ix]],
                "sampled": int(len(ix)), "total": nb,
                "hist": {"lo": -lim, "hi": lim, "counts": [int(c) for c in counts],
                         "outside": int(np.sum(np.abs(err) > lim)),
                         "below": int(np.sum(err < -lim)), "above": int(np.sum(err > lim))},
                "wells": per,
            }
        else:
            pb = model.predict(Xb); ybi = yb.astype(int)
            metrics["accuracy_blind"] = float(np.mean(pb == ybi))
            name_protocol("accuracy_blind", blind_protocol)
            class_reading(ybi, pb, y[fit_rows].astype(int), "blind")
    except Exception as e:
        metrics["blind_error"] = str(e)

SILHOUETTE_CAP = 5000

def note_convergence(n_iter, cap, converged):
    """SB-MLA-016 - did the fit STOP, or did it merely run out of iterations?

    Two runs that both return labels, plot identically, and mean completely different things. An
    exhausted fit is a partial answer presented as a final one, and scikit-learn's own signal for it
    is a warning nobody sees from a subprocess.
    """
    metrics["converged"] = bool(converged)
    metrics["n_iter"] = int(n_iter)
    metrics["max_iter"] = int(cap)
    if not converged:
        metrics["convergence_note"] = (
            "the fit did NOT converge: it stopped after hitting the %d-iteration cap, so this is "
            "where the optimiser had got to and not where it was going. Raise max_iter, or take the "
            "result as provisional." % int(cap)
        )

SPEC_GRID = np.linspace(0.0, 0.5, 257)

def target_spectrum(measured, gf):
    """The measured target's amplitude density, averaged over the fit wells.

    PER WELL, not over the pooled matrix. The fit rows are many wells stacked end to end, and an
    FFT across that stack reads every well boundary as a step - the spectrum would then be
    dominated by the joins, which are an artifact of how the matrix was assembled and not a
    property of any rock. Averaged on a common normalised-frequency grid because the wells have
    different lengths, and normalised per sample so a long well does not outvote a short one.
    """
    dens = []
    wells = np.unique(gf) if gf is not None else [None]
    for w in wells:
        yw = measured if w is None else measured[gf == w]
        yw = yw[np.isfinite(yw)]
        if len(yw) < 32:
            continue
        s = yw - np.mean(yw)
        a = np.abs(np.fft.rfft(s)) / float(len(s))
        dens.append(np.interp(SPEC_GRID, np.fft.rfftfreq(len(s)), a))
    if not dens:
        return None, 0
    return np.mean(np.asarray(dens), axis=0), len(dens)

SPEC_SMOOTH = 5

def smooth_band(power, w):
    """Boxcar-average a periodogram over neighbouring frequencies.

    A raw periodogram FLUCTUATES about the true spectral density - it is an inconsistent estimator,
    its variance does not fall with sample count. About half its bins therefore read low by chance,
    and because the deficit below is rectified at zero, every one of those becomes energy that gets
    ADDED. Left unsmoothed, a prediction that already had exactly its target's resolution came back
    measurably rougher than the log it was matched to.

    The window makes the two sides comparable rather than tuning a result: the target density is
    already averaged over every fit well, while a single segment's periodogram has no averaging at
    all, so one side was a density and the other was noise around one. Measured on synthetic logs at
    widths 1/5/9/17/33 - 5 reproduced the target's roughness to within 0.2%, and wider windows were
    worse in both directions because they flatten the peaks the deficit is measured against.
    """
    if w <= 1:
        return power
    pad = w // 2
    return np.convolve(np.pad(power, pad, mode="edge"), np.ones(w) / float(w), mode="valid")[:len(power)]

def spectral_texture(pred, measured, gf, seed):
    """Round-3 item 5 - give the prediction the frequency content its target has and it lacks.

    A regression predicts the CONDITIONAL MEAN, so it is smooth by construction: it can only carry
    through detail its inputs contain, and a curve read over feet cannot produce detail measured
    over inches. Writing that smooth curve under the target's name overstates what was resolved.

    What this does is add a seeded random-phase realisation whose amplitude spectrum makes up the
    DEFICIT between the measured target's density and the prediction's own. So the result has the
    target's frequency content while keeping the prediction's low frequencies untouched - the
    deficit is zero wherever the prediction already has as much energy as the target, and the DC
    term is forced to zero so the mean never moves.

    **The added detail is not a measurement.** It is one plausible realisation of infinitely many:
    correct in its statistics, arbitrary in its placement. That is why this is off by default, why
    it is written under its OWN curve name, and why the note says so in the words a reader needs -
    no bed in the added detail should be correlated between wells.

    Applied only across gap-free runs of 32+ samples. An FFT spanning a gap reads the gap as
    periodicity and stamps that invented period across the whole segment.
    """
    dens, n_wells = target_spectrum(measured, gf)
    if dens is None:
        return None, "not applied: no fit well has 32+ measured target samples to take a spectrum from"
    out = np.array(pred, dtype=np.float64)
    ok = np.isfinite(out)
    rng = np.random.RandomState(int(seed) & 0x7FFFFFFF)
    applied = 0
    runs = 0
    i = 0
    n = len(out)
    while i < n:
        if not ok[i]:
            i += 1
            continue
        j = i
        while j < n and ok[j]:
            j += 1
        length = j - i
        if length >= 32:
            seg = out[i:j]
            centred = seg - np.mean(seg)
            have = smooth_band(np.abs(np.fft.rfft(centred)) ** 2, SPEC_SMOOTH) ** 0.5
            want = np.interp(np.fft.rfftfreq(length), SPEC_GRID, dens) * float(length)
            deficit = np.sqrt(np.maximum(0.0, want ** 2 - have ** 2))
            deficit[0] = 0.0
            phase = rng.uniform(0.0, 2.0 * np.pi, len(deficit))
            resid = np.fft.irfft(deficit * (np.cos(phase) + 1j * np.sin(phase)), length)
            out[i:j] = seg + resid
            applied += length
            runs += 1
        i = j
    if applied == 0:
        return None, "not applied: no gap-free run of 32 or more samples to take a spectrum across"
    return out.astype(np.float32), (
        "%d sample(s) across %d gap-free run(s) carry ADDED detail, matched to the amplitude "
        "spectrum of the measured target over %d fit well(s). The added detail is consistent with "
        "the target's frequency content and is NOT a measurement: it is one realisation of many, "
        "correct in its statistics and arbitrary in its placement. Do not correlate a bed seen only "
        "in this curve between wells, and quote the plain prediction for anything that has to be "
        "defended sample by sample." % (applied, runs, n_wells)
    )

outs = []
if task == "regression":
    model, build_note = build_model(task, algo, p, seed, int(np.sum(fit_rows)) if fit_rows is not None else len(y))
    if model is None:
        fail("unknown regression algorithm '" + algo + "'")
    if build_note:
        metrics["note"] = build_note
    if SUBSTITUTION:
        # SB-MLA-012: the id a later reader must match on is the one that actually ran.
        metrics["algorithm_requested"] = SUBSTITUTION["requested"]
        metrics["algorithm_used"] = SUBSTITUTION["used"]
    cv_score(model, "r2", "r2_cv")
    Xf, yf = fit_xy(y)
    # NOT refitted on the blind wells afterwards. The blind wells still get their curve, so the
    # prediction there can be laid against core and looked at - which is the whole reason a
    # petrophysicist holds a well back. Refitting would make that curve in-sample and leave the
    # reported score describing a model that no longer exists.
    fit_model(model, Xf, yf)
    model = unwrap_row_cap(model, len(yf), metrics)
    pred = model.predict(Xf)
    ss_res = float(np.sum((yf - pred) ** 2)); ss_tot = max(float(np.sum((yf - np.mean(yf)) ** 2)), 1e-12)
    metrics["r2_train"] = 1.0 - ss_res / ss_tot
    metrics["rmse_train"] = float(np.sqrt(np.mean((yf - pred) ** 2)))
    metrics["n_train"] = n_train
    # SB-MLA-027. The in-sample score. It is the one most likely to be quoted as an answer and the
    # one that answers least: a model with enough capacity drives it toward 1 by memorising, so it
    # measures capacity, not skill.
    for kk in ("r2_train", "rmse_train"):
        name_protocol(kk, "the rows the model was FITTED ON - in-sample, so it measures how much the "
                          "model could memorise and not how it will behave on rock it has not seen")
    blind_score(model, "r2")
    base_pred = model.predict(As).astype(np.float32)
    outs.append(("", base_pred))
    if hasattr(model, "kneighbors"):
        outs.extend(knn_band(model, As, yf))
        # What "far" MEANS, in the same units as the _DIST curve. A distance with no reference is
        # a number nobody can act on: 0.8 is unremarkable in one feature set and off the end of the
        # world in another. These two are what the fitted rock itself looked like, so a _DIST well
        # above them is the run saying it has left the data behind.
        #
        # k+1 neighbours with the first column dropped, because every fitting sample is in the
        # index and would otherwise match ITSELF at distance zero - a reference that flattered
        # every comparison made against it.
        kq = int(getattr(model, "n_neighbors", 5))
        if len(Xf) > kq:
            dtr, _ = model.kneighbors(Xf, n_neighbors=kq + 1)
            dtr = np.mean(dtr[:, 1:], axis=1)
            metrics["knn_dist_train_p50"] = round(float(np.percentile(dtr, 50)), 4)
            metrics["knn_dist_train_p90"] = round(float(np.percentile(dtr, 90)), 4)
            name_protocol("knn_dist_train_p50",
                          "the typical distance from a FITTING sample to its k nearest neighbours, "
                          "excluding itself - the scale the _DIST curve should be read against")
            name_protocol("knn_dist_train_p90",
                          "the 90th percentile of that distance - a _DIST above this is rock the "
                          "fitting set barely covered, and the prediction there is an extrapolation")
    # Round-3 item 5, second half. OFF by default: the plain prediction is the defensible curve,
    # and a textured one that arrived without being asked for would be quoted as a measurement.
    if bool(P(p, "spectral_texture", False)):
        gf_spec = groups[fit_rows] if (groups is not None and fit_rows is not None) else groups
        sim, spec_note = spectral_texture(base_pred, yf, gf_spec, seed)
        if sim is not None:
            outs.append((SIM_SUFFIX, sim))
        metrics["spectral_texture"] = spec_note

elif task == "classification":
    whole_number_refusal(y)
    yi = y.astype(int)
    one_class_refusal(fit_xy(yi)[1])
    model, build_note = build_model(task, algo, p, seed, int(np.sum(fit_rows)) if fit_rows is not None else len(y))
    if model is None:
        fail("unknown classification algorithm '" + algo + "'")
    if build_note:
        metrics["note"] = build_note
    if SUBSTITUTION:
        # SB-MLA-012: the id a later reader must match on is the one that actually ran.
        metrics["algorithm_requested"] = SUBSTITUTION["requested"]
        metrics["algorithm_used"] = SUBSTITUTION["used"]
    cv_score(model, "accuracy", "accuracy_cv")
    Xf, yf = fit_xy(yi)
    fit_model(model, Xf, yf)
    model = unwrap_row_cap(model, len(yf), metrics)
    pf = model.predict(Xf)
    metrics["accuracy_train"] = float(np.mean(pf == yf))
    class_reading(yf, pf, yf, "train")
    name_protocol("accuracy_train", "the rows the model was FITTED ON - in-sample, so it measures how "
                                    "much the model could memorise and not how it will behave on rock "
                                    "it has not seen")
    metrics["class_counts"] = {str(c): int(np.sum(yf == c)) for c in np.unique(yf)}
    metrics["n_train"] = n_train
    blind_score(model, "accuracy")
    outs.append(("", model.predict(As).astype(np.float32)))
    outs.append(("_PROB", np.max(model.predict_proba(As), axis=1).astype(np.float32)))
    # SB-MLA-030. A `_PROB` curve is not one quantity across this product, and the differences
    # matter: a calibrated posterior, a distance-derived score squeezed through Platt scaling, and a
    # k-NN vote fraction are read the same way off a track and mean different things. Declared per
    # run, in words, rather than left to a mnemonic that cannot carry the distinction.
    metrics["prob_definition"] = PROB_MEANING.get(
        algo, "the winning class's score from %s, normalised across classes to sum to 1" % algo)
    metrics["prob_normalisation"] = "across the classes at each depth, summing to 1"

elif task == "clustering":
    k = int(P(p, "k", 5))
    prob = None
    # SB-MLA-014. k cannot exceed the number of samples there are to cluster, and scikit-learn
    # would raise rather than explain. Reported as a CLAMP, not silently substituted: "you asked
    # for 12 and got 4" is a fact about the data the user needs, and a run that quietly returned
    # 4 clusters under a request for 12 would be read as 12 clusters that happened to merge.
    # Not for HDBSCAN, which does not take a cluster count at all — clamping a number it never reads
    # would report a correction that changed nothing about the answer.
    if n_apply and k > n_apply and algo != "hdbscan":
        k = max(1, int(n_apply))
        P_used("k", k)
        metrics["k_clamped"] = "k was reduced to %d: there are only %d samples to cluster" % (k, n_apply)
    if algo == "kmeans":
        from sklearn.cluster import KMeans
        # SB-MLA-023: n_init / max_iter / tol come from facies.rs, not from scikit-learn's defaults
        # and not from a number typed here. Restart count and iteration cap decide WHICH local
        # optimum k-means lands in, so two engines configured differently are two methods.
        km = KMeans(n_clusters=k, n_init=KMEANS_N_INIT, max_iter=KMEANS_MAX_ITER,
                    tol=KMEANS_TOL, random_state=seed)
        labels = km.fit_predict(As)
        # SB-MLA-016. A run that stopped because it converged and one that stopped because it hit
        # the iteration cap are different results, and both return labels that plot identically.
        # The second is a partial answer presented as a final one.
        note_convergence(int(km.n_iter_), int(KMEANS_MAX_ITER), int(km.n_iter_) < int(KMEANS_MAX_ITER))
    elif algo == "gmm":
        from sklearn.mixture import GaussianMixture
        gm_max = int(P(p, "max_iter", 100))
        gm = GaussianMixture(n_components=k, random_state=seed, max_iter=gm_max).fit(As)
        note_convergence(int(gm.n_iter_), gm_max, bool(gm.converged_))
        resp = gm.predict_proba(As)
        labels = np.argmax(resp, axis=1); prob = np.max(resp, axis=1)
        # SB-MLA-015. A component the fit drove to (almost) no weight is not a cluster the rock has;
        # it is the mixture telling you k was too high. Silently leaving it in the count makes a
        # 6-component answer out of a 5-component one.
        tiny = [int(i) for i, w in enumerate(gm.weights_) if float(w) < 0.01]
        if tiny:
            metrics["degenerate_components"] = (
                "%d of %d mixture component(s) hold under 1%% of the weight - the fit is telling you "
                "k is higher than the data supports" % (len(tiny), k)
            )
    elif algo == "hier":
        from sklearn.cluster import AgglomerativeClustering
        # SB-MLA-046. The linkage names are scikit-learn's own enumeration, and 'ward' is its
        # default; it is the only one that minimises within-cluster variance, which is the same
        # criterion facies.rs's k-means and hfu.rs's Ward partition use - so it is the choice that
        # keeps the three consistent rather than an arbitrary pick.
        link = str(P(p, "linkage", "ward"))
        if link not in ("ward", "complete", "average", "single"):
            fail("unknown linkage '" + link + "' - one of: ward, complete, average, single")
        labels = AgglomerativeClustering(n_clusters=k, linkage=link).fit_predict(As)
    elif algo == "dbscan":
        from sklearn.cluster import DBSCAN
        eps = float(P(p, "eps", 0.5))
        # SB-MLA-053. `eps` is a DISTANCE, and what one unit of it means is decided entirely by the
        # pre-transform. Standardised, it is a multiple of a standard deviation and the same 0.5
        # means the same thing on any field. Un-standardised, it is in the mixed units of whatever
        # curves were picked - a deep resistivity in ohm-m and a porosity in v/v are three orders of
        # magnitude apart, so the resistivity alone decides every neighbourhood and the porosity
        # contributes nothing. The result is not an error; it is one huge cluster, or noise
        # everywhere, and nothing says why.
        #
        # The name stays `eps` because that is scikit-learn's own and renaming it would fork the
        # vocabulary. What it multiplies is DECLARED instead, and the meaningless case is called out
        # rather than left for the user to infer from a bad answer.
        metrics["eps_unit"] = (
            "standard deviations of the standardisation basis" if scaler is not None
            else "the RAW mixed units of the selected curves"
        )
        if scaler is None:
            metrics["eps_warning"] = (
                "eps = %g is being applied in the curves' own units because standardisation is off. "
                "Whichever input has the largest numeric range decides every neighbourhood on its "
                "own, and the others contribute nothing - this usually returns one huge cluster or "
                "noise everywhere, with no error. Turn standardisation on, or set eps in the units "
                "of your largest-range curve deliberately." % eps
            )
        labels = DBSCAN(eps=eps, min_samples=int(P(p, "min_samples", 10))).fit_predict(As)
    elif algo == "hdbscan":
        try:
            from sklearn.cluster import HDBSCAN
        except ImportError:
            import sklearn as _sk
            fail("HDBSCAN needs scikit-learn 1.3 or newer; this Python has " + _sk.__version__
                 + '. Run: "%s" -m pip install -U scikit-learn' % sys.executable)
        # The one clustering method here that CHOOSES its own cluster count rather than being told
        # one, and that tolerates clusters of very different size and density. That combination is
        # what a thin coal bed against a thick sand needs: k-means splits the sand to balance the
        # count, and DBSCAN needs one `eps` to suit both densities at once, which no single value
        # does. `k` is deliberately ignored for this algorithm - see the note below, which says so
        # rather than letting a k the user typed sit there looking honoured.
        #
        # `min_cluster_size` is in SAMPLES, and that makes it a thickness question in disguise: at a
        # half-foot sampling, 20 samples is ten feet of hole. The smallest facies unit worth naming
        # is the analyst's call about their field, so it is stated in the dialog in those terms and
        # never inferred from the data.
        mcs = int(P(p, "min_cluster_size", 25))
        if mcs < 2:
            fail("min_cluster_size must be at least 2 - a single sample is not a cluster")
        # min_samples defaults to min_cluster_size in scikit-learn; 0 here means "leave it there"
        # rather than a value nobody chose.
        ms = int(P(p, "min_samples", 0))
        hd = HDBSCAN(min_cluster_size=mcs, min_samples=(ms if ms > 0 else None))
        labels = hd.fit_predict(As)
        # Membership STRENGTH, not a posterior - see the prob block below. Carried because it is the
        # honest way to read an HDBSCAN facies track: the core of a unit and its fuzzy edge are both
        # labelled, and only this says which is which.
        prob = np.asarray(hd.probabilities_, dtype=float)
        metrics["chosen_k"] = int(len([c for c in np.unique(labels) if c >= 0]))
        metrics["k_ignored"] = (
            "HDBSCAN chooses its own cluster count from the data; it found %d. The K setting is not "
            "used by this algorithm - min_cluster_size is what decides how fine the answer is."
            % metrics["chosen_k"]
        )
        if scaler is None:
            # Not the `eps` unit trap (min_cluster_size is a count), but the same underlying cause:
            # the mutual-reachability distances this builds its tree from are computed in whatever
            # units the curves arrived in.
            metrics["metric_warning"] = (
                "standardisation is off, so the density estimate is computed in the curves' own "
                "mixed units and whichever input has the largest numeric range dominates every "
                "distance. The cluster count will reflect that curve more than the rock."
            )
    else:
        fail("unknown clustering algorithm '" + algo + "'")
    # SB-MLA-021. Real clusters get ids ordered by first-feature mean; a sample the algorithm
    # REJECTED (DBSCAN noise) is written as CLUSTER_REJECT (-1), not as NaN.
    #
    # "this sample is an outlier the model refuses to classify" and "this sample had no RHOB" are
    # different statements about the rock, and leaving both missing conflates them - the rejected
    # sample was measured, evaluated, and found not to belong to anything, which is a finding. NaN
    # in this curve now means one thing only: never evaluated.
    #
    # -1 rather than an id after the clusters, because cluster ids are ordered by ascending
    # first-feature mean and appending the reject class would put it at the shaly end of an ordering
    # it is not part of - anyone averaging a curve by facies code would read it as the shaliest rock
    # in the well. A negative sorts below every cluster and belongs to no part of the ramp.
    ids = [int(c) for c in np.unique(labels) if c >= 0]
    if not ids:
        fail("clustering found no clusters (DBSCAN: widen eps / lower min_samples)")
    order = sorted(ids, key=lambda c: float(np.mean(A[labels == c, 0])))
    remap = {c: i for i, c in enumerate(order)}
    out = np.full(n_apply, np.nan, dtype=np.float32)
    for c, i in remap.items():
        out[labels == c] = i
    n_reject = int(np.sum(labels < 0))
    if n_reject:
        out[labels < 0] = CLUSTER_REJECT
    metrics["cluster_sizes"] = {str(remap[c]): int(np.sum(labels == c)) for c in order}
    # The per-cluster fingerprint is built on the RUST side (`cluster_table`), not here. The runner
    # is only told the curve names when a model is being saved, which for an unsupervised task is
    # never - which is why the balance table is built there too, and why it used to read x0, x1, x2.
    # Rust has the names, the raw matrix and the labels this run just produced, and `distribution.rs`
    # is the product's one percentile definition rather than a second one written in numpy.
    # Both density methods REJECT samples rather than forcing every one into a cluster, so both owe
    # the reader the count. Leaving HDBSCAN out of this would have been the easy miss: its curve
    # would carry CLUSTER_REJECT values with nothing anywhere saying how many, and a facies track
    # that is 40% rejected is a different finding from one that is 2%.
    if algo in ("dbscan", "hdbscan"):
        metrics["noise_pct"] = round(float(np.mean(labels < 0) * 100), 2)
        metrics["n_rejected"] = n_reject
        metrics["reject_code"] = CLUSTER_REJECT
    # SB-MLA-014, the other half. Fewer clusters came back than were asked for. For k-means that is
    # an empty cluster; for DBSCAN it is the density parameters. Either way the answer is not the
    # one requested and the count is what a reader will quote.
    if algo != "dbscan" and len(ids) < k:
        metrics["k_short"] = (
            "%d cluster(s) came back out of the %d asked for - the rest were empty, which means the "
            "data does not separate that far" % (len(ids), k)
        )
    if len(ids) > 1:
        try:
            from sklearn.metrics import silhouette_score
            keep = np.where(labels >= 0)[0]
            n_scored = len(keep)
            # SB-MLA-020. Subsampled because the score is O(n^2); the CAP is stated with the number
            # so it is never read as a whole-field figure beside metrics that are.
            if len(keep) > SILHOUETTE_CAP:
                keep = np.random.RandomState(seed).choice(keep, SILHOUETTE_CAP, replace=False)
            metrics["silhouette"] = round(float(silhouette_score(As[keep], labels[keep])), 4)
            metrics["silhouette_basis"] = (
                "all %d clustered sample(s)" % n_scored if n_scored <= SILHOUETTE_CAP else
                "a seeded random %d of %d clustered sample(s) - this score is a sample, unlike the "
                "counts beside it" % (SILHOUETTE_CAP, n_scored)
            )
        except Exception as e:
            metrics["silhouette_error"] = str(e)
    outs.append(("", out))
    if prob is not None:
        # SB-MLA-030. Two algorithms produce a `_PROB` curve here and they are NOT the same quantity.
        # GMM's is a posterior over the components, summing to 1 across them. HDBSCAN's is a
        # membership STRENGTH within the one cluster the sample was assigned to - it does not sum to
        # anything, and a 0.4 means "this sample sits at the fuzzy edge of its own cluster", not
        # "it might belong to another one". Read the second as the first and a facies track's
        # boundaries look uncertain in exactly the places they are most certain.
        if algo == "hdbscan":
            metrics["prob_definition"] = (
                "the STRENGTH with which this sample belongs to the cluster it was given - 1.0 at "
                "the dense core of a unit, falling toward 0 at its edge. NOT a posterior: it says "
                "nothing about which other cluster the sample might belong to, and it does not sum "
                "to 1 across clusters"
            )
            metrics["prob_normalisation"] = "none - it is a per-sample strength, not a distribution"
        else:
            metrics["prob_definition"] = (
                "the winning mixture component's RESPONSIBILITY - a true posterior over the components. "
                "1.0 is unambiguous; about 1/K means the sample sits on a boundary between components"
            )
            metrics["prob_normalisation"] = "across the K mixture components at each depth, summing to 1"
        outs.append(("_PROB", prob.astype(np.float32)))

elif task == "reduction":
    if algo == "pca":
        from sklearn.decomposition import PCA
        c = max(1, min(d, int(P(p, "n_components", 3))))
        P_used("n_components", c)
        pca = PCA(n_components=c, random_state=seed)
        Z = pca.fit_transform(As)
        # SB-MLA-048. A principal component is only defined up to its SIGN - the eigenvector solver
        # may return either, and which one it returns can change with the sample set, the LAPACK
        # build or the scikit-learn version. Left alone, the same wells re-run next month give a PC1
        # that is the mirror of the one in last month's report: every crossplot reversed, every
        # "high PC1 is the clean sand" statement inverted, and nothing to show anything changed.
        #
        # The convention: each component is oriented so its loading on the FIRST feature curve is
        # non-negative. Anchored to the user's own first input rather than to the largest loading,
        # because the largest loading can itself change between runs and a rule that moves is not a
        # convention. Same reasoning as the cluster ordering - put the curve you want to read the
        # component against first.
        flip = np.where(pca.components_[:, 0] < 0.0, -1.0, 1.0)
        Z = Z * flip[np.newaxis, :]
        loadings = pca.components_ * flip[:, np.newaxis]
        metrics["explained_variance_pct"] = [round(float(v) * 100, 2) for v in pca.explained_variance_ratio_]
        # SB-MLA-047. The variance ratios say how much each component carries; the LOADINGS say what
        # it is made of, which is the half a petrophysicist reads. Reported per component as
        # {curve: weight}, so "PC1 is mostly density against neutron" is answerable without
        # re-deriving it.
        # The header's feature list is the authority; the positional fallback keeps a loadings table
        # readable rather than absent if it ever arrives short.
        fname = lambda j: str(feature_names[j]) if j < len(feature_names) else ("x%d" % j)
        metrics["loadings"] = {
            str(i + 1): {fname(j): round(float(loadings[i, j]), 4) for j in range(loadings.shape[1])}
            for i in range(loadings.shape[0])
        }
        metrics["sign_convention"] = (
            "each component is oriented so its loading on %s is non-negative, so a re-run cannot "
            "silently mirror a crossplot" % fname(0)
        )
    elif algo == "tsne":
        if n_apply > 20000:
            fail("t-SNE is limited to 20000 samples (got " + str(n_apply) + ") - select fewer wells")
        from sklearn.manifold import TSNE
        perp = min(float(P(p, "perplexity", 30.0)), max(5.0, (n_apply - 1) / 3.0))
        P_used("perplexity", perp)
        ts = TSNE(n_components=2, perplexity=perp, random_state=seed)
        Z = ts.fit_transform(As)
        if hasattr(ts, "kl_divergence_"):
            metrics["kl_divergence"] = round(float(ts.kl_divergence_), 4)
    elif algo == "autoencoder":
        fail("autoencoders need PyTorch and are not wired up yet - use PCA for now")
    else:
        fail("unknown reduction algorithm '" + algo + "'")
    for i in range(Z.shape[1]):
        outs.append((str(i + 1), Z[:, i].astype(np.float32)))
else:
    fail("unknown task '" + task + "'")

metrics["n_apply"] = n_apply
# SB-MLA-001: the EFFECTIVE parameter set, defaults included and marked as defaults. Rust cannot
# assemble this - it does not know which of the caller's keys this algorithm actually read, nor
# what the runner substituted for the ones it did not send.
metrics["effective_params"] = EFFECTIVE

# A fitted model is an ARTIFACT, not a by-product of one run: dump it so the SAME model can be
# applied to other wells later. The SCALER goes with it - refitting a StandardScaler on the apply
# wells would be a different transform, and the predictions would be quietly wrong rather than
# obviously broken. The feature NAMES go with it too, so the apply side can prove it is feeding
# the columns the model was fitted on, in the order it was fitted on them.
model_blob = b""
sklearn_version = ""
if save_model and supervised:
    try:
        import io as _io, joblib, sklearn as _sk
        buf = _io.BytesIO()
        # `transforms` rides in the SAME dump as the scaler and for the same reason. A model fitted
        # on log10(RT) fed raw RT predicts confident nonsense that nothing downstream can catch -
        # the scaler would absorb none of it, and the numbers stay in range and look plausible.
        # Storing it outside the artifact would let the two drift; storing it inside makes the
        # artifact self-describing, which is what the ordered-feature contract already relies on.
        bundle_out = {"scaler": scaler, "model": model, "features": feature_names,
                      "transforms": list(TRANSFORMS), "task": task, "algorithm": algo}
        if hasattr(model, "kneighbors"):
            # The fitted targets, stored EXPLICITLY rather than read back off the estimator's
            # private `_y` on apply. A k-NN estimator does carry them, but under a private name that
            # is scikit-learn's to rename between versions - and a saved model whose band silently
            # stopped working after a library upgrade would fail in the one place nothing checks.
            bundle_out["knn_y"] = np.asarray(yf, dtype=np.float64)
        joblib.dump(bundle_out, buf, compress=3)
        model_blob = buf.getvalue()
        sklearn_version = _sk.__version__
    except Exception as e:
        # Never lose the RUN because the artifact could not be saved - the curves are already
        # computed. Report it and let the caller say so.
        metrics["model_save_error"] = str(e)

if TRANSFORMS and any(t not in ("", "none") for t in TRANSFORMS):
    metrics["feature_transforms"] = list(TRANSFORMS)
if transform_losses:
    # Rows a transform could not represent. Reported per curve, because "40 zero resistivities"
    # and "half the porosity column" are different problems with the same total.
    metrics["transform_dropped"] = transform_losses

# The optimiser gave up rather than finished. Carried as DATA rather than folded into a prose note,
# so a renderer cannot print the score without being able to find the qualification - the same rule
# `cv_degraded` follows, and for the same reason: this one reads as a plausible bad score.
if not CONVERGED["ok"]:
    metrics["not_converged"] = CONVERGED["detail"] or "the optimiser stopped at its iteration limit"

# SB-MLA-005. Reported on EVERY run, not only when a model is saved: the curve is as much a product
# of this library set as the artifact is, and a run that saved nothing still has to be reproducible.
# joblib is in here because it is the SERIALISER - a pickle written by one version and read by
# another is the failure this record exists to name - and scipy because sklearn's solvers reach into
# it. Missing entries are omitted rather than written empty, so "not installed" cannot be read as
# "version unknown".
sys.stdout.buffer.write((json.dumps({"suffixes": [s for s, _ in outs], "metrics": metrics,
                                     "model_len": len(model_blob), "sklearn": sklearn_version,
                                     "runtime": _runtime()}) + "\n").encode("utf-8"))
for _, arr in outs:
    sys.stdout.buffer.write(np.ascontiguousarray(arr, dtype=np.float32).tobytes())
if model_blob:
    sys.stdout.buffer.write(model_blob)
"#;

/// Applies an ALREADY FITTED model. It loads the artifact and predicts — it never fits, which
/// is the whole point: a refit on different data is a different model.
const ML_APPLY_RUNNER: &str = r#"
import sys, json
import numpy as np

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(2)

header = json.loads(sys.stdin.buffer.readline().decode("utf-8"))
d = header["d"]; n_apply = header["n_apply"]; model_len = header["model_len"]
want = header.get("features") or []

blob = sys.stdin.buffer.read(model_len)
if len(blob) != model_len:
    fail("truncated model stream")
raw = sys.stdin.buffer.read(4 * n_apply * d)
if len(raw) != 4 * n_apply * d:
    fail("truncated input stream")
A = np.frombuffer(raw, dtype=np.float32, count=n_apply * d).reshape(n_apply, d).astype(np.float64)

try:
    import io as _io, joblib
    import sklearn  # noqa: F401
except ImportError:
    fail('scikit-learn and joblib are needed to apply a saved model - run: "%s" -m pip install scikit-learn joblib' % sys.executable)
try:
    bundle = joblib.load(_io.BytesIO(blob))
except Exception as e:
    import sklearn as _sk
    fail("could not load the saved model (this project's scikit-learn is " + _sk.__version__ + "): " + str(e))

have = bundle.get("features") or []
# The ordering contract, checked inside the artifact itself. Feeding a model trained on
# [GR, RHOB, NPHI] a matrix ordered [GR, NPHI, RHOB] produces confident nonsense that nothing
# downstream can catch, so it must be impossible rather than unlikely.
if want and have and list(want) != list(have):
    fail("this model was fitted on " + ", ".join(have) + " - refusing to apply it to " + ", ".join(want))
if have and len(have) != d:
    fail("this model expects " + str(len(have)) + " input curve(s), got " + str(d))

scaler = bundle.get("scaler")
model = bundle["model"]
task = bundle.get("task", "regression")

# The transform contract, checked and applied INSIDE the artifact - the same discipline as the
# feature order above, for the same reason. A model fitted on log10(RT) fed raw RT returns
# plausible, in-range, confidently wrong numbers: the scaler absorbs none of it and nothing
# downstream can catch it. So the transform comes from the MODEL, never from the caller, and a
# caller that states a different one is refused rather than quietly overridden.
tf = list(bundle.get("transforms") or [])
want_tf = list(header.get("feature_transforms") or [])
if want_tf and tf and want_tf != tf:
    fail("this model was fitted on " + ", ".join(t or "none" for t in tf)
         + " - refusing to apply it under " + ", ".join(t or "none" for t in want_tf))
if tf:
    if len(tf) != d:
        fail("this model carries " + str(len(tf)) + " transform(s) for " + str(d) + " input curve(s)")
    with np.errstate(divide="ignore", invalid="ignore"):
        for j, kind in enumerate(tf):
            if kind in ("", "none"):
                continue
            col = A[:, j]
            if kind == "log10":
                A[:, j] = np.where(col > 0, np.log10(np.where(col > 0, col, 1.0)), np.nan)
            elif kind == "ln":
                A[:, j] = np.where(col > 0, np.log(np.where(col > 0, col, 1.0)), np.nan)
            elif kind == "sqrt":
                A[:, j] = np.where(col >= 0, np.sqrt(np.where(col >= 0, col, 0.0)), np.nan)
            else:
                fail("this model carries an unknown feature transform '" + str(kind) + "'")

As = scaler.transform(A) if scaler is not None else A

outs = [("", model.predict(As).astype(np.float32))]
if task == "classification" and hasattr(model, "predict_proba"):
    outs.append(("_PROB", np.max(model.predict_proba(As), axis=1).astype(np.float32)))
if task == "regression" and hasattr(model, "kneighbors"):
    # The band is the whole reason a propagated curve can be audited, so a saved k-NN model that
    # could not write it would be the version of this feature that matters least - the wells it is
    # applied to are exactly the ones with no measured target to check against.
    ky = bundle.get("knn_y")
    if ky is None:
        fail("this saved k-NN model carries no fitted targets, so it cannot report the neighbour "
             "band or distance - refit and save it again with this build")
    outs.extend(knn_band(model, As, ky))

sys.stdout.buffer.write((json.dumps({"suffixes": [s for s, _ in outs],
                                     "metrics": {"n_apply": n_apply, "applied": True},
                                     "runtime": _runtime()}) + "\n").encode("utf-8"))
for _, arr in outs:
    sys.stdout.buffer.write(np.ascontiguousarray(arr, dtype=np.float32).tobytes())
"#;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MlRequest {
    /// "regression" | "classification" | "clustering" | "reduction"
    pub task: String,
    pub algorithm: String,
    #[serde(default)]
    pub params: serde_json::Map<String, serde_json::Value>,
    pub feature_curves: Vec<String>,
    #[serde(default)]
    pub target_curve: Option<String>,
    /// Optional flag curve: samples where the mask == 1.0 are excluded from training AND left
    /// MISSING (NaN) in the prediction — the same 0/1 convention as the module MASK (workflow.rs).
    #[serde(default)]
    pub mask_curve: Option<String>,
    #[serde(default)]
    pub train_well_ids: Vec<String>,
    pub apply_well_ids: Vec<String>,
    pub output_curve: String,
    /// Keep the fitted model under this name so it can be applied to other wells later, instead
    /// of dying with the subprocess. Supervised tasks only — clustering and reduction are fitted
    /// on the wells they are applied to by construction, so there is no separate model to reuse.
    #[serde(default)]
    pub save_model_as: Option<String>,
    #[serde(default)]
    pub model_note: Option<String>,
    /// Hold roughly this fraction of the pooled training SAMPLES back from the fit and score the
    /// model on them.
    ///
    /// A share of the data, held back as whole wells — see `split_blind_wells` for why those are
    /// two separate decisions and why the achieved share is reported beside the requested one.
    /// Supervised tasks only: clustering and reduction are fitted on the very wells they are
    /// applied to, so "held out" would not mean anything there. `None` keeps the old behaviour
    /// exactly, which is what lets every saved workflow and older IPC payload run unchanged.
    #[serde(default)]
    pub blind_fraction: Option<f64>,
    /// Seed for the draw. Fixed by default so the same request re-runs to the same split — a blind
    /// score that moves when nothing changed cannot be cited (`SB-MLA-008`).
    #[serde(default)]
    pub split_seed: Option<u64>,
    /// How the blind set is drawn: `"well"` (default) holds back whole wells; `"sample"` draws
    /// individual rows, stratified on the target.
    ///
    /// They answer different questions and neither is a better version of the other. **By well**
    /// asks "will this model work on the next well I drill?" — the only question a field study
    /// actually has, and the only split that cannot leak. **By sample** asks "has this model
    /// learned the relationship present in these wells?" — the conventional ML hold-out, exact in
    /// its percentage and balanced in its statistics, and optimistic on log data because
    /// consecutive depths are near-duplicates of each other.
    ///
    /// Defaults to `"well"`, which is what every older payload sends by omission.
    #[serde(default)]
    pub split_mode: Option<String>,
    /// Fit on a TRANSFORM of the target instead of the target itself — currently `"log10"`, or
    /// `None`/`"none"` for the raw quantity (SB-MLA-035).
    ///
    /// Permeability is the reason this exists: it spans orders of magnitude, so a least-squares fit
    /// in linear space is dominated by the few highest-permeability samples and an R² of 0.9 can
    /// coexist with an order-of-magnitude error through the whole reservoir-quality range. Fitting
    /// log10(k) is the standard practice, not an option to be clever with.
    ///
    /// What the requirement is actually about is what happens NEXT. A permeability predicted in
    /// log10 space is a DIFFERENT QUANTITY from a permeability in mD, and if it is written under the
    /// same mnemonic with the same unit then a reported mean of −0.4 reads as a permeability
    /// instead of as 0.398 mD in log units. It renders, it prints, it reaches a client deck, and the
    /// only reader who can catch it is one who already knows the transform was set. So the
    /// log-space prediction gets its own name and its own unit, the scores say which space they were
    /// computed in, and the back-transform is a separate declared curve rather than an invisible
    /// step.
    #[serde(default)]
    pub target_transform: Option<String>,
    /// Read every feature, target and mask curve from THIS log set's stored values (latest
    /// version per well) instead of whatever the current values happen to be. Curves the set
    /// never wrote fall back to normal resolution.
    ///
    /// Jauhar, 2026-08-05: *"each tools or modules should give user freedom to define input and
    /// output log set ... and their own curves"*. Without it a model trained today and one
    /// trained after the next porosity re-run are fitted on different rock with nothing in either
    /// artifact able to say so — which is exactly the provenance saving a model was for.
    #[serde(default)]
    pub input_set: Option<String>,
    /// Version the predicted curves into this log set. Defaults to `ML` — what was hardcoded
    /// before — so an older payload behaves identically.
    #[serde(default)]
    pub output_set: Option<String>,
    pub custody: crate::ancestry::RunCustody,
    /// Fit a separate model per pattern of AVAILABLE inputs, instead of one model over the rows
    /// where every input exists.
    ///
    /// A depth is normally used only where every selected curve has a value, so one curve logged
    /// over half the well deletes the other half of every other curve too — in training and in
    /// prediction. With this on, the half carrying four curves is predicted by a four-curve model
    /// and the half carrying three by a three-curve model, each fitted and scored on its own terms.
    ///
    /// Off by default: it changes what a run means. One model over one feature set is a simpler
    /// object to defend in a report, and a user who has not asked for two should not silently get
    /// two.
    #[serde(default)]
    pub coverage_segments: bool,
    /// Write the prediction at this vertical resolution: one value per `output_step`-thick interval,
    /// held across the interval, on the well's own depths.
    ///
    /// A model fitted against a target sampled every 0.5 m predicts at every INPUT depth, so it
    /// emits a value every 0.1524 m — a curve claiming three times the resolution anything it
    /// learned from ever had, and nothing downstream can tell. Set to the target's own sampling and
    /// the curve stops overstating itself.
    ///
    /// The frame does NOT change — only the values, held in blocks — because `computed_curves` are
    /// read back by exact depth match, so a curve written at its own coarser sampling would land on
    /// depths the well does not have and read back all-missing. Re-framing is `reframe.rs`'s job.
    ///
    /// `None` writes at the input frame, which is what every run did before this existed. Declared
    /// rather than inferred: a run that quietly coarsened its own output would be changing the
    /// answer on the user's behalf.
    #[serde(default)]
    pub output_step: Option<f64>,
    /// Confine BOTH the fit and the prediction to this depth window. Open by default, so every
    /// pre-existing payload keeps running over the whole well.
    #[serde(default)]
    pub interval: DepthWindow,
    /// What the feature space is normalised AGAINST, when `standardize` is on (`SB-MLA-033`).
    ///
    /// `None` / `"data"` is the data-derived basis every run used before this existed: mean and
    /// scale computed from the samples in hand. `"limits"` uses the fixed per-curve limits in
    /// [`MlRequest::norm_limits`], which belong to the analyst rather than to the current selection.
    ///
    /// **This is the add-a-well trap, and it is silent.** On a data-derived basis, adding one well
    /// to a model-build set recomputes every mean and every scale, which moves every cluster
    /// boundary and every distance threshold in the wells that were *already there* — a `DBSCAN`
    /// `eps` of 0.5 is 0.5 standard deviations of whatever happened to be selected. The old
    /// interpretation does not come back, nothing reports that anything changed, and both answers
    /// look equally reasonable. A basis fixed to limits the analyst chose is stable across wells, so
    /// the same rock lands in the same place whoever else is in the run.
    #[serde(default)]
    pub norm_basis: Option<String>,
    /// Fixed per-curve limits for `norm_basis = "limits"`. Matched to features BY NAME here and
    /// re-ordered into the resolved feature order before they are sent, so a caller can no more
    /// reorder a basis than it can reorder the features themselves.
    ///
    /// **Ships empty and is never filled in by the backend.** A limit is a statement about what
    /// range of a curve matters in this field, which is exactly the kind of number `SB-CORE-004`
    /// forbids inventing — a GR normalised 0–150 and one normalised 0–200 give different clusters,
    /// and both look right. A `"limits"` run whose features are not all covered is REFUSED.
    #[serde(default)]
    pub norm_limits: Vec<CurveLimit>,
    /// Per-input transforms applied before the fit, and baked into the saved model so an apply
    /// cannot use a different one. `#[serde(default)]`, so every older payload still runs.
    #[serde(default)]
    pub feature_transforms: Vec<CurveTransform>,
}

/// One curve's fixed normalisation range (`SB-MLA-033`).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CurveLimit {
    pub curve: String,
    pub low: f64,
    pub high: f64,
}

/// A per-input transform, applied before the model ever sees the column.
///
/// Resistivity and permeability span decades; a fit on the raw column is dominated by the few
/// largest values, and standardising a lognormal variable does not fix its skew — it only recentres
/// it. Both incumbents let an input be logged before a fit, and SandiBumi could not.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CurveTransform {
    pub curve: String,
    /// `none` | `log10` | `ln` | `sqrt`.
    pub transform: String,
}

/// The transforms this product knows, in the order a picker should offer them.
///
/// A deliberately short list. Each one is a transform a petrophysicist already applies by hand to
/// these curves; a general expression box here would be a second equation engine sitting where the
/// first one (`python_engine.rs`) already belongs, and a curve transformed by an arbitrary
/// expression could not be re-applied from the artifact with any confidence.
pub const FEATURE_TRANSFORMS: [&str; 4] = ["none", "log10", "ln", "sqrt"];

/// Resolves declared transforms against the resolved feature ORDER, or refuses.
///
/// Refuses rather than substitutes, for the reason the whole feature exists: a transform silently
/// dropped back to `none` produces a model fitted on a different column from the one the user
/// asked for, and every number it goes on to produce is in range and plausible.
pub(crate) fn resolve_feature_transforms(
    declared: &[CurveTransform],
    features: &[String],
) -> Result<Vec<String>, String> {
    let mut out = vec!["none".to_string(); features.len()];
    for d in declared {
        let kind = d.transform.trim().to_lowercase();
        let kind = if kind.is_empty() { "none".to_string() } else { kind };
        if !FEATURE_TRANSFORMS.contains(&kind.as_str()) {
            return Err(format!(
                "'{}' is not a transform this product knows for {}. Pick one of: {}",
                d.transform,
                d.curve,
                FEATURE_TRANSFORMS.join(", ")
            ));
        }
        // Named, then resolved to position — the `resolve_norm_basis` discipline. A caller that
        // supplies a curve this run is not using has made a mistake worth naming, not one to skip:
        // it usually means the feature list changed and the transform list did not.
        match features.iter().position(|f| f.eq_ignore_ascii_case(d.curve.trim())) {
            Some(i) => out[i] = kind,
            None => {
                return Err(format!(
                    "a transform was set for {}, which is not one of this run's input curves ({})",
                    d.curve,
                    features.join(", ")
                ))
            }
        }
    }
    Ok(out)
}

/// The declared normalisation bases. A string on the wire, an enum here, so an unrecognised value
/// is refused by name instead of falling through to whichever branch happens to be the `else`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum NormBasis {
    /// Mean and scale from the samples in hand — what every run did before `SB-MLA-033`.
    Data,
    /// Fixed limits, in resolved feature order: `(low, high)` per feature.
    Limits(Vec<(f64, f64)>),
}

/// Resolves the request's declared basis against its resolved feature order, or refuses.
///
/// Refuses rather than substitutes, in all three failure modes, because each of them has a
/// plausible-looking fallback that would silently change the answer: a missing limit could fall back
/// to the data-derived basis (which is the very thing the user asked to avoid), an inverted pair
/// could be swapped (making the transform negative-going without saying so), and a zero-width pair
/// could be nudged (dividing by a number nobody chose).
pub(crate) fn resolve_norm_basis(
    basis: Option<&str>,
    limits: &[CurveLimit],
    features: &[String],
) -> Result<NormBasis, String> {
    match basis.map(str::trim).unwrap_or("").to_lowercase().as_str() {
        "" | "data" => Ok(NormBasis::Data),
        "limits" => {
            let mut out = Vec::with_capacity(features.len());
            let mut missing: Vec<&str> = Vec::new();
            for f in features {
                match limits.iter().find(|l| l.curve.trim().eq_ignore_ascii_case(f)) {
                    Some(l) if l.low.is_finite() && l.high.is_finite() && l.high > l.low => {
                        out.push((l.low, l.high))
                    }
                    Some(l) => {
                        return Err(format!(
                            "the fixed limits for {f} are {} to {} - the high limit has to be above \
                             the low one, and neither can be blank. Fix that pair or switch the \
                             basis back to the data in hand",
                            l.low, l.high
                        ))
                    }
                    None => missing.push(f),
                }
            }
            if !missing.is_empty() {
                return Err(format!(
                    "a fixed normalisation basis needs a low and a high for EVERY input, and {} \
                     has none: {}. SandiBumi will not choose them - a curve normalised over one \
                     range and the same curve normalised over another give different answers and \
                     both look right",
                    if missing.len() == 1 { "this input" } else { "these inputs" },
                    missing.join(", ")
                ));
            }
            Ok(NormBasis::Limits(out))
        }
        other => Err(format!(
            "unknown normalisation basis '{other}' - use 'data' for the samples in hand, or \
             'limits' for fixed per-curve limits"
        )),
    }
}

/// Pulls a stored basis out of a model's `metrics_json`: `(kind, means, scales)`.
fn stored_basis(metrics_json: &str) -> Option<(String, Vec<f64>, Vec<f64>)> {
    let v: serde_json::Value = serde_json::from_str(metrics_json).ok()?;
    let nums = |k: &str| -> Option<Vec<f64>> {
        Some(v.get(k)?.as_array()?.iter().filter_map(serde_json::Value::as_f64).collect())
    };
    let kind = v.get("norm_basis").and_then(|k| k.as_str()).unwrap_or("data").to_string();
    Some((kind, nums("standardize_basis_mean")?, nums("standardize_basis_scale")?))
}

/// SB-MLA-033's reporting half — how far the feature space MOVED between the model a name already
/// pointed at and the one just fitted under a suffixed name.
///
/// A retrain on a changed well set is exactly the case the requirement names, and
/// `db::resolve_model_name` already detects it: the new model is stored as `PERM_RF_1` precisely
/// because `PERM_RF` is still there. That is the one moment a previous basis exists to compare
/// against, so it is where the comparison belongs.
///
/// The movement is quoted in **standard deviations of the OLD basis**, because that is the unit
/// every threshold carried over from the earlier model is expressed in — a DBSCAN `eps` of 0.5, a
/// cluster edge, a distance cutoff. Saying "the mean moved 4 API" would leave the reader to work out
/// whether that matters; saying it moved 0.42 of the spread the old model was reading in says it.
///
/// Silent when nothing moved, which is the honest outcome of a retrain on identical data — a note
/// that fires on every retrain is one people stop reading.
fn basis_shift_note(
    conn: &Connection,
    desired: &str,
    stored_name: &str,
    metrics: &serde_json::Value,
    features: &[String],
) -> Option<String> {
    // No collision means no earlier model of this name, so there is nothing this fit replaced and
    // nothing to have moved away from.
    if desired.trim().eq_ignore_ascii_case(stored_name) {
        return None;
    }
    let (prev_json, prev_feats): (String, String) = conn
        .query_row(
            "SELECT metrics_json, feature_curves FROM ml_models WHERE upper(name) = upper(?1) LIMIT 1",
            duckdb::params![desired.trim()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()?;
    let (old_kind, old_mean, old_scale) = stored_basis(&prev_json)?;
    let (new_kind, new_mean, new_scale) = stored_basis(&metrics.to_string())?;

    // A basis is a vector in feature order, so comparing across different feature lists would be
    // comparing GR's mean against RHOB's. Say so rather than lining them up by position.
    let prev_list: Vec<String> = serde_json::from_str(&prev_feats).unwrap_or_default();
    if prev_list.len() != features.len()
        || !prev_list.iter().zip(features).all(|(a, b)| a.eq_ignore_ascii_case(b))
    {
        return Some(format!(
            "'{}' was fitted on different inputs ({}), so its feature space and this one cannot be \
             compared - treat any threshold carried over from it as meaningless here",
            desired.trim(),
            prev_list.join(", ")
        ));
    }
    if old_kind != new_kind {
        return Some(format!(
            "the normalisation basis CHANGED between '{}' ({old_kind}) and this fit ({new_kind}). \
             Every threshold expressed in the old basis - a DBSCAN eps above all - is in different \
             units here, even where the numbers look comparable",
            desired.trim()
        ));
    }
    if old_kind == "limits" {
        // Fixed limits are the point of the feature: if they are the same, nothing moved, and if the
        // user changed them they changed them deliberately and the pair above already said so.
        return None;
    }
    if old_mean.len() != new_mean.len() || old_mean.len() != features.len() {
        return None;
    }

    // Largest mover, in old standard deviations for the centre and as a ratio for the spread.
    let mut worst: Option<(&str, f64, f64)> = None;
    for i in 0..features.len() {
        let os = old_scale.get(i).copied().unwrap_or(0.0);
        if !(os.is_finite() && os > 0.0) {
            continue;
        }
        let shift = ((new_mean[i] - old_mean[i]) / os).abs();
        let ratio = new_scale.get(i).copied().unwrap_or(os) / os;
        if worst.is_none_or(|(_, s, _)| shift > s) {
            worst = Some((features[i].as_str(), shift, ratio));
        }
    }
    let (curve, shift, ratio) = worst?;
    // Below this the two spaces are the same space to any practical reading, and a note about a
    // move of 0.001 standard deviations would train the user to ignore the ones that matter.
    if shift < 0.01 && (ratio - 1.0).abs() < 0.01 {
        return None;
    }
    Some(format!(
        "the feature space was RESCALED against '{}': the basis is derived from the wells in each \
         run, and this run's wells are not that run's. {curve} moved most - its centre by {shift:.2} \
         standard deviations of the old basis, its spread to {:.0}% of what it was. A boundary or a \
         distance threshold read off the earlier model does NOT mean the same thing here, including \
         in the wells both runs share. Fixed limits would have held the basis still",
        desired.trim(),
        ratio * 100.0
    ))
}

/// Applying an already-fitted model. Deliberately NOT an `MlRequest`: there is no training
/// well, no algorithm and no parameter here — those are properties of the saved model, and
/// letting a caller restate them would invite them to differ.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MlApplyRequest {
    /// Read the model's feature curves from this log set (see [`MlRequest::input_set`]).
    #[serde(default)]
    pub input_set: Option<String>,
    /// Confine the prediction to this depth window. Open by default. NOT inherited from the model:
    /// the interval a model was FITTED over is a statement about where it learned, and the interval
    /// it is being applied to is a separate decision the user makes per distribution — propagating a
    /// model fitted in one formation into a different one is a choice, and usually a wrong one, but
    /// it is theirs to make and to see.
    #[serde(default)]
    pub interval: DepthWindow,
    /// Version the applied curves into this log set (default `ML`).
    #[serde(default)]
    pub output_set: Option<String>,
    pub custody: crate::ancestry::RunCustody,
    pub model_id: String,
    pub apply_well_ids: Vec<String>,
    pub output_curve: String,
    #[serde(default)]
    pub mask_curve: Option<String>,
}

/// The wells whose rows the model was FITTED on: those selected for training, less the ones that
/// gave no usable row and less the ones a whole-well blind split held back.
///
/// This is the one list every record of "who trained this model" reads - the role stamped on each
/// curve, the count beside it, the wells a saved model names, and the training inputs a curve's
/// ancestry cites. They used to read the SELECTION instead, so a well held blind was recorded as
/// training rock on its own curve and in every report that printed the curve's provenance, and a
/// selected well that carried none of the curves was cited as an input - which refused the write
/// of every well, after the fit, under a message that named a curve and no well.
fn fitted_wells(train: &[String], empty: &[String], blind: &[String]) -> Vec<String> {
    train.iter().filter(|id| !empty.contains(id) && !blind.contains(id)).cloned().collect()
}

/// What one well was to the model that wrote its curve. Four cases, and the third is the one a
/// reader most needs kept apart: a blind well's curve is a test of the model, not a product of it.
fn ml_well_role(well: &str, train: &[String], empty: &[String], blind: &[String]) -> &'static str {
    if !train.iter().any(|id| id == well) {
        "applied only - this well did not train the model, so its curve is an extrapolation from other wells"
    } else if empty.iter().any(|id| id == well) {
        "selected for training but contributed no usable rows - it did NOT train the model, so its curve is an extrapolation"
    } else if blind.iter().any(|id| id == well) {
        "held blind - this well was kept out of the fit to test the model, so its curve is an extrapolation from other wells and the blind score was measured on it"
    } else {
        "trained and applied - this well's own rock is part of what the model learned from"
    }
}

fn ml_fit_ancestry_inputs(
    req: &MlRequest,
    output_well: &str,
    features: &[String],
    fitted: &[String],
) -> Vec<(String, String, String)> {
    let mut inputs = Vec::new();
    let mut push = |well_id: &str, argument: String, curve: &str| {
        let item = (well_id.to_string(), argument, curve.to_string());
        if !inputs.contains(&item) {
            inputs.push(item);
        }
    };
    for feature in features {
        push(output_well, format!("apply feature {feature}"), feature);
    }
    if let Some(mask) = req
        .mask_curve
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        push(output_well, "apply mask".into(), mask);
    }
    for well_id in fitted {
        for feature in features {
            push(well_id, format!("training feature {feature}"), feature);
        }
        if let Some(target) = req
            .target_curve
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            push(well_id, "training target".into(), target);
        }
        if let Some(mask) = req
            .mask_curve
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            push(well_id, "training mask".into(), mask);
        }
    }
    inputs
}

fn ml_request_parameters<T: Serialize>(request: &T) -> Result<serde_json::Value, String> {
    let mut value = serde_json::to_value(request)
        .map_err(|error| format!("cannot record ML request: {error}"))?;
    if let Some(object) = value.as_object_mut() {
        object.remove("custody");
    }
    Ok(value)
}

fn ml_zone_scope(
    interval: DepthWindow,
    custody: &crate::ancestry::RunCustody,
) -> crate::ancestry::AncestryZoneScope {
    match (interval.top, interval.base) {
        (Some(a), Some(b)) if a.is_finite() && b.is_finite() && a != b => {
            let (top, base) = if a < b {
                (a as f32, b as f32)
            } else {
                (b as f32, a as f32)
            };
            crate::ancestry::AncestryZoneScope::Defined(vec![crate::ancestry::AncestryZone {
                name: "ML run interval".into(),
                top,
                base,
                source: custody.source_note.clone(),
            }])
        }
        _ => crate::ancestry::AncestryZoneScope::WholeWell,
    }
}

#[derive(Debug, Serialize)]
pub struct MlWellResult {
    pub well_id: String,
    /// Samples that actually got a prediction (rows where every input curve was present).
    pub rows_predicted: usize,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct MlResult {
    /// Curve names written (base name + per-output suffix, e.g. FACIES_ML, FACIES_ML_PROB).
    pub outputs: Vec<String>,
    pub metrics: serde_json::Value,
    pub wells: Vec<MlWellResult>,
    /// Advisories that qualify a successful run — e.g. training wells that contributed no usable
    /// samples, so a 20-well selection was really fit on 3. Empty on a fully clean run.
    pub notes: Vec<String>,
    /// Set when the fit was kept as a reusable artifact (`save_model_as`).
    pub model_id: Option<String>,
    /// The name it was actually stored under — an existing name is auto-suffixed rather than
    /// overwritten, so this can differ from what was asked for.
    pub model_name: Option<String>,
    /// Which wells were fitted on and which were held blind. `None` when no split was asked for.
    pub split: Option<SplitReport>,
    /// The picture of the blind score of a regression. `None` when nothing was held blind, for a
    /// classifier (whose picture is the confusion matrix), and for a run fitted in segments.
    pub blind_plot: Option<BlindPlot>,
    pub error: Option<String>,
}

/// What the pane draws of a blind score: predicted against measured, the error histogram and the
/// score of each well.
///
/// **It is sent to the screen and stored nowhere.** `MlRun` takes it out of the runner's metrics
/// where they are parsed, because the metrics go into the model record and into the record of every
/// curve the run writes, and two thousand points repeated in each is the run-record growth this
/// project has already paid for once.
///
/// The crossplot rows are a SAMPLE (`sampled` of `total`); the histogram and the per-well scores
/// are over every blind row, so they agree with `r2_blind` and `rmse_blind`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlindPlot {
    pub actual: Vec<Option<f64>>,
    pub pred: Vec<Option<f64>>,
    /// The runner's well index per sampled row. Replaced by `well` before it is sent.
    #[serde(default, skip_serializing)]
    group: Vec<usize>,
    /// The well id of each sampled row, aligned with `actual` and `pred`.
    #[serde(default)]
    pub well: Vec<String>,
    pub sampled: usize,
    pub total: usize,
    pub hist: BlindHist,
    pub wells: Vec<BlindWellScore>,
}

/// Predicted minus measured, in equal bins from `lo` to `hi`. A row beyond the axis is counted in
/// `outside` and is in no bin; `below` and `above` say which end it fell off, for the sample box.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlindHist {
    pub lo: f64,
    pub hi: f64,
    pub counts: Vec<u64>,
    pub outside: u64,
    #[serde(default)]
    pub below: u64,
    #[serde(default)]
    pub above: u64,
}

/// One well's share of the blind score. `r2` is `None` where the well's measured values do not
/// vary. `bias` is the mean of predicted minus measured.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlindWellScore {
    #[serde(default, skip_serializing)]
    group: usize,
    #[serde(default)]
    pub well: String,
    pub n: usize,
    pub r2: Option<f64>,
    pub rmse: f64,
    pub bias: f64,
}

/// Names each row and each well of the runner's picture by well id. An index the caller's list
/// does not cover is a bug and not a well, so it is shown as unknown and never indexed silently.
fn blind_plot_for(raw: Option<serde_json::Value>, train_well_ids: &[String]) -> Option<BlindPlot> {
    let mut p: BlindPlot = serde_json::from_value(raw?).ok()?;
    let id = |g: usize| train_well_ids.get(g).cloned().unwrap_or_else(|| "?".to_string());
    p.well = p.group.iter().map(|&g| id(g)).collect();
    for w in &mut p.wells {
        w.well = id(w.group);
    }
    Some(p)
}

/// The split as it was actually performed, not as it was requested.
///
/// The requested fraction is kept beside the ACHIEVED one on purpose, and both row counts beside
/// both. The fraction asks for a share of the DATA, but the thing held back is a whole well (see
/// `split_blind_wells`), and whole wells are lumpy: five wells cannot usually be divided into
/// exactly 30% of their pooled samples. Reporting only the request would make the blind score a
/// claim about an unstated amount of rock. Well NAMES, because the next question after a blind
/// score is always "which ones?".
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SplitReport {
    /// In `sample` mode both lists are empty — every well contributes to both sides, so naming
    /// them would say nothing. The row counts carry the whole answer there.
    pub fit_wells: Vec<String>,
    pub blind_wells: Vec<String>,
    /// Usable training rows on each side — what the fraction is really a fraction of.
    pub fit_rows: usize,
    pub blind_rows: usize,
    pub requested_fraction: f64,
    /// `blind_rows / (fit_rows + blind_rows)`. What the user actually got.
    pub achieved_fraction: f64,
    pub seed: u64,
    /// `"well"` or `"sample"` — see [`MlRequest::split_mode`]. Recorded because the two are
    /// different claims and a score quoted without it cannot be read.
    pub mode: String,
    /// How many wells contributed rows. Present in both modes: in `sample` mode it is the answer
    /// to "how much rock is this really?", which the well lists no longer give.
    pub wells_pooled: usize,
}

/// The depth window a run is confined to.
///
/// Jauhar, 2026-08-07: *"it should be tops bounded as well by user"*. A model fitted over a whole
/// well learns one relation for every formation it passed through, and a shale-prone deltaic sand
/// and the carbonate below it do not share a porosity-permeability transform. Confining the fit to
/// the interval the interpreter actually means is the difference between a model and an average.
///
/// **Each side is independent, and an open side is open.** That is the same convention
/// `TopInterval` already follows in the frontend — the last top in a well runs to TD, which is
/// expressed as no base rather than as a guessed one. Treating a missing base as "no window" would
/// silently widen the run back to the whole well.
///
/// Applied like the run MASK, and for the same reason: a sample outside the window is not sent to
/// python, so the scatter-back leaves it NaN. A depth outside the interval was not interpreted, and
/// an empty sample says exactly that.
#[derive(Debug, Clone, Copy, Default, Deserialize, serde::Serialize)]
pub struct DepthWindow {
    #[serde(default)]
    pub top: Option<f64>,
    #[serde(default)]
    pub base: Option<f64>,
}

impl DepthWindow {
    /// True when this window constrains nothing — used to keep the notes quiet on an ordinary run.
    pub fn is_open(&self) -> bool {
        self.top.is_none() && self.base.is_none()
    }

    /// Inclusive at the top, EXCLUSIVE at the base — so two abutting intervals cannot both claim
    /// the sample sitting exactly on their shared marker, which would double-count it in any run
    /// that swept a well zone by zone.
    pub fn contains(&self, d: f32) -> bool {
        let d = d as f64;
        if !d.is_finite() {
            return false;
        }
        self.top.map_or(true, |t| d >= t) && self.base.map_or(true, |b| d < b)
    }

    /// How the window reads in a note, for a run that has to say what it was confined to.
    pub fn describe(&self) -> String {
        match (self.top, self.base) {
            (Some(t), Some(b)) => format!("{t} to {b}"),
            (Some(t), None) => format!("{t} to TD"),
            (None, Some(b)) => format!("the top of the log to {b}"),
            (None, None) => "the whole well".to_string(),
        }
    }
}

fn fail(msg: &str) -> MlResult {
    MlResult {
        outputs: vec![],
        metrics: serde_json::Value::Null,
        wells: vec![],
        notes: vec![],
        split: None,
        blind_plot: None,
        model_id: None,
        model_name: None,
        error: Some(msg.to_string()),
    }
}

/// Pools labelled training rows across the training wells and reports which wells contributed
/// ZERO usable samples — unreadable, missing the target or an input curve (`fetch_curve_frame`
/// returns an all-NaN column for a curve the well lacks, so a wrong target mnemonic lands here
/// rather than as an error), or fully masked. That list is the honesty signal the caller
/// surfaces, so a 20-well selection cannot silently be fit on 3.
/// Choose which wells are held blind, deterministically from `seed`, so that the rows they carry
/// land as near as possible to `fraction` of the pooled training rows. `counts[i]` is the number
/// of usable samples well `i` contributed.
///
/// **The fraction is a share of the DATA; the thing held back is a whole WELL.** Those are two
/// different statements and both are deliberate.
///
/// A share of the data, because that is what the user is deciding — "hold 30% of what these five
/// wells gave me" (Jauhar, 2026-08-07: *"not 30% of wells, but from 30% of total data those 5
/// wells gave"*). Counting wells instead would make the same 30% mean 6% of the rock when the two
/// wells drawn happen to be short re-entries, and 55% when they are the deep ones — a blind score
/// whose meaning moves with the draw.
///
/// A whole well, because splitting pooled SAMPLES 70/30 puts consecutive depths from one well on
/// both sides of the line. At a 0.1524 m sampling the row above and the row below are all but the
/// same rock, so the model is scored on what it already saw a few centimetres away and the blind
/// score is optimistic by construction — the same failure `SB-MLA-028` closed in the leaderboard.
///
/// So the fraction is a TARGET rather than a count. Walk the wells in seeded-shuffled order and
/// take one whenever taking it moves the running row total CLOSER to the target; the whole list is
/// scanned rather than stopped at the first well that overshoots, so one big well early does not
/// force the split — a smaller one later can still fill the gap. Whole wells are lumpy and the
/// target is often unreachable; the caller reports what was achieved beside what was asked
/// (`SplitReport::achieved_fraction`), because a miss the user cannot see is a blind score about
/// an unstated amount of rock.
///
/// At least one well stays on each side whenever there are two to divide: a request for a blind
/// test that silently produces no blind well is the kind of clean-looking nothing `SB-CORE-002`
/// exists to forbid.
fn split_blind_wells(counts: &[usize], fraction: f64, seed: u64) -> Vec<usize> {
    let n = counts.len();
    let total: usize = counts.iter().sum();
    if n < 2 || total == 0 || !(fraction > 0.0) {
        return Vec::new();
    }
    let target = (total as f64) * fraction.min(1.0);
    let mut next = splitmix(seed);
    let mut order: Vec<usize> = (0..n).collect();
    for i in (1..n).rev() {
        let j = (next() % (i as u64 + 1)) as usize;
        order.swap(i, j);
    }
    let mut blind: Vec<usize> = Vec::new();
    let mut acc = 0f64;
    for &i in &order {
        let c = counts[i] as f64;
        if (acc + c - target).abs() < (acc - target).abs() {
            blind.push(i);
            acc += c;
        }
    }
    // Both guards restore the ONE well per side floor the doc comment promises. Empty happens when
    // every well overshoots on its own (one well holds more than twice the target); full happens at
    // a fraction near 1. In each case the shuffled order decides, so the result stays seeded.
    if blind.is_empty() {
        // The well that lands nearest on its own — not simply the first, which on a lopsided field
        // can be the one well that overshoots worst.
        let pick = *order
            .iter()
            .min_by(|&&a, &&b| {
                let da = (counts[a] as f64 - target).abs();
                let db = (counts[b] as f64 - target).abs();
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            })
            .unwrap();
        blind.push(pick);
    } else if blind.len() == n {
        // Give back whichever well leaves the remainder nearest the target.
        let drop_at = (0..blind.len())
            .min_by(|&a, &b| {
                let da = (acc - counts[blind[a]] as f64 - target).abs();
                let db = (acc - counts[blind[b]] as f64 - target).abs();
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            })
            .unwrap();
        blind.remove(drop_at);
    }
    blind.sort_unstable();
    blind
}

/// SplitMix64 — the one seeded generator in this repo (`facies.rs`, `split_blind_wells`).
/// Reproducible across platforms in a way a hash-map iteration order is not.
fn splitmix(seed: u64) -> impl FnMut() -> u64 {
    let mut s = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    move || {
        s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = s;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// Draw `fraction` of the ROWS at random as the blind set, STRATIFIED so the draw carries the same
/// distribution as the whole (Jauhar, 2026-08-07: *"random sample 3000 data from there with
/// similar statistic taken to be tested as blind"*).
///
/// Returns a 0/1 mask, one entry per training row.
///
/// **Stratified, not plain random, because "similar statistic" is the requirement.** A flat 30%
/// draw over 10 000 rows has no obligation to be representative: a thin coal of forty samples can
/// land wholly on one side, and a classifier's rarest facies can miss the blind set entirely — at
/// which point the blind accuracy is an average over the classes that happened to be drawn.
/// Drawing 30% WITHIN each stratum forces both sides to carry the same mix. `strata` is the class
/// for a classifier and a decile of the target for a regressor; either way the split is balanced on
/// the quantity being predicted, which is the one that decides the score.
///
/// Each stratum contributes `round(fraction * size)`, then the remainder is corrected against the
/// exact target so the total lands on the requested count rather than accumulating rounding error
/// across ten strata. Every stratum with two or more rows keeps at least one on each side; a
/// stratum of one cannot be divided and goes to the fit, because a blind class the model was never
/// shown scores zero for a reason that is not the model's.
///
/// **This split leaks and the caller says so.** Consecutive depths at a 0.1524 m sampling are all
/// but the same rock, so a row drawn blind usually has its neighbour in the fit set and the score
/// is optimistic. That is a property of the method, not a defect in it — the well-grouped
/// cross-validation score is reported beside it precisely so the two can be compared.
fn split_blind_samples(strata: &[i64], fraction: f64, seed: u64) -> Vec<f32> {
    let n = strata.len();
    let mut mask = vec![0f32; n];
    if n < 2 || !(fraction > 0.0) {
        return mask;
    }
    let f = fraction.min(1.0);
    let want_total = ((n as f64) * f).round() as usize;
    let want_total = want_total.clamp(1, n - 1);

    // Rows grouped by stratum, in first-seen order so the result does not depend on hash ordering.
    let mut order: Vec<i64> = Vec::new();
    let mut buckets: std::collections::HashMap<i64, Vec<usize>> = std::collections::HashMap::new();
    for (i, s) in strata.iter().enumerate() {
        buckets.entry(*s).or_insert_with(|| {
            order.push(*s);
            Vec::new()
        });
        buckets.get_mut(s).unwrap().push(i);
    }

    let mut next = splitmix(seed);
    let mut taken = 0usize;
    for s in &order {
        let rows = buckets.get_mut(s).unwrap();
        let m = rows.len();
        if m < 2 {
            continue; // cannot divide a stratum of one; it stays in the fit set.
        }
        let want = (((m as f64) * f).round() as usize).clamp(1, m - 1);
        for i in (1..m).rev() {
            let j = (next() % (i as u64 + 1)) as usize;
            rows.swap(i, j);
        }
        for &r in rows.iter().take(want) {
            mask[r] = 1.0;
            taken += 1;
        }
    }

    // Correct the total. Per-stratum rounding drifts (ten strata of 55 rows at 30% round to 17
    // each, 170 against a target of 165), and a user who asked for 3000 of 10000 should get 3000.
    // Corrections are drawn from the shuffled rows so they stay seeded and stay spread across
    // strata rather than all coming out of the first one.
    let mut adjust = |want_more: bool, count: usize| {
        let mut left = count;
        for s in &order {
            if left == 0 {
                break;
            }
            let rows = &buckets[s];
            let held: usize = rows.iter().filter(|&&r| mask[r] > 0.5).count();
            for &r in rows.iter() {
                if left == 0 {
                    break;
                }
                let is_blind = mask[r] > 0.5;
                // Never empty a side of a stratum that had two rows to divide.
                if want_more && !is_blind && held + 1 < rows.len() {
                    mask[r] = 1.0;
                    left -= 1;
                } else if !want_more && is_blind && held > 1 {
                    mask[r] = 0.0;
                    left -= 1;
                }
            }
        }
    };
    if taken < want_total {
        adjust(true, want_total - taken);
    } else if taken > want_total {
        adjust(false, taken - want_total);
    }

    // The same floor the well split holds: a blind test that silently produces no blind row, or
    // leaves nothing to fit on, is the clean-looking nothing SB-CORE-002 forbids.
    let held: usize = mask.iter().filter(|v| **v > 0.5).count();
    if held == 0 {
        mask[0] = 1.0;
    } else if held == n {
        mask[0] = 0.0;
    }
    mask
}

/// The strata `split_blind_samples` balances on: the class itself for a classifier, a decile of the
/// target for a regressor.
///
/// Deciles rather than raw values because a continuous target has as many strata as rows otherwise,
/// and every stratum of one would fall through the `m < 2` guard and land in the fit set. Ten is
/// the conventional choice and is enough to hold the shape of a distribution without making the
/// strata too thin to divide.
fn strata_for(y: &[f32], classification: bool) -> Vec<i64> {
    if classification {
        return y.iter().map(|v| if v.is_finite() { *v as i64 } else { i64::MIN }).collect();
    }
    let mut sorted: Vec<f32> = y.iter().copied().filter(|v| v.is_finite()).collect();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    if sorted.is_empty() {
        return vec![0; y.len()];
    }
    let cuts: Vec<f32> = (1..10).map(|k| crate::distribution::percentile(&sorted, k as f32 * 10.0)).collect();
    y.iter()
        .map(|v| {
            if !v.is_finite() {
                return i64::MIN;
            }
            cuts.iter().filter(|c| *v > **c).count() as i64
        })
        .collect()
}

/// SB-MLA-002 + SB-MLA-004 — what ONE training well contributed, and what it was read from.
///
/// `trained_on` answers "which wells". This answers "which rock", which is the question a re-run has
/// to match and the one a well list cannot reach: the same well at a later log-set version is
/// different rows under the same name.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TrainWellRecord {
    pub well_id: String,
    pub well: String,
    /// Rows that reached X/y.
    pub rows: usize,
    /// Rows the run mask removed (SB-MLA-004). The mask decides which rows trained the model, so
    /// under SB-MLA-003 it is part of the model's identity — and it is the parameter most likely to
    /// differ between an analyst's run and a reviewer's re-run, because a bad-hole flag is itself a
    /// computed curve somebody else owns.
    pub masked: usize,
    /// Rows dropped for a missing target or input, which the mask had nothing to do with. Recorded
    /// SEPARATELY because the two call for opposite fixes — widen the mask, or go and find the
    /// missing curve — and a single "rows not used" number reads as the mask's doing.
    pub incomplete: usize,
    /// SB-MLA-002. The log set this well's frame was read from. `None` means the CURRENT store,
    /// which is a different and weaker provenance: the values can move under the model without
    /// anything changing name or version.
    pub set_name: Option<String>,
    pub set_id: Option<String>,
    pub set_version: Option<i64>,
}

/// SB-MLA-004 — the whole training record: the run-level mask, and the per-well roster.
///
/// The mask is wrapped around the roster rather than repeated on each well because it is one
/// decision applied to the whole run, and a field copied onto ninety rows is ninety chances for a
/// reader to find two of them disagreeing.
///
/// **`mask_curve: None` is a positive statement, not a blank.** The requirement asks for the mask
/// "or its explicit absence", and the distinction it is reaching for is real: no mask at all, versus
/// a mask that was applied and flagged nothing. The second reads as `Some(name)` with every `masked`
/// at zero — and an all-zero bad-hole flag across a field is usually a sign the flag was never
/// computed, which is worth noticing rather than reading as clean hole.
///
/// The shape is versionless on purpose: `training_json` is written by this build and has never
/// shipped in another, so there is no earlier form to tolerate. A model saved before the column
/// existed has NULL, which every reader already treats as "not recorded".
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TrainingRecord {
    /// The run mask, by curve name, uppercased as the run applied it. `None` = no mask was used.
    pub mask_curve: Option<String>,
    /// One entry per well that actually contributed rows. A well that gave nothing is not part of
    /// the training rock, and listing it would make this record disagree with SB-MLA-003's
    /// fingerprint about what the model was fitted on.
    pub wells: Vec<TrainWellRecord>,
}

/// SB-MLA-005 — every recorded runtime component that differs from the one about to load the model.
///
/// Named component by component rather than as "the runtime differs", because the responses are not
/// the same: a numpy step is usually nothing, a **joblib** step is the one that unpickles the blob,
/// and a scikit-learn step can change an estimator's arithmetic without changing its name.
///
/// Three recorded states, and the difference between two of them is the whole point (see
/// `ML_RUNTIME_PY`). A recorded VERSION that has changed or gone is the ordinary case. A recorded
/// **null** — probed at fit time, not installed — that is now present is reported too, because for
/// `xgboost` that means the fit used a substituted scikit-learn estimator and this machine would not.
/// A key MISSING from the record is silent: the model predates the probe knowing about that
/// component, and inventing a mismatch out of that would cry wolf on every older model.
fn runtime_drift(recorded: Option<&str>, current: &serde_json::Value) -> Vec<String> {
    let Some(rec) = recorded.and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok()) else {
        return Vec::new();
    };
    let (Some(rec), Some(cur)) = (rec.as_object(), current.as_object()) else {
        return Vec::new();
    };
    // A key absent from `current` is treated as "this probe did not ask", so it cannot manufacture a
    // step; only a key the CURRENT probe answered null for is read as "not installed".
    let mut diffs: Vec<String> = Vec::new();
    for (name, was) in rec {
        let Some(now) = cur.get(name) else { continue };
        if now == was {
            continue;
        }
        let show = |v: &serde_json::Value| v.as_str().unwrap_or("not installed").to_string();
        diffs.push(format!("{name} {} -> {}", show(was), show(now)));
    }
    if diffs.is_empty() {
        return Vec::new();
    }
    diffs.sort();
    vec![format!(
        "this model was fitted under a different runtime ({}). The artifact is a pickle, so it is loadable only under a compatible set - it loaded here, but a prediction made under a changed library is not guaranteed to be the one the model was validated on",
        diffs.join(", ")
    )]
}

/// SB-MLA-005 — the runtime a model would be applied under, probed ONCE per session.
///
/// The requirement says the warning must come BEFORE the model is applied, and the apply run reports
/// its own runtime only once it has already predicted. So the interpreter is asked separately, at the
/// moment the user is looking at a list of models deciding which one to push across fifty wells.
///
/// Cached like `python_status`, because probing per row would spawn a subprocess per model in the
/// list. A package installed while the app runs DOES change the answer, so the Prerequisites
/// dialog's Check again clears it through [`forget_runtime`].
pub fn ml_runtime() -> serde_json::Value {
    RUNTIME
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(|| {
            let Some(python) = find_python() else { return serde_json::Value::Null;
            };
            // The SAME `_runtime()` the runners use — a second probe naming its components
            // differently would report a mismatch between `scikit-learn` and `sklearn` on one
            // machine, which is the failure mode this whole comparison exists to avoid.
            let script = format!("{ML_RUNTIME_PY}\nimport json, sys\nsys.stdout.write(json.dumps(_runtime()))\n");
            let mut cmd = Command::new(&python);
            cmd.args(["-c", &script]).stdout(Stdio::piped()).stderr(Stdio::null());
            hide_console(&mut cmd);
            cmd.output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| serde_json::from_slice(&o.stdout).ok())
                .unwrap_or(serde_json::Value::Null)
        })
        .clone()
}

static RUNTIME: std::sync::Mutex<Option<serde_json::Value>> = std::sync::Mutex::new(None);

/// Forget the runtime record so the next reader re-asks the interpreter. Returns whether one was
/// cached.
pub fn forget_runtime() -> bool {
    RUNTIME.lock().unwrap_or_else(|e| e.into_inner()).take().is_some()
}

/// The curve name one runner output lands under, and the back-transform companion where a transform
/// ran.
///
/// SB-MLA-035 lives here: under a transform the model's own output is `<base>_LOG10` and the
/// back-transform is `<base>`, never the other way round and never in place. Shared by the ordinary
/// path and the coverage-segmented one, because two spellings of this rule would let one path write
/// a log-space curve under the name the other reserves for millidarcies.
fn out_name_for(base: &str, suffix: &str, transform: &str) -> String {
    match (transform.is_empty(), suffix) {
        (false, "") => format!("{base}{LOG10_SUFFIX}"),
        (false, BACK_SUFFIX) => base.to_string(),
        // The textured curve is a texturing OF the model's own output, so under a transform it is
        // named after the log-space curve it was made from — `PERM_LOG10_SIM`, never `PERM_SIM`,
        // which would read as millidarcies and be out by orders of magnitude on a plot.
        (false, SIM_SUFFIX) => format!("{base}{LOG10_SUFFIX}{SIM_SUFFIX}"),
        // Same rule as the textured curve, and for the same reason: the band is the min and max of
        // the neighbours' target values IN THE SPACE THE MODEL FITTED, so under a transform it is
        // log-space and must be named beside the log-space curve. `PERM_MIN` sitting next to
        // `PERM_LOG10` would read as millidarcies and be out by orders of magnitude on a plot.
        // (Monotone transforms commute with min and max, so this is a naming question, not a
        // arithmetic one - log10 of the smallest value IS the smallest log10.)
        (false, BAND_MIN_SUFFIX | BAND_MAX_SUFFIX) => format!("{base}{LOG10_SUFFIX}{suffix}"),
        // `_DIST` is deliberately NOT in that list. It measures separation in the standardised
        // FEATURE space, which the target's transform does not touch, so it carries the plain base
        // name whether the target was transformed or not.
        _ => format!("{base}{suffix}"),
    }
}

/// The unit an output carries, or `None` where there is nothing true to say.
///
/// A blank stays blank: "we do not know this curve's unit" must never be written as though it were
/// "this curve is dimensionless". A class code and a probability have no unit at all, so they are
/// left out of the declaration entirely rather than declared empty.
fn unit_for_output(suffix: &str, transform: &str, target_unit: Option<&str>) -> Option<String> {
    let tu = target_unit.unwrap_or_default();
    // The textured curve is the model's own output with detail added, so it is in whatever space
    // that output is in — the same unit as the base curve, transformed or not. Leaving it undeclared
    // would export a curve in log space with no unit beside one that has millidarcies.
    // The band is in the target's own space — the smallest and largest MEASURED target value among
    // the neighbours — so it carries the target's unit. A band written without one would sit beside
    // a curve in millidarcies with nothing to say it is the same quantity, and an export would ship
    // three curves where only one declared what it was.
    let base_space =
        suffix.is_empty() || suffix == SIM_SUFFIX || suffix == BAND_MIN_SUFFIX || suffix == BAND_MAX_SUFFIX;
    let u = if base_space && !transform.is_empty() {
        transformed_unit(transform, Some(tu))
    } else if base_space || suffix == BACK_SUFFIX {
        tu.to_string()
    } else {
        return None;
    };
    (!u.is_empty()).then_some(u)
}

/// The unit of an output of a run that predicts CLASSES, or `None` for any other output.
///
/// A class code and the score beside it are numbers with no dimension, and are declared so with
/// the mark a module's class output carries (`-`). They used to be left out, on the argument that
/// a blank unit would be a claim. `-` is not a blank: it says "no dimension by design", which is
/// true, and without it the plot's read refuses the curve as a quantity it cannot name - so no
/// predicted class could colour a crossplot and no probability could be put in a histogram.
fn class_task_unit(task: &str, suffix: &str) -> Option<String> {
    (matches!(task, "classification" | "clustering") && (suffix.is_empty() || suffix == "_PROB"))
        .then(|| "-".to_string())
}

/// Adds the back-transform beside the model's own output where the target was transformed.
///
/// ONE definition for the fit, the fit in coverage segments and the saved model. The saved model
/// had none: it wrote the model's own output, a logarithm, under the plain name the fit gives to
/// the back-transform, so a permeability applied to an uncored well read 2 where the rock is
/// 100 mD, with no unit to say so. With no transform the outputs are returned as they came.
fn with_back_transform(mut outs: Vec<(String, Vec<f32>)>, transform: &str) -> Vec<(String, Vec<f32>)> {
    if !transform.is_empty() {
        if let Some((_, native)) = outs.iter().find(|(s, _)| s.is_empty()) {
            let back: Vec<f32> =
                native.iter().map(|v| if v.is_finite() { 10f32.powf(*v) } else { f32::NAN }).collect();
            outs.push((BACK_SUFFIX.to_string(), back));
        }
    }
    outs
}

/// The target transform a saved model was fitted under, as the fit recorded it: `""` for none.
fn model_target_transform(metrics_json: &str) -> String {
    serde_json::from_str::<serde_json::Value>(metrics_json)
        .ok()
        .and_then(|m| m.get("target_transform").and_then(|v| v.as_str()).map(|t| t.trim().to_lowercase()))
        .filter(|t| !t.is_empty() && t != "none")
        .unwrap_or_default()
}

/// Records what the curves a run wrote ARE, after the write: which hold class codes, which do
/// not, and the unit of each.
///
/// Every ML write goes through this - the fit, the fit in coverage segments and the saved model.
/// Until it did, no predicted class was declared a class (a re-frame averaged its codes, and a
/// smoothing was not refused), and the saved model declared no unit at all. `plain` is as much a
/// statement as `class`: a name written as a quantity loses a class declaration an earlier run
/// left on it. Metadata about a curve, so a failure costs the metadata and never the run.
fn declare_written(
    conn: &Connection,
    well_id: &str,
    source: &str,
    class: &[String],
    plain: &[String],
    units: &[(String, String)],
) -> Result<(), String> {
    crate::db::declare_class_curves(conn, well_id, class, source).map_err(|e| e.to_string())?;
    crate::db::clear_class_curves(conn, well_id, plain).map_err(|e| e.to_string())?;
    crate::db::declare_curve_units(conn, well_id, units).map_err(|e| e.to_string())
}

/// Whether an output carries CLASS CODES rather than a quantity.
///
/// A class code is a name written as a number, and the mean of facies 1 and facies 4 is 2.5, which
/// is not a facies — the same rule `frame::block` refuses an averaging statistic under (SB-MLA-055).
/// The distinction is by (task, suffix), not by inspecting the values: a well whose classes happen
/// to come out {0, 1} is indistinguishable from a probability by inspection, and guessing wrong in
/// that direction averages codes silently.
fn output_is_class(task: &str, suffix: &str) -> bool {
    match task {
        // The base curve is the predicted class; `_PROB` beside it is a confidence, which is a real
        // quantity and averages honestly.
        "classification" | "clustering" => suffix.is_empty(),
        // Regression predicts a quantity, and reduction's PC1… are continuous scores.
        _ => false,
    }
}

/// Hold one value per `step`-thick interval, across the interval, ON THE WELL'S OWN DEPTHS.
///
/// Jauhar, 2026-08-07: *"sampling rate, each log has different resolution … Result should adjust
/// their frequency to log target"*, then *"writing output at target sampling"*. A model fitted
/// against a target sampled every 0.5 m predicts at every input depth, so it emits a value every
/// 0.1524 m — a curve claiming three times the vertical resolution any of its training data had.
/// Nothing downstream can tell; it plots as a detailed log.
///
/// **The frame does not change, only the values.** This is `frame::block`'s discipline and it is not
/// a stylistic choice: `computed_curves` are read back by EXACT depth match, so a curve written at
/// its own coarser sampling would land on depths the well does not have and read back all-missing.
/// Re-framing is `reframe.rs`'s job precisely because it cannot be done here. The consequence for
/// the reader is that the curve needs `draw_style: "step"` in the layout, or the log view draws a
/// gradient between two block values that nothing ever measured — the run says so in its notes.
///
/// Blocks are anchored on an ABSOLUTE grid (`floor(depth / step)`), not on each well's first sample.
/// Anchoring per well would give two wells the same block THICKNESS at different block BOUNDARIES,
/// so a bed straddling a boundary in one well would sit mid-block in the next and the two would not
/// be comparable — the same trap `TargetSpec.align` exists for.
///
/// Returns the number of distinct blocks the well's live samples fell into.
fn block_to_step(depth: &[f32], values: &mut [f32], step: f64, class_curve: bool) -> usize {
    if !(step > 0.0) {
        return 0;
    }
    // The bin each sample belongs to, computed once. A closure over `values` would borrow it for as
    // long as it lives and block the write-back below.
    let bins: Vec<Option<i64>> = (0..values.len())
        .map(|i| {
            let d = depth.get(i).copied().unwrap_or(f32::NAN) as f64;
            (d.is_finite() && values[i].is_finite()).then(|| (d / step).floor() as i64)
        })
        .collect();
    let mut buckets: std::collections::BTreeMap<i64, Vec<f32>> = Default::default();
    for (i, k) in bins.iter().enumerate() {
        if let Some(k) = k {
            buckets.entry(*k).or_default().push(values[i]);
        }
    }
    let answer: std::collections::BTreeMap<i64, f32> = buckets
        .iter()
        .map(|(k, v)| {
            let a = if class_curve {
                // The block's commonest code, ties to the shallowest — `frame::block`'s MODE rule,
                // deliberately the same one, so "upscale a class curve" has a single definition.
                let mut best = (v[0], 0usize);
                for x in v {
                    let c = v.iter().filter(|y| (**y - *x).abs() < 1e-6).count();
                    if c > best.1 {
                        best = (*x, c);
                    }
                }
                best.0
            } else {
                // Arithmetic, and that is the right mean for a volume fraction. Under a log10
                // transform this runs in LOG space, which makes it the geometric mean of the
                // millidarcies — the standard permeability upscale, for free and by construction.
                (v.iter().map(|x| *x as f64).sum::<f64>() / v.len() as f64) as f32
            };
            (*k, a)
        })
        .collect();
    for (i, k) in bins.iter().enumerate() {
        if let Some(a) = k.and_then(|k| answer.get(&k)) {
            values[i] = *a;
        }
    }
    answer.len()
}

/// How rough a curve is: the mean absolute step between neighbouring live samples, divided by the
/// curve's own standard deviation.
///
/// Dividing by the spread is what makes two curves comparable — a permeability in millidarcies and a
/// density in g/cc have wildly different step sizes and the question is not how big the steps are but
/// how big they are RELATIVE to the range the curve covers. Gaps are skipped rather than bridged: a
/// step across a washout is not a measurement of anything.
///
/// Deliberately not an FFT. The question a petrophysicist is asking here is "does this log wiggle
/// like the log it is predicting", and the mean absolute difference answers it in a number that can
/// be explained, checked by hand, and computed on a curve with holes in it. A power spectrum needs a
/// regular grid, and these curves have gaps.
fn roughness(values: &[f32]) -> Option<f64> {
    let live: Vec<f64> = values.iter().filter(|v| v.is_finite()).map(|v| *v as f64).collect();
    if live.len() < 8 {
        return None;
    }
    let mean = live.iter().sum::<f64>() / live.len() as f64;
    let var = live.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / live.len() as f64;
    let sd = var.sqrt();
    if !(sd > 0.0) {
        return None;
    }
    // Steps taken only between samples that are BOTH live, so a gap contributes nothing rather than
    // one enormous jump that would read as high-frequency detail.
    let mut steps = 0usize;
    let mut total = 0f64;
    for w in values.windows(2) {
        if w[0].is_finite() && w[1].is_finite() {
            total += (w[1] - w[0]).abs() as f64;
            steps += 1;
        }
    }
    (steps >= 4).then(|| total / steps as f64 / sd)
}

/// What a predicted curve's vertical resolution is worth, measured against the target it learned
/// from.
///
/// Jauhar, 2026-08-07: *"rhob and dres with same sampling at 0.5 f can have different resolution or
/// curve/wave frequency, if we wanna predict rhob, predicted rhob log frequency should follow
/// original rhob as well"*. He is right, and it is the harder half of the sampling question: two
/// curves on one 0.5 ft frame can carry completely different vertical resolution, because a density
/// pad reads a few inches and a deep induction reads several feet.
///
/// **A prediction is always smoother than its target, and that is physics, not a bug.** The model
/// can only carry through the detail its INPUTS contain; asked to predict a sharp density from a
/// smooth resistivity, it returns the sharpness the resistivity had. So this reports the shortfall
/// rather than correcting it: restoring the missing detail means SYNTHESIZING it, which produces a
/// curve that looks better resolved without being better known, and that is a decision for the
/// interpreter to make explicitly rather than a default to inherit.
///
/// Returned as a ratio and a sentence. Below 1 the prediction is smoother than the measured log by
/// roughly that factor.
fn resolution_note(target_train: &[f32], predicted: &[f32], target_name: &str) -> Option<String> {
    let (rt, rp) = (roughness(target_train)?, roughness(predicted)?);
    if !(rt > 0.0) {
        return None;
    }
    let ratio = rp / rt;
    // A prediction within a quarter of its target's roughness is doing as well as this measure can
    // tell. Saying so on every run would train the eye to skip the line that matters.
    if ratio >= 0.75 {
        return None;
    }
    Some(format!(
        "vertical resolution: this prediction varies about {:.0}% as much between neighbouring samples as the measured {target_name} it learned from, so it is a SMOOTHER log than the one it is standing in for. That is the resolution its inputs carry, not a fault in the fit - a curve read over feet cannot produce detail measured over inches. Read thin beds off it with that in mind; nothing here has invented the missing detail, and nothing should without saying so",
        ratio * 100.0
    ))
}

/// Most feature subsets one run will fit models for.
///
/// A field where every well is missing a different curve can present a great many availability
/// patterns, and one fit per pattern is one subprocess per pattern. The cap keeps a pathological
/// delivery from turning a click into forty fits — and the depths it leaves unclaimed are REPORTED
/// rather than dropped quietly, because the whole point of this mode is that no depth goes missing
/// without saying so.
const MAX_COVERAGE_SEGMENTS: usize = 6;

/// Fewest training rows a segment will be fitted on. Below this the segment is skipped BY NAME —
/// a model fitted on forty rows over three curves is not a weaker answer, it is a different kind of
/// object, and quietly producing one under the same curve name as a well-fitted segment would make
/// the curve's own quality vary along its length with nothing recording where.
const MIN_SEGMENT_ROWS: usize = 30;

/// Which model predicts which depth, decided from the patterns of available inputs alone.
///
/// `avail` is one bitmask per depth, per well: bit *k* set means feature *k* has a value there.
/// Returns the candidate subsets largest-first, and per well per depth the index of the candidate
/// that depth belongs to — `None` where no kept candidate is a subset of what the depth carries.
///
/// Three decisions live here and nowhere else:
///
/// **Candidates are the patterns that OCCUR, never all 2^n subsets.** A four-curve run whose curves
/// are either all present or all absent is one model, not sixteen; enumerating subsets would fit
/// fifteen models for rock that does not exist.
///
/// **The cap rations by how much rock a pattern covers, NOT by how many curves it has.** These are
/// two different orderings and using one for both is the trap: the largest patterns are typically
/// the rarest — all-curves-present, plus a handful of near-complete oddities — so keeping the six
/// biggest would blank most of the well. It also makes the fallback below unreachable, because every
/// surviving candidate would then be at least as large as every cut one, and a subset of equal size
/// is the same set.
///
/// **A depth is claimed by the LARGEST candidate whose curves it carries.** Predicting a four-curve
/// depth with the three-curve model would throw away a log sitting right there. The containment test
/// (`c & a == c`) is what makes "carries" mean carries-at-least rather than carries-exactly — so a
/// depth whose own pattern lost the cap is still predicted by the biggest kept subset it can feed,
/// instead of going blank. Only a depth carrying no kept subset at all is left unclaimed.
///
/// Every tie is broken on the data (rows, then curve count, then the pattern itself), never on hash
/// order, which is what makes the same run twice produce the same segments.
fn coverage_plan(avail: &[&[u32]], max_segments: usize) -> (Vec<u32>, Vec<Vec<Option<usize>>>) {
    let mut pattern_rows: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
    for w in avail {
        for &a in w.iter() {
            if a != 0 {
                *pattern_rows.entry(a).or_insert(0) += 1;
            }
        }
    }
    // Which patterns survive the cap: the ones covering the most rock.
    let mut candidates: Vec<u32> = pattern_rows.keys().copied().collect();
    candidates.sort_by(|a, b| {
        pattern_rows[b].cmp(&pattern_rows[a]).then_with(|| b.count_ones().cmp(&a.count_ones())).then(a.cmp(b))
    });
    candidates.truncate(max_segments);
    // Which of the survivors claims a depth: the one using the most curves.
    candidates.sort_by(|a, b| {
        b.count_ones().cmp(&a.count_ones()).then_with(|| pattern_rows[b].cmp(&pattern_rows[a])).then(a.cmp(b))
    });

    let assigned: Vec<Vec<Option<usize>>> = avail
        .iter()
        .map(|w| {
            w.iter()
                .map(|&a| {
                    // First match wins and `candidates` is ordered largest-first, so this IS
                    // "the largest model whose inputs this depth carries".
                    (a != 0).then(|| candidates.iter().position(|&c| c & a == c)).flatten()
                })
                .collect()
        })
        .collect();
    (candidates, assigned)
}

/// A run segmented by which inputs are actually present at each depth.
///
/// The problem it solves, in Jauhar's words (2026-08-07): *"assume user have 4 curves, model should
/// still run even 1 curves only half depth coverage, (model only predict using 3 curves on the
/// other half depth coverage)"*. The ordinary path uses a depth only where EVERY input has a value,
/// so a curve logged over half the well deletes the other half of every other curve as well — in the
/// fit and in the prediction. On a field where each well is missing something different, the
/// intersection can be nearly empty while every individual curve looks well covered.
///
/// **The rule is: each depth is predicted by the largest model whose inputs it carries.** Candidate
/// subsets are the availability patterns that actually occur, largest first; a depth goes to the
/// first candidate it can satisfy. Candidates are the OBSERVED patterns rather than every subset of
/// the feature list, which would be 2^n and mostly hypothetical.
///
/// **A segment trains on every row carrying its subset, not only on rows matching its pattern
/// exactly.** The three-curve model should learn from the four-curve half too — those rows carry all
/// three of its inputs, and withholding them would fit it on less data than exists for no reason.
///
/// **Each segment keeps its own blind score and its own saved model.** They are different models on
/// different feature sets, and a single number over both would describe neither. That is also why
/// the segments are reported individually rather than summarised: the curve is one curve, and how
/// well it is known genuinely varies along its length.
fn run_ml_coverage(
    db: &Mutex<Connection>,
    req: &MlRequest,
    progress: Option<&crate::jobs::JobHandle>,
) -> MlResult {
    let features: Vec<String> =
        req.feature_curves.iter().map(|c| c.trim().to_uppercase()).filter(|c| !c.is_empty()).collect();
    if features.len() < 2 {
        return fail("coverage segmentation needs at least 2 input curves - with one curve there is no smaller model to fall back to");
    }
    if features.len() > 16 {
        return fail("coverage segmentation is limited to 16 input curves");
    }
    let base = req.output_curve.trim().to_uppercase();
    if base.is_empty() {
        return fail("output curve name is empty");
    }
    let Some(target) = req.target_curve.as_deref().map(|t| t.trim().to_uppercase()).filter(|t| !t.is_empty())
    else {
        return fail("supervised learning needs a target curve");
    };
    if req.train_well_ids.is_empty() {
        return fail("supervised learning needs at least one training well");
    }
    if req.apply_well_ids.is_empty() {
        return fail("select at least one well to apply to");
    }
    let python = match crate::installation::require_session_capability(crate::installation::CAPABILITY_ML_MODELS) {
        Ok(python) => python,
        Err(refusal) => return fail(&refusal),
    };
    let mask_curve =
        req.mask_curve.as_deref().map(|m| m.trim().to_uppercase()).filter(|m| !m.is_empty());
    let out_set = req
        .output_set
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_ML_SET)
        .to_string();

    // --- Which inputs each depth of each apply well actually carries -------------
    struct CovWell {
        well_id: String,
        depth: Vec<f32>,
        /// Bitmask of present features per depth; 0 where the row is masked or carries nothing.
        avail: Vec<u32>,
        /// Feature values per depth, in `features` order. NaN where absent.
        cols: Vec<Vec<f32>>,
        masked: usize,
        error: Option<String>,
    }
    let mut wells_data: Vec<CovWell> = Vec::new();
    {
        let conn = db.lock().unwrap();
        let mut fetch = features.clone();
        if let Some(mk) = &mask_curve {
            fetch.push(mk.clone());
        }
        for well_id in &req.apply_well_ids {
            match fetch_curve_frame_from_set(&conn, well_id, &fetch, req.input_set.as_deref(), None) {
                Ok((depth, cols)) => {
                    // A curve absent from this well entirely is an all-NaN column, NOT a reason to
                    // refuse the well — that is the whole point of this mode.
                    let fcols: Vec<Vec<f32>> = features
                        .iter()
                        .map(|f| cols.get(f).cloned().unwrap_or_else(|| vec![f32::NAN; depth.len()]))
                        .collect();
                    let mcol = mask_curve.as_ref().and_then(|mk| cols.get(mk));
                    let mut avail = vec![0u32; depth.len()];
                    let mut masked = 0usize;
                    for i in 0..depth.len() {
                        if mcol.is_some_and(|m| m[i] == 1.0) || !req.interval.contains(depth[i]) {
                            masked += 1;
                            continue;
                        }
                        let mut bits = 0u32;
                        for (k, c) in fcols.iter().enumerate() {
                            if c[i].is_finite() {
                                bits |= 1 << k;
                            }
                        }
                        avail[i] = bits;
                    }
                    wells_data.push(CovWell {
                        well_id: well_id.clone(),
                        depth,
                        avail,
                        cols: fcols,
                        masked,
                        error: None,
                    });
                }
                Err(e) => wells_data.push(CovWell {
                    well_id: well_id.clone(),
                    depth: vec![],
                    avail: vec![],
                    cols: vec![],
                    masked: 0,
                    error: Some(e.to_string()),
                }),
            }
        }
    }

    let avail_per_well: Vec<&[u32]> = wells_data.iter().map(|w| w.avail.as_slice()).collect();
    let (candidates, assigned) = coverage_plan(&avail_per_well, MAX_COVERAGE_SEGMENTS);
    if candidates.is_empty() {
        return fail("no apply row carries even one of the selected input curves");
    }

    let mut notes: Vec<String> = Vec::new();
    let mut segments: Vec<CoverageSegment> = Vec::new();
    // Per well, per output name, the accumulating curve. One curve, contributed to by several
    // models — which is the point, and why the write happens once at the end rather than per
    // segment (a per-segment write would DELETE the previous segment's rows for the same name).
    let mut acc: Vec<std::collections::BTreeMap<String, Vec<f32>>> =
        wells_data.iter().map(|_| Default::default()).collect();
    let mut predicted_rows: Vec<usize> = vec![0; wells_data.len()];
    let mut out_names_all: Vec<String> = Vec::new();
    let mut class_names: std::collections::BTreeSet<String> = Default::default();
    let mut units: Vec<(String, String)> = Vec::new();
    // Same rule as the ordinary path: a step that is not a thickness is dropped with a note rather
    // than failing a run that has already fitted every segment.
    let out_step: Option<f64> = match req.output_step {
        Some(s) if s.is_finite() && s > 0.0 => Some(s),
        Some(s) => {
            notes.push(format!(
                "an output resolution of {s} is not a thickness, so the curves are written at the input sampling instead"
            ));
            None
        }
        None => None,
    };
    let mut blocks_written = 0usize;
    let target_unit = {
        let conn = db.lock().unwrap();
        catalog_unit(&conn, &target)
    };

    let mut fitted_any: Vec<String> = Vec::new();
    for (ci, &cand) in candidates.iter().enumerate() {
        let sub: Vec<String> =
            features.iter().enumerate().filter(|(k, _)| cand & (1 << k) != 0).map(|(_, f)| f.clone()).collect();
        let sd = sub.len();
        let n_here: usize = assigned
            .iter()
            .map(|a| a.iter().filter(|v| **v == Some(ci)).count())
            .sum();
        if n_here == 0 {
            continue; // a pattern entirely absorbed by a larger one — not a segment, just a subset
        }
        if let Some(p) = progress {
            p.set_current(Some(format!("Fitting {} on {} curve(s)…", req.algorithm, sd)));
        }

        // Trains on every row carrying this subset, whatever else those rows carry.
        let (mut x_train, mut y_train, mut groups, seg_empty, roster) = {
            let conn = db.lock().unwrap();
            assemble_training(&conn, &req.train_well_ids, &sub, &target, mask_curve.as_ref(), req.input_set.as_deref(), req.interval)
        };
        let transform = req
            .target_transform
            .as_deref()
            .map(str::trim)
            .map(str::to_lowercase)
            .filter(|t| !t.is_empty() && t != "none")
            .unwrap_or_default();
        if !transform.is_empty() {
            if transform != "log10" {
                return fail(&format!("unknown target transform '{transform}' - use log10, or none"));
            }
            apply_target_transform(&transform, sd, &mut x_train, &mut y_train, &mut groups);
        }
        if req.task == "classification" {
            drop_fractional_class_rows(sd, &mut x_train, &mut y_train, &mut groups);
        }
        let n_train = y_train.len();
        if n_train < MIN_SEGMENT_ROWS {
            segments.push(CoverageSegment {
                features: sub,
                n_predicted: 0,
                n_train,
                blind: serde_json::Value::Null,
                model_name: None,
                skipped: Some(format!(
                    "only {n_train} training row(s) carry these curves - below {MIN_SEGMENT_ROWS} this segment is not fitted, and the {n_here} depth(s) it would have covered are left blank rather than predicted by a model nobody could defend"
                )),
            });
            continue;
        }

        // This segment's own blind split, over its own rows.
        let split_seed = req.split_seed.unwrap_or(crate::facies::SEED_DEFAULT as u64);
        let mut row_counts: std::collections::BTreeMap<usize, usize> = Default::default();
        for g in &groups {
            *row_counts.entry(*g as usize).or_insert(0) += 1;
        }
        let contributing: Vec<usize> = row_counts.keys().copied().collect();
        let counts: Vec<usize> = row_counts.values().copied().collect();
        let by_sample =
            req.split_mode.as_deref().map(str::trim).unwrap_or("well").eq_ignore_ascii_case("sample");
        let mut blind_mask: Vec<f32> = Vec::new();
        let mut seg_blind: Vec<String> = Vec::new();
        if let Some(f) = req.blind_fraction.filter(|f| *f > 0.0) {
            if by_sample {
                let strata = strata_for(&y_train, req.task == "classification");
                blind_mask = split_blind_samples(&strata, f, split_seed);
            } else {
                let pos = split_blind_wells(&counts, f, split_seed);
                let bg: Vec<usize> = pos.iter().map(|&i| contributing[i]).collect();
                blind_mask =
                    groups.iter().map(|g| if bg.contains(&(*g as usize)) { 1.0 } else { 0.0 }).collect();
                seg_blind = bg.iter().filter_map(|&g| req.train_well_ids.get(g).cloned()).collect();
            }
        }
        // The wells THIS segment's model was fitted on. A well trains the run if it trained any
        // segment, so the union is what a curve's ancestry cites.
        let seg_fitted = fitted_wells(&req.train_well_ids, &seg_empty, &seg_blind);
        for id in &seg_fitted {
            if !fitted_any.contains(id) {
                fitted_any.push(id.clone());
            }
        }

        // The apply matrix for the depths THIS segment owns.
        let mut x_apply: Vec<f32> = Vec::new();
        let mut idx_per_well: Vec<Vec<usize>> = Vec::with_capacity(wells_data.len());
        for (wi, w) in wells_data.iter().enumerate() {
            let mut idx = Vec::new();
            for i in 0..w.depth.len() {
                if assigned[wi][i] != Some(ci) {
                    continue;
                }
                for (k, c) in w.cols.iter().enumerate() {
                    if cand & (1 << k) != 0 {
                        x_apply.push(c[i]);
                    }
                }
                idx.push(i);
            }
            idx_per_well.push(idx);
        }
        let n_apply = x_apply.len() / sd.max(1);

        let save_name = req
            .save_model_as
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            // One model per segment, and the name says which — a saved artifact whose feature list
            // the user cannot see from its name is one they will apply to the wrong thing.
            .map(|s| format!("{s}_{sd}CURVE"));
        let save_features = save_name.as_ref().map(|_| sub.as_slice());

        // SB-MLA-033, resolved against THIS segment's features rather than the full list. Each
        // segment is a separate model over a different subset, so it takes the limits for the
        // curves it actually uses — a basis carrying a column the model never sees would put the
        // pairs out of step with the matrix.
        // Transforms are resolved against THIS segment's features too, and for the same reason the
        // basis is: a segment is a separate model over a different subset of curves.
        let run = match resolve_norm_basis(req.norm_basis.as_deref(), &req.norm_limits, &sub)
            .and_then(|norm| {
                // Filtered to this segment's own curves BEFORE resolving. A segment exists
                // precisely because some curves are absent from it, so a transform declared for one
                // it does not carry is not the caller's mistake here — unlike on the ordinary path,
                // where it means the feature list changed and the transform list did not.
                let sub_tf: Vec<CurveTransform> = req
                    .feature_transforms
                    .iter()
                    .filter(|t| sub.iter().any(|f| f.eq_ignore_ascii_case(t.curve.trim())))
                    .cloned()
                    .collect();
                let tf = resolve_feature_transforms(&sub_tf, &sub)?;
                exec_ml_full(
                    &python,
                    &req.task,
                    &req.algorithm,
                    &req.params,
                    sd,
                    &x_train,
                    Some(&y_train),
                    &x_apply,
                    n_apply,
                    &sub,
                    &tf,
                    save_features,
                    Some(&groups),
                    &blind_mask,
                    &norm,
                )
            }) {
            Ok(r) => r,
            Err(e) => {
                segments.push(CoverageSegment {
                    features: sub,
                    n_predicted: 0,
                    n_train,
                    blind: serde_json::Value::Null,
                    model_name: None,
                    skipped: Some(format!("this segment failed to fit: {e}")),
                });
                continue;
            }
        };
        // This segment's own split report, so `blind_record` describes the rows THIS model was
        // scored on rather than the run as a whole.
        let blind_rows = blind_mask.iter().filter(|v| **v > 0.5).count();
        let seg_split = req.blind_fraction.filter(|f| *f > 0.0 && blind_rows > 0).map(|f| SplitReport {
            mode: if by_sample { "sample".into() } else { "well".into() },
            requested_fraction: f,
            achieved_fraction: blind_rows as f64 / n_train.max(1) as f64,
            // Named per segment rather than listed: the well NAMES are the same list for every
            // segment, and repeating them once per model would say the segments differ in which
            // wells they used when they differ in which curves.
            fit_wells: vec![],
            blind_wells: vec![],
            fit_rows: n_train - blind_rows,
            blind_rows,
            seed: split_seed,
            wells_pooled: contributing.len(),
        });
        let blind = blind_record(&run.metrics, seg_split.as_ref(), &req.task);

        // Save this segment's model, with the log set and mask record every other path writes.
        let mut model_name = None;
        if let Some(name) = &save_name {
            let conn = db.lock().unwrap();
            let trained_on: Vec<String> = roster.iter().filter(|r| r.rows > 0 && seg_fitted.contains(&r.well_id)).map(|r| r.well.clone()).collect();
            let training_json = serde_json::to_string(&TrainingRecord {
                mask_curve: mask_curve.clone(),
                wells: roster.iter().filter(|r| r.rows > 0 && seg_fitted.contains(&r.well_id)).cloned().collect(),
            })
            .ok();
            let runtime_json = (!run.runtime.is_null()).then(|| run.runtime.to_string());
            let mut m = run.metrics.clone();
            if let Some(o) = m.as_object_mut() {
                o.insert("blind".into(), blind.clone());
            }
            match crate::db::insert_ml_model(
                &conn,
                &crate::db::NewMlModel {
                    name,
                    task: &req.task,
                    algorithm: &req.algorithm,
                    feature_curves: &sub,
                    target_curve: Some(&target),
                    params_json: &serde_json::to_string(&req.params).unwrap_or_default(),
                    metrics_json: &serde_json::to_string(&m).unwrap_or_default(),
                    trained_on: &trained_on,
                    // The rows the model was fitted on: with whole wells held blind, theirs are not.
                    n_train: if seg_blind.is_empty() { n_train } else { n_train - blind_rows },
                    standardize: req.params.get("standardize").and_then(|v| v.as_bool()).unwrap_or(true),
                    note: req.model_note.as_deref(),
                    data: &run.model_blob,
                    train_hash: Some(&training_fingerprint(&sub, sd, &x_train, &y_train, &groups)),
                    training_json: training_json.as_deref(),
                    runtime_json: runtime_json.as_deref(),
                    sklearn_version: (!run.sklearn.is_empty()).then_some(run.sklearn.as_str()),
                },
            ) {
                Ok((_, stored)) => model_name = Some(stored),
                Err(e) => notes.push(format!("the {sd}-curve segment's model was NOT saved: {e} - its curves are still written")),
            }
        }

        // SB-MLA-035, the same two curves the ordinary path writes: the model's own output in log
        // space and its back-transform in the target's unit, separately named so neither can be
        // read as the other.
        let seg_outs = with_back_transform(run.outs, &transform);

        // Scatter into the accumulating curves.
        let mut start = 0usize;
        for (wi, idx) in idx_per_well.iter().enumerate() {
            let m = idx.len();
            for (suffix, values) in &seg_outs {
                let name = out_name_for(&base, suffix, &transform);
                if !out_names_all.contains(&name) {
                    out_names_all.push(name.clone());
                    // Recorded HERE, where the suffix is still in hand. By the time the accumulated
                    // curves are blocked they are names only, and re-deriving "is this the class
                    // curve or the probability beside it" from a name would be guessing at exactly
                    // the point where guessing wrong averages class codes.
                    if output_is_class(&req.task, suffix) {
                        class_names.insert(name.clone());
                    }
                    // Only a regression predicts a quantity. A class code has no unit, and a blank
                    // declared for one would be a claim rather than an absence.
                    if req.task == "regression" {
                        if let Some(u) = unit_for_output(suffix, &transform, target_unit.as_deref()) {
                            units.push((name.clone(), u));
                        }
                    } else if let Some(u) = class_task_unit(&req.task, suffix) {
                        units.push((name.clone(), u));
                    }
                }
                let slot = acc[wi].entry(name).or_insert_with(|| vec![f32::NAN; wells_data[wi].depth.len()]);
                for (j, &i) in idx.iter().enumerate() {
                    slot[i] = values[start + j];
                }
            }
            predicted_rows[wi] += m;
            start += m;
        }
        segments.push(CoverageSegment {
            features: sub,
            n_predicted: n_here,
            n_train,
            blind,
            model_name,
            skipped: None,
        });
    }

    // --- Write once per well ------------------------------------------------------
    let unclaimed: usize = assigned
        .iter()
        .zip(&wells_data)
        .map(|(a, w)| a.iter().zip(&w.avail).filter(|(s, av)| s.is_none() && **av != 0).count())
        .sum();
    if unclaimed > 0 {
        notes.push(format!(
            "{unclaimed} depth(s) carry a combination of inputs no fitted segment covers and were left blank - the cap is {MAX_COVERAGE_SEGMENTS} segments per run"
        ));
    }
    let fitted: Vec<&CoverageSegment> = segments.iter().filter(|s| s.skipped.is_none()).collect();
    if fitted.is_empty() {
        return fail("no coverage segment had enough training rows to fit - check the target's coverage in the training wells");
    }
    notes.push(format!(
        "fitted {} model(s), one per pattern of available inputs: {}",
        fitted.len(),
        fitted
            .iter()
            .map(|s| format!("{} over {} depth(s)", s.features.join("+"), s.n_predicted))
            .collect::<Vec<_>>()
            .join("; ")
    ));

    let mut wells_out: Vec<MlWellResult> = Vec::new();
    {
        let conn = db.lock().unwrap();
        for (wi, w) in wells_data.iter().enumerate() {
            if let Some(p) = progress {
                p.start_item(&w.well_id);
            }
            if let Some(e) = &w.error {
                if let Some(p) = progress {
                    p.finish_item(&w.well_id, crate::jobs::ItemState::Failed, Some(e.clone()));
                }
                wells_out.push(MlWellResult { well_id: w.well_id.clone(), rows_predicted: 0, error: Some(e.clone()) });
                continue;
            }
            if predicted_rows[wi] == 0 {
                // Same rule the ordinary path follows: refuse before a log set is allocated rather
                // than write an all-NaN curve that looks like a track nobody computed.
                let msg = if w.masked > 0 {
                    format!("no depth carries a usable set of inputs ({} row(s) excluded by the mask)", w.masked)
                } else {
                    "no depth carries a usable set of inputs".to_string()
                };
                if let Some(p) = progress {
                    p.finish_item(&w.well_id, crate::jobs::ItemState::Failed, Some(msg.clone()));
                }
                wells_out.push(MlWellResult { well_id: w.well_id.clone(), rows_predicted: 0, error: Some(msg) });
                continue;
            }
            // Blocked AFTER every segment has contributed, never per segment. A block spanning the
            // boundary between two segments' rock holds samples from both models, and averaging
            // them is the honest answer for that interval — blocking each segment separately would
            // instead give that block two competing values and let write order pick one.
            let mut blocked: Vec<(String, Vec<f32>)> = Vec::new();
            if let Some(step) = out_step {
                for (name, values) in &acc[wi] {
                    let mut v = values.clone();
                    let n = block_to_step(&w.depth, &mut v, step, class_names.contains(name));
                    blocks_written = blocks_written.max(n);
                    blocked.push((name.clone(), v));
                }
            }
            let curves: Vec<(&str, &[f32])> = if blocked.is_empty() {
                acc[wi].iter().map(|(n, v)| (n.as_str(), v.as_slice())).collect()
            } else {
                blocked.iter().map(|(n, v)| (n.as_str(), v.as_slice())).collect()
            };
            let module= format!("ml:{}:{}", req.task, req.algorithm);
            let done = (|| -> Result<(),
                String> {
                    let mut parameters = ml_request_parameters(req)?;
                parameters
                    .as_object_mut()
                    .expect("ML request serializes as an object")
                    .insert(
                        "coverage_segments_record".into(),
                        serde_json::to_value(&segments,
                ).map_err(|error| {
                            format!("cannot record ML coverage segments: {error}")
                        })?,
                    );
                let inputs = ml_fit_ancestry_inputs(req, &w.well_id, &features, &fitted_any);
                let outputs = curves
                    .iter()
            .map(|(name, _)| (*name).to_string())
                    .collect::<Vec<_>>();
            let spec = crate::ancestry::complete_curve_run_spec(&conn, &w.well_id, &out_set,
                    &module,
                    &req.custody,
                    &inputs,
                    req.input_set.as_deref(),
                    parameters,
                    ml_zone_scope(req.interval, &req.custody),
                    &outputs,
                )?;
                let (set_id, _)=
                    crate::ancestry::create_complete_log_set(&conn, &w.well_id, &spec)?;
                crate::ancestry::write_computed_curves_with_ancestry(&conn, &w.well_id, &w.depth, &curves, &set_id)
            })();
            match done {
                Ok(()) => {
                    let (class_out, plain_out): (Vec<String>, Vec<String>) =
                        out_names_all.iter().cloned().partition(|n| class_names.contains(n));
                    let _ = declare_written(&conn, &w.well_id, &module, &class_out, &plain_out, &units);
                    if let Some(p) = progress {
                        p.finish_item(&w.well_id, crate::jobs::ItemState::Ok, None);
                    }
                    wells_out.push(MlWellResult {
                        well_id: w.well_id.clone(),
                        rows_predicted: predicted_rows[wi],
                        error: None,
                    });
                }
                Err(e) => {
                    if let Some(p) = progress {
                        p.finish_item(&w.well_id, crate::jobs::ItemState::Failed, Some(e.to_string()));
                    }
                    wells_out.push(MlWellResult {
                        well_id: w.well_id.clone(),
                        rows_predicted: 0,
                        error: Some(e.to_string()),
                    });
                }
            }
        }
    }

    if let Some(step) = out_step {
        notes.push(if blocks_written > 0 {
            format!(
                "written at {step} resolution: one value per {step}-thick interval, held across it, on each well's own depths (up to {blocks_written} blocks in a well). Blocks are taken AFTER every segment has contributed, so an interval spanning two segments' rock averages both rather than one of them winning. Set this curve's draw style to Step in the curve editor"
            )
        } else {
            format!(
                "an output resolution of {step} was asked for but no well had a live prediction to block, so the curves are at the input sampling"
            )
        });
    }

    MlResult {
        outputs: out_names_all,
        metrics: serde_json::json!({ "coverage_segments": segments, "output_step": out_step }),
        wells: wells_out,
        notes,
        model_id: None,
        model_name: None,
        split: None,
        blind_plot: None,
        error: None,
    }
}

/// The ONE log set a model's training rows all came from, or `None`.
///
/// `None` covers three different situations on purpose, because all three mean the same thing to a
/// caller: the model predates the record, it was fitted from the live store, or its wells were read
/// from more than one set. Only an unambiguous single set can be reused without choosing on the
/// user's behalf — and a model whose wells came from FINAL and RAW has no single answer to inherit.
fn training_sets(training_json: Option<&str>) -> Option<String> {
    let rec: TrainingRecord = serde_json::from_str(training_json?).ok()?;
    let mut names: Vec<&str> = rec.wells.iter().filter_map(|w| w.set_name.as_deref()).collect();
    // Every contributing well must have been read from a set, or the ones that were not came from
    // the live store and there is no single provenance to carry forward.
    if names.len() != rec.wells.len() || names.is_empty() {
        return None;
    }
    names.sort_unstable();
    names.dedup();
    match names.as_slice() {
        [one] => Some((*one).to_string()),
        _ => None,
    }
}

/// SB-MLA-008 — what would stop THIS configuration reproducing, said before the run.
///
/// The requirement's escape clause asks the product to name the source of any non-determinism rather
/// than offer a guarantee that silently does not hold. The honest scope of that is what the product
/// can OBSERVE — it is not a place to restate second-hand claims about which library is deterministic
/// on which machine, because a claim nobody here can check is worth less than no claim.
///
/// One case qualifies, and it is SandiBumi's own code rather than anybody else's: `gbdt` fits
/// `XGBRegressor` where `xgboost` is installed and substitutes scikit-learn's
/// `HistGradientBoosting` where it is not (`ML_BUILD_MODEL`). Same request, same seed, same rows,
/// two different estimators depending on the machine — and the request is recorded as `gbdt` either
/// way, which is why SB-MLA-012 stays open. Here the point is narrower: the user is about to press
/// Run, and this is the one thing about to happen that a re-run elsewhere would not repeat.
///
/// Everything else the product can see is a CROSS-RUN fact rather than a property of the algorithm —
/// the runtime has moved, the rows have changed, the input set has been superseded — and each is
/// already named where it belongs, on the model row (`model_warnings`) and in the run result.
pub fn determinism_note(task: &str, algorithm: &str) -> Option<String> {
    if task != "regression" || algorithm != "gbdt" {
        return None;
    }
    let rt = ml_runtime();
    // Absent because no Python was found at all, or absent because the probe asked and did not find
    // it. Only the second is evidence; the first means the run is not going to start anyway.
    let asked = rt.get("xgboost");
    match asked {
        Some(serde_json::Value::Null) => Some(
            "xgboost is not installed, so this run will fit scikit-learn's HistGradientBoosting \
             instead. It is recorded as 'gbdt' either way, so the same request on a machine that \
             HAS xgboost fits a different estimator and will not reproduce these curves. \
             Installing xgboost, or choosing an algorithm that does not substitute, removes the \
             ambiguity."
                .to_string(),
        ),
        _ => None,
    }
}

/// SB-MLA-002 + SB-MLA-005 — everything a saved model's row should warn about, per model.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ModelWarnings {
    pub model_id: String,
    pub notes: Vec<String>,
}

/// The same two checks the apply path runs, asked BEFORE anything is applied.
///
/// Computed here rather than in the picker so each check has ONE implementation and one wording. A
/// warning that reads differently in the list and in the run result reads as two different problems,
/// and the model has not changed between those two moments.
///
/// Only models with something to say appear. A list that returned a row per model, most of them
/// empty, would put the burden of finding the two that matter back on the caller.
///
/// `now` is [`ml_runtime`], asked by the caller BEFORE it takes the connection lock: after a
/// Prerequisites check it re-probes the interpreter, which takes seconds, and every other database
/// command would wait on the lock for that long.
pub fn model_warnings(conn: &Connection, now: &serde_json::Value) -> Vec<ModelWarnings> {
    crate::db::list_ml_models(conn)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|m| {
            let mut notes = Vec::new();
            if !now.is_null() {
                notes.extend(runtime_drift(m.runtime_json.as_deref(), now));
            }
            notes.extend(training_set_drift(conn, m.training_json.as_deref()));
            (!notes.is_empty()).then(|| ModelWarnings { model_id: m.model_id, notes })
        })
        .collect()
}

/// SB-MLA-002 — the recorded training log set no longer exists, or has been superseded.
///
/// The point is not that applying the model is wrong; it is that the rock the model learned from is
/// no longer what that set name returns, so a re-fit today would not reproduce this model and a
/// reviewer comparing the two would have no way to see why. Reported BY NAME, with the well, because
/// "a training set was superseded" is not actionable and "PHIE_FINAL v2 on SANDI-7 is now v3" is.
///
/// Wells are summarised rather than listed one per line past a handful: on a field-scale model this
/// is the difference between a note and a wall.
fn training_set_drift(conn: &Connection, training_json: Option<&str>) -> Vec<String> {
    let Some(rec) = training_json.and_then(|s| serde_json::from_str::<TrainingRecord>(s).ok()) else {
        return Vec::new();
    };
    let mut gone: Vec<String> = Vec::new();
    let mut superseded: Vec<String> = Vec::new();
    for r in &rec.wells {
        let (Some(set_name), Some(set_id), Some(version)) = (&r.set_name, &r.set_id, r.set_version)
        else {
            continue;
        };
        let exists: bool = conn
            .query_row("SELECT 1 FROM log_sets WHERE set_id = ?1", duckdb::params![set_id], |_| Ok(()))
            .is_ok();
        if !exists {
            gone.push(format!("{} ({set_name})", r.well));
            continue;
        }
        if let Some((_, latest)) = resolve_input_set(conn, &r.well_id, set_name) {
            if latest > version {
                superseded.push(format!("{} ({set_name} v{version} -> v{latest})", r.well));
            }
        }
    }
    let say = |what: &str, list: Vec<String>| -> Option<String> {
        if list.is_empty() {
            return None;
        }
        let shown = if list.len() > 4 {
            format!("{}, and {} more", list[..4].join(", "), list.len() - 4)
        } else {
            list.join(", ")
        };
        Some(format!("the log set this model was trained from {what}: {shown}. Re-fitting today would read different rock, so this model can no longer be reproduced from that set name"))
    };
    [say("no longer exists", gone), say("has been superseded", superseded)].into_iter().flatten().collect()
}

/// The `log_sets` row a named input set resolves to for one well — the same "latest version wins"
/// rule `fetch_curve_frame_from_set` reads by, asked separately so the answer can be RECORDED.
fn resolve_input_set(conn: &Connection, well_id: &str, set_name: &str) -> Option<(String, i64)> {
    conn.query_row(
        "SELECT set_id, version FROM log_sets WHERE well_id = ?1 AND upper(set_name) = upper(?2)
         ORDER BY version DESC LIMIT 1",
        duckdb::params![well_id, set_name],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
    )
    .ok()
}

/// SB-MLA-054's provenance half — how every ML input landed on the run's depth frame, as run notes.
///
/// The Data QC section already SHOWS this per curve, through `equations::curve_sampling`. What was
/// missing is that the answer never reached the run's own record: a user who did not open that
/// section got a fit quietly assembled from fewer curves than they picked, and the result said only
/// "missing input curve" — which sends an interpreter hunting for a log that is sitting right there
/// on a different grid. This reads the SAME helper, so the note and the panel cannot disagree.
///
/// Reports the join rule once, then names any curve that EXISTS on a well but contributed no sample.
/// Silent otherwise — a note on every run is a note nobody reads.
///
/// **The trigger is "contributed NOTHING", deliberately, and not a coverage fraction.** Zero is the
/// one unambiguous case, and it is the one that masquerades as a missing curve. A curve where some
/// depths coincide and most do not is a real hazard too, but warning on it needs a threshold —
/// "fewer than a fifth landed" — and no source states one, so it would be SandiBumi's invention
/// deciding when a run looks wrong (`SB-CORE-004`). Partial coverage is already visible in the
/// sample counts this run reports; total absence was not visible anywhere.
fn frame_notes(
    conn: &Connection,
    well_ids: &[String],
    names: &[String],
    input_set: Option<&str>,
) -> Vec<String> {
    // curve -> (wells it is off-frame on, one spacing pair to quote)
    let mut off: std::collections::BTreeMap<String, (Vec<String>, Option<(f64, f64)>)> =
        Default::default();
    for well_id in well_ids {
        let Ok((depth, _)) = fetch_curve_frame_from_set(conn, well_id, names, input_set, None) else {
            continue;
        };
        if depth.is_empty() {
            continue;
        }
        let Ok(sampling) = crate::equations::curve_sampling(conn, well_id, names, &depth) else {
            continue;
        };
        // The frame's own spacing, measured the same way `curve_sampling` measures a curve's.
        let frame_step = {
            let mut gaps: Vec<f64> =
                depth.windows(2).map(|w| (w[1] - w[0]) as f64).filter(|g| *g > 0.0).collect();
            gaps.sort_by(|a, b| a.partial_cmp(b).expect("finite by construction"));
            (!gaps.is_empty()).then(|| gaps[gaps.len() / 2])
        };
        for s in sampling {
            // Stored somewhere, and not one of its depths is on the frame. A curve the well simply
            // does not carry has `n_own == 0` and is a MISSING curve — a different diagnosis with a
            // different fix, already reported as such.
            if s.n_own == 0 || s.n_on_frame > 0 {
                continue;
            }
            let entry = off.entry(s.curve.clone()).or_default();
            entry.0.push(well_name(conn, well_id));
            if entry.1.is_none() {
                if let (Some(a), Some(b)) = (s.step, frame_step) {
                    entry.1 = Some((a, b));
                }
            }
        }
    }
    if off.is_empty() {
        return vec![];
    }
    let mut notes = vec![
        "inputs are joined to the run frame by EXACT depth equality - nothing is interpolated, \
         snapped or gap-filled, and there is no depth tolerance"
            .to_string(),
    ];
    for (curve, (wells, steps)) in off {
        let spacing = match steps {
            Some((own, frame)) => format!(
                " (stored at about {own:.4} against a run frame at about {frame:.4}, in the project's depth unit)"
            ),
            None => String::new(),
        };
        let shown = if wells.len() > 4 {
            format!("{}, and {} more", wells[..4].join(", "), wells.len() - 4)
        } else {
            wells.join(", ")
        };
        notes.push(format!(
            "{curve} EXISTS on {} well(s) but none of its samples land on the run frame{spacing}, \
             so it contributed nothing: {shown}. This is a different problem from a missing curve - \
             put the inputs on one frame with Reframe before fitting",
            wells.len()
        ));
    }
    notes
}

fn assemble_training(
    conn: &Connection,
    train_well_ids: &[String],
    features: &[String],
    tgt: &str,
    mask_curve: Option<&String>,
    input_set: Option<&str>,
    window: DepthWindow,
) -> (Vec<f32>, Vec<f32>, Vec<f32>, Vec<String>, Vec<TrainWellRecord>) {
    let mut fetch_names = features.to_vec();
    fetch_names.push(tgt.to_string());
    if let Some(mk) = mask_curve {
        fetch_names.push(mk.clone());
    }
    let set_name = input_set.map(str::trim).filter(|s| !s.is_empty());
    let mut x_train: Vec<f32> = Vec::new();
    let mut y_train: Vec<f32> = Vec::new();
    // One well index per row, so the runner can hold out whole wells rather than samples.
    let mut groups: Vec<f32> = Vec::new();
    let mut empty_train: Vec<String> = Vec::new();
    let mut roster: Vec<TrainWellRecord> = Vec::new();
    for (g, well_id) in train_well_ids.iter().enumerate() {
        let before = y_train.len();
        let mut masked = 0usize;
        let mut incomplete = 0usize;
        if let Ok((depth, cols)) = fetch_curve_frame_from_set(conn, well_id, &fetch_names, input_set, None) {
            if let (Some(tv), Some(fcols)) = (
                cols.get(tgt),
                features.iter().map(|f| cols.get(f)).collect::<Option<Vec<_>>>(),
            ) {
                let mcol = mask_curve.and_then(|mk| cols.get(mk));
                for i in 0..depth.len() {
                    // MASK convention (workflow.rs): a mask value of exactly 1.0 excludes the
                    // sample from X/y; 0.0 / NaN / absent keeps it.
                    if mcol.map_or(false, |m| m[i] == 1.0) {
                        masked += 1;
                        continue;
                    }
                    // Counted with the masked rows rather than the incomplete ones: both are
                    // deliberate exclusions, whereas `incomplete` means a curve was never measured
                    // there, and a well refused for having no rows has to name which it was.
                    if !window.contains(depth[i]) {
                        masked += 1;
                        continue;
                    }
                    if tv[i].is_finite() && fcols.iter().all(|c| c[i].is_finite()) {
                        for c in &fcols {
                            x_train.push(c[i]);
                        }
                        y_train.push(tv[i]);
                        groups.push(g as f32);
                    } else {
                        incomplete += 1;
                    }
                }
            } else {
                // The well has depths but not the columns, so every one of them is incomplete.
                // Counted rather than left at zero: "0 masked, 0 incomplete, 0 rows" would read as
                // an empty well when what happened is that a curve is missing.
                incomplete = depth.len();
            }
        }
        let rows = y_train.len() - before;
        // A well that moved y_train not at all contributed nothing — unreadable, lacking the
        // target/feature, or fully masked. Record it instead of dropping it invisibly.
        if rows == 0 {
            empty_train.push(well_id.clone());
        }
        let resolved = set_name.and_then(|s| resolve_input_set(conn, well_id, s));
        roster.push(TrainWellRecord {
            well_id: well_id.clone(),
            well: well_name(conn, well_id),
            rows,
            masked,
            incomplete,
            set_name: set_name.map(str::to_string),
            set_id: resolved.as_ref().map(|(id, _)| id.clone()),
            set_version: resolved.map(|(_, v)| v),
        });
    }
    (x_train, y_train, groups, empty_train, roster)
}

/// A well's name, falling back to its id. Used wherever a record is written for a person to read —
/// a UUID in a provenance table is a value nobody can act on.
fn well_name(conn: &Connection, well_id: &str) -> String {
    conn.query_row("SELECT well_name FROM wells WHERE well_id = ?1", duckdb::params![well_id], |r| {
        r.get::<_, String>(0)
    })
    .unwrap_or_else(|_| well_id.to_string())
}

struct ApplyWell {
    well_id: String,
    depth: Vec<f32>,
    /// Row indices (into `depth`) of the complete samples sent to python, in order.
    idx: Vec<usize>,
    /// Rows the run mask excluded. Kept so a well with nothing to predict can name WHICH
    /// emptiness it is: masked out, or never measured. They call for opposite fixes -
    /// widen the mask, or go and find the missing curve (SB-MLA-013).
    masked: usize,
    error: Option<String>,
}

/// Why a well produced no rows to predict. Only called when `idx` is empty, so the well is
/// being refused either way; this decides what the refusal says.
fn no_rows_reason(aw: &ApplyWell) -> String {
    if aw.masked == 0 {
        "no depth in this well carries every input curve at once".to_string()
    } else if aw.masked == aw.depth.len() {
        format!("the run mask excluded all {} depths in this well", aw.depth.len())
    } else {
        format!(
            "no depth carries every input curve at once, after the run mask excluded {} of {}",
            aw.masked,
            aw.depth.len()
        )
    }
}

/// One segment of a coverage-segmented run: a feature subset, and what it was worth.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CoverageSegment {
    /// The inputs this segment's model was fitted on, in order.
    pub features: Vec<String>,
    /// Depths across the apply wells this segment predicted.
    pub n_predicted: usize,
    pub n_train: usize,
    /// This segment's OWN blind record. Never averaged with another segment's: a three-curve model
    /// and a four-curve model are different models, and one number over both would describe neither.
    /// Carries `performed: false` where nothing was held back, never a training score in its place.
    pub blind: serde_json::Value,
    pub model_name: Option<String>,
    /// Why this segment produced nothing, where it did not.
    pub skipped: Option<String>,
}

/// Refuses a fit that would LEARN FROM manufactured detail.
///
/// A `_SIM` curve carries a spectrally simulated high-frequency component: right in its statistics,
/// arbitrary in its placement. Reading it back in as a feature or a target launders that into
/// something a model treats as measurement, and the provenance chain records only that a curve named
/// `X_SIM` was an input — which is true and tells the reader nothing about what happened.
///
/// This is the failure this whole two-curve design exists to prevent, and a naming convention alone
/// does not prevent it: the checkbox list offers every curve in the well, and `PERM_SIM` sorts
/// directly beside `PERM`. The refusal is here rather than only in the pane because the pane is one
/// caller — a workflow chain or a future batch route would otherwise walk straight past it.
///
/// Deliberately a REFUSAL and not a warning. There is no defensible reason to fit against invented
/// detail, so there is nothing for the user to weigh, and a warning would simply be clicked through.
fn refuse_simulated_inputs(features: &[String], target: Option<&str>) -> Option<String> {
    let is_sim = |c: &str| c.trim().to_uppercase().ends_with(SIM_SUFFIX);
    let mut named: Vec<String> =
        features.iter().filter(|c| is_sim(c)).map(|c| c.trim().to_uppercase()).collect();
    if target.is_some_and(is_sim) {
        named.push(target.unwrap_or_default().trim().to_uppercase());
    }
    if named.is_empty() {
        return None;
    }
    named.sort();
    named.dedup();
    Some(format!(
        "{} carries simulated detail, not measurement - it is a prediction with high-frequency \
         content added to match a target's spectrum, correct in its statistics and arbitrary in its \
         placement. A model fitted against it would learn that invented detail and report the usual \
         scores for it. Use the plain curve (the same name without {SIM_SUFFIX}) instead.",
        named.join(" and ")
    ))
}

/// The runner source, written to a temp file for the life of one run and deleted after.
///
/// **This exists because `python -c <source>` has a hard ceiling and we hit it.** Windows caps a
/// command line at about 32 KB, and the runner had grown past it — every ML feature failed at once
/// with `The filename or extension is too long. (os error 206)`, a message naming neither Python nor
/// machine learning, triggered by nothing more than added comments. Nothing guarded it, so the
/// ceiling was invisible right up to the moment it was a total outage.
///
/// Passing a path removes the ceiling rather than raising it, so the runner can be commented and
/// extended like ordinary code. `-c` is kept only for the one-line probes (`import numpy`), which
/// cannot approach any limit.
///
/// Deleted on `Drop`, so an early return or a panic cannot leave the file behind. It holds only the
/// runner's own source: no well data, no curve values, nothing client-identifying.
struct ScriptFile(std::path::PathBuf);

impl ScriptFile {
    fn new(tag: &str, source: &str) -> std::io::Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        // Process id AND a counter: two runs in one session must not collide, and neither must two
        // copies of the app open at once.
        let name = format!("sandibumi-{tag}-{}-{}.py", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, source)?;
        Ok(Self(path))
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for ScriptFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub fn run_ml(db: &Mutex<Connection>, req: &MlRequest, progress: Option<&crate::jobs::JobHandle>) -> MlResult {
    let supervised = matches!(req.task.as_str(), "regression" | "classification");
    // Jauhar, 2026-08-07: *"model should still run even 1 curves only half depth coverage, (model
    // only predict using 3 curves on the other half depth coverage)"*. A separate path rather than a
    // branch through this one: every stage below is written for ONE feature set and one fitted
    // model, and threading a second set through the transform, the split, the fingerprint, the model
    // save and the provenance would leave five places where a segment could silently inherit
    // another's record.
    // Checked BEFORE the coverage path branches away, or one of the two routes into a fit would not
    // be guarded at all.
    if let Some(refusal) = refuse_simulated_inputs(&req.feature_curves, req.target_curve.as_deref()) {
        return fail(&refusal);
    }
    if req.coverage_segments && supervised {
        return run_ml_coverage(db, req, progress);
    }
    let features: Vec<String> =
        req.feature_curves.iter().map(|c| c.trim().to_uppercase()).filter(|c| !c.is_empty()).collect();
    if features.is_empty() {
        return fail("select at least one input curve");
    }
    if req.apply_well_ids.is_empty() {
        return fail("select at least one well to apply to");
    }
    let base = req.output_curve.trim().to_uppercase();
    if base.is_empty() {
        return fail("output curve name is empty");
    }
    let target = req.target_curve.as_deref().map(|t| t.trim().to_uppercase());
    let mask_curve =
        req.mask_curve.as_deref().map(|m| m.trim().to_uppercase()).filter(|m| !m.is_empty());
    if supervised {
        if target.as_deref().map_or(true, str::is_empty) {
            return fail("supervised learning needs a target curve");
        }
        if req.train_well_ids.is_empty() {
            return fail("supervised learning needs at least one training well");
        }
    }
    let python = match crate::installation::require_session_capability(crate::installation::CAPABILITY_ML_MODELS) {
        Ok(python) => python,
        Err(refusal) => return fail(&refusal),
    };

    let d = features.len();
    // Where the predictions land. Resolved once, so every well of a run is versioned into the
    // same set — a run that scattered its wells across two set names could not afterwards be
    // read back as one interpretation.
    let out_set = req
        .output_set
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_ML_SET)
        .to_string();
    let mut x_train: Vec<f32> = Vec::new();
    let mut y_train: Vec<f32> = Vec::new();
    let mut groups: Vec<f32> = Vec::new();
    let mut empty_train: Vec<String> = Vec::new();
    let mut roster: Vec<TrainWellRecord> = Vec::new();
    let mut import_set_wells: Vec<String> = Vec::new();
    let mut apply: Vec<ApplyWell> = Vec::new();
    let mut x_apply: Vec<f32> = Vec::new();
    let frame_report: Vec<String>;
    {
        let conn = db.lock().unwrap();
        if supervised {
            let tgt = target.clone().unwrap();
            let (xt, yt, gt, empty, rec) =
                assemble_training(&conn, &req.train_well_ids, &features, &tgt, mask_curve.as_ref(), req.input_set.as_deref(), req.interval);
            x_train = xt;
            y_train = yt;
            groups = gt;
            empty_train = empty;
            roster = rec;
            // Which of the wells with no LOG set of the asked name hold an IMPORTED set of it.
            // Those were read from the delivery, on its own depths - not from the current store.
            if let Some(set) = req.input_set.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                for r in roster.iter().filter(|r| r.set_id.is_none()) {
                    let held = conn
                        .query_row(
                            "SELECT 1 FROM curve_meta WHERE well_id = ?1 AND upper(set_name) = upper(?2) LIMIT 1",
                            duckdb::params![r.well_id, set],
                            |_| Ok(()),
                        )
                        .is_ok();
                    if held {
                        import_set_wells.push(r.well_id.clone());
                    }
                }
            }
        }
        // SB-MLA-054. Asked on the wells the model LEARNS from, and on the target as well as the
        // features — a target on a different grid empties the fit just as thoroughly as an input
        // does, and reads exactly the same in every count.
        {
            let mut framed = features.clone();
            if let Some(t) = &target {
                framed.push(t.clone());
            }
            let scope: &[String] =
                if supervised { &req.train_well_ids } else { &req.apply_well_ids };
            frame_report = frame_notes(&conn, scope, &framed, req.input_set.as_deref());
        }
        let mut apply_fetch = features.clone();
        if let Some(mk) = &mask_curve {
            apply_fetch.push(mk.clone());
        }
        let window = req.interval;
        for well_id in &req.apply_well_ids {
            match fetch_curve_frame_from_set(&conn, well_id, &apply_fetch, req.input_set.as_deref(), None) {
                Ok((depth, cols)) => {
                    let fcols: Vec<&Vec<f32>> = features.iter().filter_map(|f| cols.get(f)).collect();
                    if fcols.len() != d || depth.is_empty() {
                        apply.push(ApplyWell {
                            well_id: well_id.clone(),
                            depth,
                            idx: vec![],
                            masked: 0,
                            error: Some("missing input curve data".into()),
                        });
                        continue;
                    }
                    let mcol = mask_curve.as_ref().and_then(|mk| cols.get(mk));
                    let mut idx = Vec::new();
                    let mut masked = 0usize;
                    for i in 0..depth.len() {
                        // Masked apply rows (mask == 1.0) are never sent to python, so scatter-back
                        // leaves them NaN — the OUTPUT-blanking half of the module MASK convention.
                        // A depth outside the run's interval takes the same route: it was never
                        // interpreted, and an empty sample says exactly that.
                        if mcol.map_or(false, |m| m[i] == 1.0) || !window.contains(depth[i]) {
                            masked += 1;
                            continue;
                        }
                        if fcols.iter().all(|c| c[i].is_finite()) {
                            for c in &fcols {
                                x_apply.push(c[i]);
                            }
                            idx.push(i);
                        }
                    }
                    apply.push(ApplyWell { well_id: well_id.clone(), depth, idx, masked, error: None });
                }
                Err(e) => apply.push(ApplyWell {
                    well_id: well_id.clone(),
                    depth: vec![],
                    idx: vec![],
                    masked: 0,
                    error: Some(e.to_string()),
                }),
            }
        }
    }

    // SB-MLA-035. The transform is applied HERE, on the assembled rows, so everything downstream —
    // the blind split, the strata, the folds, the scores — is in one space and there is no point at
    // which half the pipeline is in mD and half in log10.
    let transform = req
        .target_transform
        .as_deref()
        .map(str::trim)
        .map(str::to_lowercase)
        .filter(|t| !t.is_empty() && t != "none")
        .unwrap_or_default();
    let mut transform_notes: Vec<String> = Vec::new();
    if !transform.is_empty() {
        if !supervised || req.task != "regression" {
            return fail(&format!(
                "a {transform} target transform only applies to regression - a class label has no logarithm"
            ));
        }
        if transform != "log10" {
            return fail(&format!("unknown target transform '{transform}' - use log10, or none"));
        }
        let dropped = apply_target_transform(&transform, d, &mut x_train, &mut y_train, &mut groups);
        if dropped > 0 {
            transform_notes.push(format!(
                "{dropped} training sample(s) had a target of zero or less and have no logarithm, so they were dropped rather than floored - a floor would be an invented number anchoring the low end of the fit"
            ));
        }
    }

    if req.task == "classification" {
        let left_out = drop_fractional_class_rows(d, &mut x_train, &mut y_train, &mut groups);
        if left_out > 0 {
            transform_notes.push(fractional_class_rows_note(left_out));
            // The roster states each well's rows, and a well all of whose rows went contributed
            // nothing: both are recounted, so who trained the model is still one list.
            for (g, r) in roster.iter_mut().enumerate() {
                r.rows = groups.iter().filter(|w| **w as usize == g).count();
                if r.rows == 0 && !empty_train.contains(&r.well_id) {
                    empty_train.push(r.well_id.clone());
                }
            }
        }
    }

    let n_train = y_train.len();
    if supervised && n_train < 10 {
        return fail(&format!(
            "only {n_train} labelled training samples - need at least 10 (input curves + target must overlap in the training wells)"
        ));
    }
    // SB-MLA-003. Fingerprint the rows HERE — after the transform, before the blind split. After
    // the transform because a log-fitted model was fitted on different numbers, and a record that
    // could not tell those apart would be the SB-MLA-035 defect wearing a hash. Before the split
    // because the split is a deterministic function of these rows and the recorded seed and mode,
    // so this one value plus those two pin the fit rows exactly — and hashing only the fit side
    // would make an otherwise identical run look like a different training set the moment somebody
    // changed the blind percentage.
    let train_hash = supervised.then(|| training_fingerprint(&features, d, &x_train, &y_train, &groups));
    // Surface training wells that contributed nothing (wrong target mnemonic, missing input, or
    // fully masked). Without this, a 20-well selection fit on 3 wells looks like a clean 20-well
    // run — the exact silent-degradation the app's cardinal rule forbids.
    let mut notes: Vec<String> = transform_notes;
    // SB-MLA-054, before the sample-count notes: a curve that never reached the frame is the
    // reason those counts look the way they do, so it has to be read first.
    notes.extend(frame_report);
    // SB-CORE-013 / SB-MLA-031, the recording half. The cluster count is already stored with the
    // run; what this adds is that it was chosen against a KNOWN disagreement and where it sits in
    // it. "k = 5" read back in a year says nothing about whether anybody knew 15 was on the table.
    // The default is the runner's own (5), so an untouched field is recorded as the choice it is.
    if req.task == "clustering" {
        let k = req.params.get("k").and_then(serde_json::Value::as_f64).unwrap_or(5.0);
        if let Some(n) = crate::param_sources::decision_note(crate::param_sources::CLUSTER_COUNT, k)
        {
            notes.push(n);
        }
    }
    if supervised && !empty_train.is_empty() {
        let requested = req.train_well_ids.len();
        notes.push(format!(
            "{} of {requested} training well(s) contributed no usable samples (missing the target or an input curve, or fully masked); the model was fit on the remaining {}",
            empty_train.len(),
            requested - empty_train.len()
        ));
    }
    // SB-MLA-004. "A run whose mask removed samples MUST report that count to the user." Reported
    // as a TOTAL with the worst well named, not as a per-well list: on a field run that list is
    // hundreds of lines, and the number that changes an interpreter's mind is how much rock left
    // the fit and whether it left one well in particular.
    if supervised {
        let masked: usize = roster.iter().map(|r| r.masked).sum();
        if masked > 0 {
            let total = masked + roster.iter().map(|r| r.rows + r.incomplete).sum::<usize>();
            let share = if total > 0 { 100.0 * masked as f64 / total as f64 } else { 0.0 };
            let worst = roster.iter().max_by_key(|r| r.masked).map(|r| (r.well.clone(), r.masked));
            let mut msg = format!(
                "the mask curve {} excluded {masked} of {total} training sample(s) ({share:.0}%)",
                mask_curve.as_deref().unwrap_or("MASK"),
            );
            if let Some((w, m)) = worst {
                // A mask that removed a fifth of the field evenly and one that emptied a single
                // well are different situations with the same total.
                msg.push_str(&format!("; most from {w} ({m})"));
            }
            notes.push(msg);
        }
    }
    // SB-MLA-002, the fit-side half. A named input set that a well does not have is NOT an error —
    // `fetch_curve_frame_from_set` degrades to the current store — but it is a silent change of
    // provenance for that well, and a model recorded as "trained from FINAL" whose rows partly came
    // from live values is exactly the confusion the requirement exists to prevent.
    if supervised {
        if let Some(set) = req.input_set.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let missing: Vec<&str> = roster
                .iter()
                .filter(|r| r.set_id.is_none() && !import_set_wells.contains(&r.well_id))
                .map(|r| r.well.as_str())
                .collect();
            if let Some(note) = ml_set_note(set, &missing, roster.len(), import_set_wells.len()) {
                notes.push(note);
            }
        }
    }
    let n_apply = x_apply.len() / d;
    if n_apply == 0 {
        // Masking is a second, independent way to empty the pool — don't blame missing inputs.
        let cause = if mask_curve.is_some() {
            "every row is missing an input or excluded by the mask"
        } else {
            "every row has at least one missing input"
        };
        return fail(&format!("no complete samples in the apply wells ({cause})"));
    }

    // The fit + predict is one opaque subprocess; show it as an indeterminate phase, then report
    // the per-well writeback (the panel's items are the apply wells).
    if let Some(p) = progress {
        p.set_current(Some(format!("Training {} model on {} samples…", req.algorithm, n_train)));
    }
    let y_opt = if supervised { Some(y_train.as_slice()) } else { None };
    // Only a supervised fit is a reusable artifact; asking to save a clustering would promise
    // something the design does not mean (see MlRequest::save_model_as).
    let save_name = req
        .save_model_as
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && supervised)
        .map(str::to_string);
    let save_features = save_name.as_ref().map(|_| features.as_slice());

    // The blind split is decided HERE, not in the runner: the assignment has to be reported and
    // re-runnable whatever the subprocess does with it. Only wells that actually contributed
    // rows can be held out — holding back a well that turned out to be empty would reserve a
    // blind set of nothing and score the model on it.
    let split_seed = req.split_seed.unwrap_or(crate::facies::SEED_DEFAULT as u64);
    // Rows per contributing well, in one pass — the fraction is a share of THESE, so the counts
    // have to come from the pooled matrix rather than from the requested well list (a well that
    // contributed nothing is not 20% of a five-well field).
    let mut row_counts: std::collections::BTreeMap<usize, usize> = std::collections::BTreeMap::new();
    for g in &groups {
        *row_counts.entry(*g as usize).or_insert(0) += 1;
    }
    let contributing: Vec<usize> = row_counts.keys().copied().collect();
    let counts: Vec<usize> = row_counts.values().copied().collect();
    let by_sample = req.split_mode.as_deref().map(str::trim).unwrap_or("well").eq_ignore_ascii_case("sample");
    let asked = req.blind_fraction.filter(|f| supervised && *f > 0.0);

    // Both modes end as ONE row mask over the pooled training rows, which is what the runner
    // takes. Holding out whole wells is just a particular mask, so the subprocess has a single
    // code path and the two modes cannot diverge in how the fit is done — only in what is drawn.
    let mut blind_mask: Vec<f32> = Vec::new();
    let mut blind_groups: Vec<usize> = Vec::new();
    if let Some(f) = asked {
        if by_sample {
            let strata = strata_for(&y_train, req.task == "classification");
            blind_mask = split_blind_samples(&strata, f, split_seed);
        } else {
            let blind_pos = split_blind_wells(&counts, f, split_seed);
            blind_groups = blind_pos.iter().map(|&i| contributing[i]).collect();
            blind_mask = groups
                .iter()
                .map(|g| if blind_groups.contains(&(*g as usize)) { 1.0 } else { 0.0 })
                .collect();
        }
    }

    let split = asked.map(|f| {
        let blind_rows = blind_mask.iter().filter(|v| **v > 0.5).count();
        let total_rows: usize = counts.iter().sum();
        SplitReport {
            // Named only where naming them means something — in sample mode every well is on
            // both sides, and printing all of them under "Held blind" would be a lie of layout.
            fit_wells: if by_sample {
                Vec::new()
            } else {
                contributing
                    .iter()
                    .filter(|g| !blind_groups.contains(g))
                    .filter_map(|&g| req.train_well_ids.get(g).cloned())
                    .collect()
            },
            blind_wells: if by_sample {
                Vec::new()
            } else {
                blind_groups.iter().filter_map(|&g| req.train_well_ids.get(g).cloned()).collect()
            },
            fit_rows: total_rows - blind_rows,
            blind_rows,
            requested_fraction: f,
            achieved_fraction: if total_rows == 0 {
                0.0
            } else {
                blind_rows as f64 / total_rows as f64
            },
            seed: split_seed,
            mode: if by_sample { "sample".into() } else { "well".into() },
            wells_pooled: contributing.len(),
        }
    });

    // Who trained the model, stated once for every record below. In sample mode no well is held
    // back whole, so `blind_wells` is empty and every contributing well is a fitted one.
    let blind_wells: Vec<String> =
        blind_groups.iter().filter_map(|&g| req.train_well_ids.get(g).cloned()).collect();
    let fitted = fitted_wells(&req.train_well_ids, &empty_train, &blind_wells);

    // SB-MLA-033. Resolved AFTER the features are resolved and before anything is fitted, so a
    // basis that does not cover the inputs costs the user a message rather than a run.
    let norm = match resolve_norm_basis(req.norm_basis.as_deref(), &req.norm_limits, &features) {
        Ok(n) => n,
        Err(e) => return fail(&e),
    };
    // Same point in the run and the same reasoning: a transform naming a curve this run does not
    // use costs a message rather than a model fitted on a column nobody asked for.
    let transforms = match resolve_feature_transforms(&req.feature_transforms, &features) {
        Ok(t) => t,
        Err(e) => return fail(&e),
    };
    match exec_ml_full(
        &python,
        &req.task,
        &req.algorithm,
        &req.params,
        d,
        &x_train,
        y_opt,
        &x_apply,
        n_apply,
        &features,
        &transforms,
        save_features,
        if supervised { Some(groups.as_slice()) } else { None },
        &blind_mask,
        &norm,
    ) {
        Err(e) => fail(&e),
        Ok(MlRun { mut metrics, blind_plot, outs, model_blob, sklearn, runtime }) => {
            let blind_plot = blind_plot_for(blind_plot, &req.train_well_ids);
            // SB-MLA-001. The runner reports what IT defaulted; the choices Rust made are Rust's
            // to record, and the blind-split seed is one of them — defaulted here, and the single
            // parameter that decides which wells the reported blind score is a score of.
            if let Some(eff) = metrics.get_mut("effective_params").and_then(|v| v.as_object_mut()) {
                if asked.is_some() {
                    eff.insert(
                        "split_seed".into(),
                        serde_json::json!({
                            "value": split_seed,
                            "defaulted": req.split_seed.is_none(),
                            "source": "ml.rs run_ml default",
                        }),
                    );
                    // The mode changes what the blind score is a claim ABOUT, so it belongs in the
                    // record beside the seed — a re-run from a record that omits it would produce
                    // the same number meaning something else.
                    eff.insert(
                        "split_mode".into(),
                        serde_json::json!({
                            "value": if by_sample { "sample" } else { "well" },
                            "defaulted": req.split_mode.is_none(),
                            "source": "ml.rs run_ml default",
                        }),
                    );
                }
            }
            // What gets PERSISTED is the effective set, not the supplied one — a re-run cannot be
            // built from a record that omits the values nobody typed.
            let params_record = metrics
                .get("effective_params")
                .cloned()
                .unwrap_or_else(|| serde_json::Value::Object(req.params.clone()));
            let params_json = serde_json::to_string(&params_record).unwrap_or_default();

            // SB-MLA-035. Under a transform the model's own output is in log space and is NAMED so:
            // `<base>_LOG10`, never `<base>`. The back-transform is written too, because a
            // permeability is what the user asked for — but as a SECOND, separately named and
            // separately united curve, so the two can never be mistaken for one another. That is the
            // "explicit, logged step" the requirement asks for; an in-place back-transform would be
            // the invisible one.
            let outs = with_back_transform(outs, &transform);
            let out_names: Vec<String> =
                outs.iter().map(|(s, _)| out_name_for(&base, s, &transform)).collect();
            // The vertical resolution the curves will be written at. Resolved HERE rather than at
            // the write loop because the model is saved before the curves are, and the resolution a
            // model was made to write at has to travel with it — an apply run that quietly reverted
            // to the input sampling would produce a curve at a different resolution from the one the
            // fit was reviewed at, under the same model's name.
            //
            // A non-positive or non-finite step is dropped rather than refused: the fit has already
            // happened, and losing a field's predictions over a mistyped box is the more expensive
            // failure. It says so instead.
            let out_step: Option<f64> = match req.output_step {
                Some(s) if s.is_finite() && s > 0.0 => Some(s),
                Some(s) => {
                    notes.push(format!(
                        "an output resolution of {s} is not a thickness, so the curves are written at the input sampling instead"
                    ));
                    None
                }
                None => None,
            };
            if let Some(step) = out_step {
                metrics["output_step"] = serde_json::json!(step);
            }
            if !req.interval.is_open() {
                // Said on every confined run, whether or not it changed the row count. A model
                // fitted over one zone and read as a whole-well answer is the error this prevents,
                // and it is only preventable if the confinement is on the record beside the score.
                notes.push(format!(
                    "confined to {} - both the rows this was fitted on and the depths it wrote. Its scores describe that interval and nothing above or below it",
                    req.interval.describe()
                ));
            }
            if !req.interval.is_open() {
                metrics["interval"] = serde_json::json!({ "top": req.interval.top, "base": req.interval.base });
            }
            // The optimiser stopped at its iteration limit rather than finishing. Said FIRST-CLASS,
            // as a note, because every score below it describes a model that is not the one the
            // settings asked for — and the giveaway looks exactly like an ordinary bad result.
            if let Some(detail) = metrics.get("not_converged").and_then(|v| v.as_str()) {
                notes.push(format!(
                    "this fit did not converge - the optimiser stopped at its iteration limit rather than \
                     finishing, so every score here describes a half-trained model and not the one the \
                     settings describe. Raise max_iter, or standardise the inputs if that is off. \
                     scikit-learn said: {detail}"
                ));
            }
            // A fit that gave up AND answers worse than the trivial answer writes nothing: no
            // curve, no saved model. Its scores are kept in the result so the attempt can be read.
            let refused = unconverged_write_refusal(&req.task, &metrics);
            if let Some(why) = &refused {
                notes.push(why.clone());
                metrics["not_written"] = serde_json::json!(why);
            }
            // Measured on the model's OWN output (the untransformed one), against the target rows it
            // was fitted on. Reported, never corrected: see `resolution_note`.
            if let Some(tgt) = target.as_deref() {
                if let Some((_, native)) = outs.iter().find(|(sfx, _)| sfx.is_empty()) {
                    if let Some(n) = resolution_note(&y_train, native, tgt) {
                        notes.push(n);
                    }
                }
            }
            let mut blocks_written = 0usize;
            let mut wells = Vec::new();
            // SB-MLA-062. This block's lock is BOUNDED — a handful of catalog reads and one model
            // insert — and it is released at the closing brace, before the per-well write loop
            // below re-acquires it once per well. Held across the whole loop instead, a field-scale
            // run froze every other panel in the application for the entire write phase: DuckDB is
            // a single-writer connection behind one mutex, so whoever holds it holds the product.
            //
            // Releasing between wells is safe against the write discipline rather than in spite of
            // it: each well's write is a DELETE of that well's target curve names followed by an
            // append, all under `with_txn`, and two wells never touch each other's rows. What an
            // interleaved writer can do is land a curve between two of this run's wells, which is
            // exactly what it could do between two separate runs.
            let (units, blind, model_id, model_name) = {
            let conn = db.lock().unwrap();
            // The unit of every curve about to be written, so a reader can tell log10(mD) from mD
            // (SB-MLA-035). A blank target unit stays blank: "we do not know" must not be dressed
            // up as "dimensionless".
            let target_unit = target
                .as_deref()
                .and_then(|t| catalog_unit(&conn, t))
                .unwrap_or_default();
            // Declared for a REGRESSION run whether or not a transform ran. Untransformed, the
            // prediction is in the target's own unit and saying so costs nothing; transformed, the
            // two curves carry different units and saying so is the whole requirement. A classifier
            // predicts a class code, which has no unit — and a blank here would be a claim, not an
            // absence, so those curves are left out of the declaration entirely.
            // (2027-01-02: a class run declares `-` for its class and its score - see
            // `class_task_unit` for why leaving them out stopped being right.)
            let units: Vec<(String, String)> = out_names
                .iter()
                .zip(&outs)
                .filter_map(|(name, (s, _))| {
                    let unit = if req.task == "regression" {
                        unit_for_output(s, &transform, Some(&target_unit))
                    } else {
                        class_task_unit(&req.task, s)
                    };
                    unit.map(|u| (name.clone(), u))
                })
                .collect();
            if !transform.is_empty() {
                let log_name = format!("{base}{LOG10_SUFFIX}");
                let shown = transformed_unit(&transform, Some(&target_unit));
                notes.push(format!(
                    "fitted on {transform}(target): {log_name} is the model's own output in {shown}, and {base} is its back-transform. Every score below is in {shown} - an R2 in log space is not the same claim as an R2 in {}",
                    if target_unit.is_empty() { "the target's own unit".into() } else { target_unit.clone() },
                ));
                metrics["target_transform"] = serde_json::json!(transform);
                metrics["metric_space"] = serde_json::json!(shown);
            }
            // SB-MLA-009. Built here, stored in the metrics that go into the model record, and put
            // on every curve this run writes — so the apply path can copy it rather than re-derive
            // it, and one definition serves both.
            let blind = supervised.then(|| blind_record(&metrics, split.as_ref(), &req.task));
            if let Some(b) = &blind {
                metrics["blind"] = b.clone();
            }
            // Keep the fit as an artifact, BEFORE the curves are written (SB-MLA-006).
            //
            // This used to run after the well loop, so a storage problem here could not cost the
            // predictions. It still cannot: every failure below is a NOTE, never a return, and the
            // curves are written either way. What the old ordering did cost was the provenance -
            // the model id did not exist yet when each log set was created, so a curve could not
            // name the model that made it. The asymmetry was backwards: the apply path, the cheap
            // case where the model is already named, recorded it, while the fit path - whose
            // configuration is by far the harder one to reconstruct - did not.
            let (mut model_id, mut model_name) = (None, None);
            if let Some(name) = save_name.as_ref().filter(|_| refused.is_none()) {
                if model_blob.is_empty() {
                    let why = metrics
                        .get("model_save_error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("the Python side returned no model (is joblib installed?)");
                    notes.push(format!("the model was NOT saved: {why}"));
                } else {
                    let trained_on: Vec<String> = fitted
                        .iter()
                        .map(|id| {
                            conn.query_row(
                                "SELECT well_name FROM wells WHERE well_id = ?1",
                                duckdb::params![id],
                                |r| r.get::<_, String>(0),
                            )
                            .unwrap_or_else(|_| id.clone())
                        })
                        .collect();
                    // SB-MLA-002 + SB-MLA-004. The roster is stored for the wells that actually
                    // CONTRIBUTED — a well that gave the fit nothing was not part of the training
                    // rock, and listing it with `rows: 0` beside the others would make `n_train`
                    // and the roster disagree about how many wells trained the model.
                    let training_json = serde_json::to_string(&TrainingRecord {
                        // SB-MLA-004. The mask BY NAME, or an explicit `None` — the two are
                        // different facts about the run, not a value and its absence.
                        mask_curve: mask_curve.clone(),
                        wells: roster.iter().filter(|r| r.rows > 0 && fitted.contains(&r.well_id)).cloned().collect(),
                    })
                    .ok();
                    let runtime_json = (!runtime.is_null()).then(|| runtime.to_string());
                    match crate::db::insert_ml_model(
                        &conn,
                        &crate::db::NewMlModel {
                            name,
                            task: &req.task,
                            // SB-MLA-012. The estimator that ACTUALLY ran. Where a library was
                            // missing and another was substituted, the runner reports the id it
                            // used, and storing the requested one instead would file two different
                            // methods under a single name — the model row would then not identify
                            // the estimator that produced its own curve.
                            algorithm: metrics
                                .get("algorithm_used")
                                .and_then(|v| v.as_str())
                                .unwrap_or(&req.algorithm),
                            feature_curves: &features,
                            target_curve: target.as_deref(),
                            params_json: &params_json,
                            metrics_json: &serde_json::to_string(&metrics).unwrap_or_default(),
                            trained_on: &trained_on,
                            // The rows the model was fitted on: with whole wells held blind,
                            // theirs are not, and the roster above no longer lists those wells.
                            n_train: if blind_wells.is_empty() { n_train } else { n_train - split.as_ref().map_or(0, |s| s.blind_rows) },
                            standardize: req
                                .params
                                .get("standardize")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(true),
                            note: req.model_note.as_deref(),
                            data: &model_blob,
                            train_hash: train_hash.as_deref(),
                            training_json: training_json.as_deref(),
                            runtime_json: runtime_json.as_deref(),
                            sklearn_version: (!sklearn.is_empty()).then_some(sklearn.as_str()),
                        },
                    ) {
                        Ok((id, stored)) => {
                            if &stored != name {
                                notes.push(format!(
                                    "a model named '{name}' already exists, so this one was saved as '{stored}' - retraining makes a NEW model rather than replacing the one an existing curve was made with"
                                ));
                                // SB-MLA-033. The rename already told the user there are now two
                                // models; this says whether they are two models of the same space.
                                if let Some(n) = basis_shift_note(&conn, name, &stored, &metrics, &features) {
                                    notes.push(n);
                                }
                            }
                            model_id = Some(id);
                            model_name = Some(stored);
                        }
                        Err(e) => notes.push(format!("the model was NOT saved: {e} - the curves are still written, and name the algorithm rather than a model")),
                    }
                }
            }
            (units, blind, model_id, model_name)
            };
            // The TRAINING inputs a written curve cites are the same for every well of the run, so
            // their identities are read once. Read per well, as they were, a run on W wells
            // looked each training curve up W times: with one computed curve among the inputs,
            // on a project whose computed store holds a hundred million rows, each lookup takes
            // about three seconds and a 48-well run spent 105 s on every well it wrote. The lock
            // is taken per lookup, not across them, for the reason given above (SB-MLA-062).
            let training_inputs: Vec<(String, String, String)> = {
                let own = ml_fit_ancestry_inputs(req, "", &features, &[]).len();
                ml_fit_ancestry_inputs(req, "", &features, &fitted).split_off(own)
            };
            if let Some(p) = progress {
                p.set_current(Some("Reading where the training curves came from...".into()));
            }
            let training_resolved: Result<Vec<crate::ancestry::AncestryInput>, String> = training_inputs
                .iter()
                .map(|(well, argument, curve)| {
                    let conn = db.lock().unwrap();
                    crate::ancestry::resolve_ancestry_input(&conn, well, argument, curve, req.input_set.as_deref(), None)
                })
                .collect();
            let mut start = 0usize;
            // SB-MLA-017. The set ids this run actually wrote, and whether a cancel cut it short.
            let mut written_sets: Vec<String> = Vec::new();
            let mut cancelled_wells = 0usize;
            if let Some(p) = progress {
                p.set_current(Some("Writing predictions…".into()));
            }
            for aw in &apply {
                // Cancel before this well's predictions are written. The sklearn fit upstream is a
                // blocking child process and is not interruptible, but the write-back loop is, so
                // a late Cancel at least stops the remaining wells getting curves they should not.
                if progress.map_or(false, |p| p.is_cancelled()) {
                    if let Some(p) = progress {
                        p.finish_item(&aw.well_id, crate::jobs::ItemState::Warned, Some("cancelled".into()));
                    }
                    cancelled_wells += 1;
                    wells.push(MlWellResult {
                        well_id: aw.well_id.clone(),
                        rows_predicted: 0,
                        error: Some("cancelled".into()),
                    });
                    continue;
                }
                if let Some(p) = progress {
                    p.start_item(&aw.well_id);
                }
                if let Some(e) = &aw.error {
                    if let Some(p) = progress {
                        p.finish_item(&aw.well_id, crate::jobs::ItemState::Failed, Some(e.clone()));
                    }
                    wells.push(MlWellResult { well_id: aw.well_id.clone(), rows_predicted: 0, error: Some(e.clone()) });
                    continue;
                }
                if let Some(why) = &refused {
                    if let Some(p) = progress {
                        p.finish_item(&aw.well_id, crate::jobs::ItemState::Failed, Some(why.clone()));
                    }
                    wells.push(MlWellResult { well_id: aw.well_id.clone(), rows_predicted: 0, error: Some(why.clone()) });
                    continue;
                }
                let m = aw.idx.len();
                // A well with nothing to predict is REFUSED here, before a log set is allocated
                // and before anything is written. Writing the all-NaN curve first and reporting
                // the failure afterwards is the SB-MLA-013 defect: on the log view an all-missing
                // track is indistinguishable from one that was never computed, so the failure is
                // not merely silent, it is disguised as an absence of work.
                if m == 0 {
                    let msg = no_rows_reason(aw);
                    if let Some(p) = progress {
                        p.finish_item(&aw.well_id, crate::jobs::ItemState::Failed, Some(msg.clone()));
                    }
                    wells.push(MlWellResult { well_id: aw.well_id.clone(), rows_predicted: 0, error: Some(msg) });
                    continue;
                }
                let mut curves: Vec<(String, Vec<f32>)> = Vec::with_capacity(outs.len());
                for ((suffix, values), name) in outs.iter().zip(&out_names) {
                    let mut full = vec![f32::NAN; aw.depth.len()];
                    for (j, &i) in aw.idx.iter().enumerate() {
                        full[i] = values[start + j];
                    }
                    if let Some(step) = out_step {
                        let n = block_to_step(&aw.depth, &mut full, step, output_is_class(&req.task, suffix));
                        blocks_written = blocks_written.max(n);
                    }
                    curves.push((name.clone(), full));
                }
                let refs: Vec<(&str, &[f32])> = curves.iter().map(|(n, v)| (n.as_str(), v.as_slice())).collect();
                // SB-MLA-062. Acquired HERE, per well, and dropped at the end of this iteration —
                // every prediction above was computed lock-free. On a portfolio run this is the
                // difference between the rest of the application being usable throughout and being
                // frozen until the last well is written.
                let conn = db.lock().unwrap();
                // SB-MLA-006. The model reference rides in `params_json` beside the effective
                // parameters, in the SAME shape the apply path writes, so one reader answers
                // "which model made this curve?" for both paths. `module` keeps its existing
                // `ml:<task>:<algorithm>` spelling — a curve made by a fit and a curve made by an
                // apply are different events and the catalog should keep saying which.
                //
                // Where no model was kept the reference is absent rather than empty. That IS the
                // answer for such a curve: it was made by a fit nobody preserved, and a null
                // model_id says so without inviting a lookup that must fail.
                let spec = crate::ancestry::LogSetSpec {
                    set_name: out_set.clone(),
                    module: format!("ml:{}:{}", req.task, req.algorithm),
                    // SB-MLA-009 rides in the same object as SB-MLA-006's model reference, and it
                    // rides on EVERY fit-path curve — including one whose model was not kept, since
                    // "how well does this travel" is a question about the curve, not about whether
                    // anybody saved the fit that made it.
                    params_json: {
                        let mut rec = serde_json::json!({
                            "algorithm": req.algorithm,
                            "params": params_record,
                        });
                        // SB-MLA-011. Whether THIS well trained the model or only received its
                        // predictions is the difference between an interpolation and an
                        // extrapolation, and it is the first thing a reviewer asks. It was visible
                        // only as a run-time warning, which is to say it was visible for as long as
                        // the pane stayed open; on the curve it was invisible. A well selected for
                        // training that contributed nothing is recorded as its own case rather than
                        // folded into "applied only" — the user believed it was training rock, and
                        // the record should say the fit disagreed.
                        rec["well_role"] = serde_json::json!(ml_well_role(&aw.well_id, &req.train_well_ids, &empty_train, &blind_wells));
                        rec["n_trained_wells"] = serde_json::json!(fitted.len());
                        // Which wells were held blind, by name: the count is in the blind record,
                        // and a reader of one curve cannot otherwise tell which wells it means.
                        if !blind_wells.is_empty() {
                            rec["blind_wells"] = serde_json::json!(roster
                                .iter()
                                .filter(|r| blind_wells.contains(&r.well_id))
                                .map(|r| r.well.clone())
                                .collect::<Vec<_>>());
                        }
                        rec["n_applied_wells"] = serde_json::json!(apply.len());
                        if let (Some(id), Some(nm)) = (&model_id, &model_name) {
                            rec["model_id"] = serde_json::json!(id);
                            rec["model_name"] = serde_json::json!(nm);
                        }
                        if let Some(b) = &blind {
                            rec["blind"] = b.clone();
                        }
                        if let Some(h) = &train_hash {
                            rec["train_hash"] = serde_json::json!(h);
                        }
                        serde_json::to_string(&rec).unwrap_or_else(|_| params_json.clone())
                    },
                    inputs_json: serde_json::to_string(&req.feature_curves).unwrap_or_default(),
                };
                let versioned = (|| -> Result<String, String> {
                    let mut parameters = ml_request_parameters(req)?;
                    let legacy: serde_json::Value = serde_json::from_str(&spec.params_json).map_err(|error| format!("cannot preserve ML fit provenance: {error}"))?;
                    if let (Some(target), Some(extra)) =
                        (parameters.as_object_mut(), legacy.as_object())
                    {
                    target.extend(extra.clone());
                    }
                    // This well's own inputs are resolved here; the training wells' were resolved
                    // once, before the loop, and are the same list for every well.
                    let apply_inputs = ml_fit_ancestry_inputs(req, &aw.well_id, &features, &[]);
                    let mut resolved = apply_inputs
                        .iter()
                        .map(|(well, argument, curve)| crate::ancestry::resolve_ancestry_input(&conn, well, argument, curve, req.input_set.as_deref(), None))
                        .collect::<Result<Vec<_>, String>>()?;
                    resolved.extend(training_resolved.clone()?);
                    let cited_curves: Vec<String> =
                        apply_inputs.iter().chain(training_inputs.iter()).map(|(_, _, curve)| curve.clone()).collect();
                    let outputs = refs.iter().map(|(name, _)| (*name).to_string())
                        .collect::<Vec<_>>();
                    let complete = crate::ancestry::complete_curve_run_spec_resolved(
                        &aw.well_id,
                        &out_set,
                        &spec.module,
                        &req.custody,
                        resolved,
                        &cited_curves,
                        parameters,
                        ml_zone_scope(req.interval, &req.custody),
                        &outputs,
                    )?;
                    let (set_id, _) =
                        crate::ancestry::create_complete_log_set(&conn, &aw.well_id, &complete)?;
                    crate::ancestry::write_computed_curves_with_ancestry(
                        &conn,
                        &aw.well_id,
                        &aw.depth,
                        &refs,
                        &set_id,
                    )?;
                    Ok(set_id.as_str().to_string())
                })();
                match versioned {
                    Ok(set_id) => {
                        // SB-MLA-017. Kept so a cancel arriving later can stamp the sets this run
                        // already wrote. A set that failed to write is deliberately not in here:
                        // there is nothing to qualify.
                        written_sets.push(set_id);
                        // SB-MLA-035. The unit is declared with the curve, not left to be inferred
                        // from the mnemonic later. Like the model save above, a failure here is a
                        // note rather than a return — the prediction is written either way.
                        let (class_out, plain_out): (Vec<&(String, Vec<f32>)>, Vec<&(String, Vec<f32>)>) =
                            outs.iter().partition(|(s, _)| output_is_class(&req.task, s));
                        let named = |part: &[&(String, Vec<f32>)]| -> Vec<String> {
                            part.iter().map(|(s, _)| out_name_for(&base, s, &transform)).collect()
                        };
                        if let Err(e) = declare_written(&conn, &aw.well_id, &spec.module, &named(&class_out), &named(&plain_out), &units) {
                            notes.push(format!("what the new curves are (class or quantity, and their unit) was not recorded: {e}"));
                        }
                        if let Some(p) = progress {
                            p.finish_item(&aw.well_id, crate::jobs::ItemState::Ok, None);
                        }
                        wells.push(MlWellResult {
                            well_id: aw.well_id.clone(),
                            rows_predicted: m,
                            error: None,
                        });
                    }
                    Err(e) => {
                        if let Some(p) = progress {
                            p.finish_item(&aw.well_id, crate::jobs::ItemState::Failed, Some(e.to_string()));
                        }
                        wells.push(MlWellResult {
                            well_id: aw.well_id.clone(),
                            rows_predicted: 0,
                            error: Some(e.to_string()),
                        });
                    }
                }
                start += m;
            }

            // SB-MLA-017. A partially written set is the worst artifact this pane can leave: on the
            // Wells pane it is indistinguishable from a completed run over a smaller well selection,
            // because the set name and the module string are the ones a complete run writes. So the
            // sets that DID get written say what they are.
            if cancelled_wells > 0 && !written_sets.is_empty() {
                // Its own short lock — the loop released the last one, and this is a handful of
                // UPDATEs (SB-MLA-062).
                let conn = db.lock().unwrap();
                let n = mark_cancelled_sets(&conn, &written_sets, written_sets.len(), apply.len());
                notes.push(format!(
                    "this run was CANCELLED after {} of {} well(s) - the {n} log set(s) already written are marked as coming from a cancelled run, so they are not mistaken for a complete run over fewer wells. The wells that were cut are listed above with 'cancelled'",
                    written_sets.len(),
                    apply.len()
                ));
                metrics["cancelled"] = serde_json::json!({
                    "wells_written": written_sets.len(),
                    "wells_in_scope": apply.len(),
                });
            }

            // SB-MLA-065. The other way a set ends up covering part of a field: the run FINISHED,
            // and some wells produced nothing. That is a data finding rather than a failure and it
            // is already reported per well — but only in this result panel, which is closed by the
            // time anybody reads the curve. Stamped only when the run was NOT cancelled, or the two
            // marks would both describe the same partial coverage and disagree about the reason.
            if cancelled_wells == 0 && !written_sets.is_empty() && written_sets.len() < apply.len() {
                let missing = apply.len() - written_sets.len();
                let conn = db.lock().unwrap();
                let n = mark_incomplete_sets(
                    &conn,
                    &written_sets,
                    "partial",
                    written_sets.len(),
                    apply.len(),
                    format!(
                        "this run completed but wrote {} of {} well(s); the other {missing} produced \
                         nothing - they had no usable samples or failed, and are listed by name in \
                         the run's own result. The field is covered in part",
                        written_sets.len(),
                        apply.len()
                    ),
                );
                notes.push(format!(
                    "{n} log set(s) are marked as covering part of the field: this run wrote {} of {} well(s), and the other {missing} produced nothing. Without the mark those sets read as a complete run over a smaller well selection",
                    written_sets.len(),
                    apply.len()
                ));
            }

            if let Some(step) = out_step {
                // Stated whether or not it changed anything, and the "no blocks" case is stated too:
                // a resolution setting that silently did nothing is the one a reader would go on
                // trusting. The step-draw reminder is here for the same reason `frame::block` puts
                // it in its own doc — the layout is where draw style lives, and a blocked curve
                // drawn as a line shows a gradient between two block values that nothing measured.
                notes.push(if blocks_written > 0 {
                    format!(
                        "written at {step} resolution: one value per {step}-thick interval, held across it, on each well's own depths (up to {blocks_written} blocks in a well). Set this curve's draw style to Step in the curve editor, or the log view draws a gradient between two block values that nothing measured"
                    )
                } else {
                    format!(
                        "an output resolution of {step} was asked for but no well had a live prediction to block, so the curves are at the input sampling"
                    )
                });
                metrics["output_step"] = serde_json::json!(step);
            }

            let outputs = if refused.is_some() { Vec::new() } else { out_names };
            MlResult { outputs, metrics, wells, notes, model_id, model_name, split, blind_plot, error: None }
        }
    }
}

/// A run that comes back with a whole-run error marks its job FAILED.
///
/// An ML run reports a failure inside its result, not as an `Err`, so the job wrapper saw a worker
/// that returned normally and closed the job as completed: a run refused before any well was
/// touched read "completed, clean, 0 of 48" in the Processing panel while the pane said Failed.
/// The first terminal state of a job wins, so the wrapper's own completion after this changes
/// nothing. A run with no whole-run error is left alone: its wells carry their own states.
pub(crate) fn job_result(out: MlResult, job: &crate::jobs::JobHandle) -> MlResult {
    if let Some(e) = &out.error {
        job.failed(e.clone());
    }
    out
}

/// Why a supervised run writes nothing, or `None` when it may write.
///
/// **A fit that did not converge AND answers worse than the trivial answer is refused.** Both halves
/// are needed. A fit that stopped at its iteration limit and still scores well is a usable model
/// with a caveat, and the caveat is already said; refusing it would throw away a neural network that
/// was one epoch short. A fit that FINISHED and scores badly is a finding about the data, and the
/// user is owed the curve to look at. It is the two together - the optimiser gave up, and what it
/// left is worse than answering the mean - that is not a result at all, and on a field run it used
/// to be written to every well under a job that read as clean.
///
/// The score is the most honest one the run has: blind rows, else cross-validation, else the fitted
/// rows. "Trivial" is the mean of the target for a regression (R2 below zero) and the commonest class
/// for a classifier (accuracy below that class's share of the fitted rows). A score that is not a
/// number refuses nothing.
pub(crate) fn unconverged_write_refusal(task: &str, metrics: &serde_json::Value) -> Option<String> {
    metrics.get("not_converged")?;
    let num = |k: &str| metrics.get(k).and_then(|v| v.as_f64()).filter(|v| v.is_finite());
    let fix = "Raise max iterations in the Model section, turn Standardize inputs on if it is off, or take another algorithm. The scores are kept in this result so the attempt can be read";
    match task {
        "regression" => {
            let (score, on) = num("r2_blind")
                .map(|v| (v, "the blind rows"))
                .or_else(|| num("r2_cv").map(|v| (v, "cross-validation")))
                .or_else(|| num("r2_train").map(|v| (v, "the rows it was fitted on")))?;
            (score < 0.0).then(|| format!(
                "not written: this fit stopped at its iteration limit before converging, and on {on} it scores R2 {score:.2} - below zero, which is worse than answering the mean of the measured values at every depth. A curve from it would plot like a result and is not one, so no curve was written and no model was saved. {fix}"
            ))
        }
        "classification" => {
            let (score, on) = num("accuracy_blind")
                .map(|v| (v, "the blind rows"))
                .or_else(|| num("accuracy_cv").map(|v| (v, "cross-validation")))
                .or_else(|| num("accuracy_train").map(|v| (v, "the rows it was fitted on")))?;
            let counts: Vec<f64> = metrics.get("class_counts")?.as_object()?.values().filter_map(|v| v.as_f64()).collect();
            let total: f64 = counts.iter().sum();
            let commonest = counts.iter().cloned().fold(0.0_f64, f64::max);
            if !(total > 0.0) {
                return None;
            }
            // On the blind rows the trivial answer is scored on those rows themselves, where the
            // run states it; the share of the fitted rows is the stand-in for the other two.
            let trivial = if on == "the blind rows" { num("accuracy_trivial_blind").unwrap_or(commonest / total) } else { commonest / total };
            (score < trivial).then(|| format!(
                "not written: this fit stopped at its iteration limit before converging, and on {on} it is right at {:.0} % of the depths, where answering the commonest class everywhere is right at {:.0} %. A curve from it would plot like a result and is not one, so no curve was written and no model was saved. {fix}",
                score * 100.0,
                trivial * 100.0
            ))
        }
        _ => None,
    }
}

/// SB-MLA-017 — stamps the log sets a cancelled run DID write with the fact that it was cancelled.
///
/// Returns how many sets were successfully marked, which is not always `set_ids.len()`: this runs
/// after the curves are already stored, so a failure here must cost the mark, never the work.
///
/// **Written after the fact, and that is not the objection it looks like.** Marking a curve's run
/// record months later to describe a separate event — a model deleted in a different session — would
/// be rewriting history, which is why `ml_provenance` derives that case at read time instead. A
/// cancellation is not a separate event: it is how THIS run ended, and the run record is not complete
/// until the run is. Stamping it here finishes the record rather than revising it.
fn mark_cancelled_sets(conn: &Connection, set_ids: &[String], written: usize, in_scope: usize) -> usize {
    mark_incomplete_sets(
        conn,
        set_ids,
        "cancelled",
        written,
        in_scope,
        format!(
            "this run was cancelled after {written} of {in_scope} well(s); the field is covered in \
             part, and the wells missing this set were cut, not excluded"
        ),
    )
}

/// SB-MLA-065 — the same stamp for a run that FINISHED without covering every well.
///
/// Cancellation was already recorded (`SB-MLA-017`); this is the other way a set ends up on part of
/// a field. A run over eighty wells where twelve carried no usable samples completes normally, says
/// so in the result panel, and leaves sixty-eight sets that are indistinguishable from a complete
/// run over a smaller selection — because the set name and module string are the ones a complete
/// run writes. The panel is closed by the time anyone reads the curve; the curve outlives the
/// report of how it was made.
///
/// Deliberately the SAME carrier as the cancelled mark rather than a new column. Two mechanisms
/// recording "this set does not cover the field" is two places for a reader to have to look, and
/// one of them will eventually not be updated.
fn mark_incomplete_sets(
    conn: &Connection,
    set_ids: &[String],
    key: &str,
    written: usize,
    in_scope: usize,
    note: String,
) -> usize {
    let mut done = 0usize;
    for set_id in set_ids {
        let current: Option<String> = conn
            .query_row("SELECT params_json FROM log_sets WHERE set_id = ?1", duckdb::params![set_id], |r| r.get(0))
            .ok()
            .flatten();
        let mut rec: serde_json::Value = current
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        if !rec.is_object() {
            // A params record that is not an object cannot carry the mark, and replacing it would
            // throw away whatever it was. Leave it and let the count say fewer were marked.
            continue;
        }
        rec[key] = serde_json::json!({
            "wells_written": written,
            "wells_in_scope": in_scope,
            // In words, because this object is read by a person deciding whether to deliver the
            // curve, not only by code deciding whether to show a badge.
            "note": note,
        });
        let Ok(text) = serde_json::to_string(&rec) else { continue;
        };
        if conn
            .execute("UPDATE log_sets SET params_json = ?1 WHERE set_id = ?2", duckdb::params![text, set_id])
            .is_ok()
        {
            done += 1;
        }
    }
    done
}

/// Applies a saved model to wells it has never seen. Never fits anything.
pub fn apply_ml_model(
    db: &Mutex<Connection>,
    req: &MlApplyRequest,
    progress: Option<&crate::jobs::JobHandle>,
) -> MlResult {
    if req.apply_well_ids.is_empty() {
        return fail("select at least one well to apply to");
    }
    let base = req.output_curve.trim().to_uppercase();
    if base.is_empty() {
        return fail("output curve name is empty");
    }
    let python = match crate::installation::require_session_capability(crate::installation::CAPABILITY_ML_MODELS) {
        Ok(python) => python,
        Err(refusal) => return fail(&refusal),
    };
    let mask_curve = req.mask_curve.as_deref().map(|m| m.trim().to_uppercase()).filter(|m| !m.is_empty());
    let window = req.interval;

    let (info, blob) = {
        let conn = db.lock().unwrap();
        match crate::db::get_ml_model(&conn, &req.model_id) {
            Ok(v) => v,
            Err(e) => return fail(&format!("saved model not found: {e}")),
        }
    };
    // The model's OWN feature list drives the fetch. The caller never restates it, so it cannot
    // reorder it — the ordering contract is enforced by construction here and re-checked inside
    // the artifact by the runner.
    let features = info.feature_curves.clone();
    let d = features.len();
    if d == 0 {
        return fail("this saved model records no input curves");
    }

    // ...and so does its log set, for exactly the same reason the feature ORDER does.
    //
    // Jauhar, 2026-08-07: *"user dont need to re input well, data, rerun model again to
    // propagate"*. The features were already locked to the artifact; the SET they are read from was
    // not, so a model fitted on FINAL porosity could be applied against the live store and nothing
    // anywhere would say so. That is the same class of defect as a reordered matrix — it computes,
    // it plots, and the curve is quietly a different quantity — and it was the one half of the
    // contract still taken from the caller.
    //
    // The caller may still override. What it may not do is override SILENTLY.
    let mut notes: Vec<String> = Vec::new();
    let model_set: Option<String> = training_sets(info.training_json.as_deref());
    let input_set: Option<String> = match (req.input_set.as_deref().map(str::trim).filter(|s| !s.is_empty()), &model_set) {
        // Nothing asked for, and the model remembers: use what it was fitted on.
        (None, Some(set)) => {
            notes.push(format!(
                "read from log set '{set}', the set this model was fitted on - propagating it does not need the inputs restated"
            ));
            Some(set.clone())
        }
        (Some(asked), Some(set)) if !asked.eq_ignore_ascii_case(set) => {
            notes.push(format!(
                "this model was fitted on log set '{set}' and is being applied against '{asked}'. The curves may carry the same names and different values, so its blind score does not describe this run"
            ));
            Some(asked.to_string())
        }
        (asked, _) => asked.map(str::to_string),
    };
    // ...and so does the resolution it was made to write at. The same argument again: a fit reviewed
    // as a 0.5 m answer, propagated at the input sampling, is a curve at a different vertical
    // resolution from the one that was signed off, carrying the same model's name. The model records
    // it, so the apply path does not have to be told.
    let out_step: Option<f64> = serde_json::from_str::<serde_json::Value>(&info.metrics_json)
        .ok()
        .and_then(|m| m.get("output_step").and_then(|v| v.as_f64()))
        .filter(|s| s.is_finite() && *s > 0.0);
    if let Some(step) = out_step {
        notes.push(format!(
            "written at {step} resolution, the resolution this model was fitted to write at - one value per {step}-thick interval, held across it, on each well's own depths. Set the curve's draw style to Step in the curve editor"
        ));
    }
    let mut blocks_written = 0usize;

    let mut apply: Vec<ApplyWell> = Vec::new();
    let mut x_apply: Vec<f32> = Vec::new();
    {
        let conn = db.lock().unwrap();
        let mut fetch = features.clone();
        if let Some(mk) = &mask_curve {
            fetch.push(mk.clone());
        }
        for well_id in &req.apply_well_ids {
            match fetch_curve_frame_from_set(&conn, well_id, &fetch, input_set.as_deref(), None) {
                Ok((depth, cols)) => {
                    // Name the curve that is missing. "missing input curve data" sends somebody
                    // hunting through five mnemonics; the model knows exactly which it needs.
                    let absent: Vec<&str> =
                        features.iter().filter(|f| !cols.contains_key(*f)).map(String::as_str).collect();
                    if !absent.is_empty() || depth.is_empty() {
                        let msg = if depth.is_empty() {
                            "this well has no curve data".to_string()
                        } else {
                            format!("missing input curve(s): {}", absent.join(", "))
                        };
                        apply.push(ApplyWell {
                            well_id: well_id.clone(),
                            depth,
                            idx: vec![],
                            masked: 0,
                            error: Some(msg),
                        });
                        continue;
                    }
                    let fcols: Vec<&Vec<f32>> = features.iter().filter_map(|f| cols.get(f)).collect();
                    let mcol = mask_curve.as_ref().and_then(|mk| cols.get(mk));
                    let mut idx = Vec::new();
                    let mut masked = 0usize;
                    for i in 0..depth.len() {
                        if mcol.map_or(false, |m| m[i] == 1.0) || !window.contains(depth[i]) {
                            masked += 1;
                            continue;
                        }
                        if fcols.iter().all(|c| c[i].is_finite()) {
                            for c in &fcols {
                                x_apply.push(c[i]);
                            }
                            idx.push(i);
                        }
                    }
                    apply.push(ApplyWell { well_id: well_id.clone(), depth, idx, masked, error: None });
                }
                Err(e) => apply.push(ApplyWell {
                    well_id: well_id.clone(),
                    depth: vec![],
                    idx: vec![],
                    masked: 0,
                    error: Some(e.to_string()),
                }),
            }
        }
    }

    let n_apply = x_apply.len() / d;
    if n_apply == 0 {
        return fail("no complete samples in the apply wells (every row is missing one of the model's input curves, or is masked)");
    }
    if let Some(p) = progress {
        p.set_current(Some(format!("Applying '{}' to {n_apply} samples…", info.name)));
    }

    let header = serde_json::json!({
        "d": d, "n_apply": n_apply, "model_len": blob.len(), "features": features,
    });
    let script = match ScriptFile::new("apply", &ml_apply_runner()) {
        Ok(s) => s,
        Err(e) => {
            return fail(&format!("could not write the runner to a temporary file: {e}"));
    }};
    let mut cmd = Command::new(&python);
    cmd.arg(script.path()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    hide_console(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return fail(&format!("failed to start python: {e}")),
    };
    {
        let Some(stdin) = child.stdin.as_mut() else { return fail("failed to open python stdin");
        };
        let mut write = || -> std::io::Result<()> {
            stdin.write_all(header.to_string().as_bytes())?;
            stdin.write_all(b"\n")?;
            stdin.write_all(&blob)?;
            stdin.write_all(bytemuck::cast_slice(&x_apply))
        };
        if let Err(e) = write() {
            return fail(&e.to_string());
        }
    }
    let output = match child.wait_with_output() {
        Ok(o) => o,
        Err(e) => return fail(&e.to_string()),
    };
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("applying the model failed");
        return fail(last.trim());
    }
    let Some(nl) = output.stdout.iter().position(|&b| b == b'\n') else {
        return fail("python returned no result header");
    };
    #[derive(Deserialize)]
    struct OutHeader {
        suffixes: Vec<String>,
        metrics: serde_json::Value,
        #[serde(default)]
        runtime: serde_json::Value,
    }
    let hdr: OutHeader = match serde_json::from_slice(&output.stdout[..nl]) {
        Ok(h) => h,
        Err(e) => return fail(&format!("bad apply result header: {e}")),
    };
    let body = &output.stdout[nl + 1..];
    if body.len() != hdr.suffixes.len() * n_apply * 4 {
        return fail(&format!("python returned {} result bytes, expected {}", body.len(), hdr.suffixes.len() * n_apply * 4));
    }
    let mut outs: Vec<(String, Vec<f32>)> = Vec::with_capacity(hdr.suffixes.len());
    for (i, s) in hdr.suffixes.iter().enumerate() {
        let mut vals = vec![0f32; n_apply];
        bytemuck::cast_slice_mut::<f32, u8>(&mut vals)
            .copy_from_slice(&body[i * n_apply * 4..(i + 1) * n_apply * 4]);
        outs.push((s.clone(), vals));
    }

    // The target transform is the MODEL's, as its feature order and its input transforms are: the
    // fit recorded it, and the curves written here are named and converted back exactly as the fit
    // named and converted its own. A transform this build cannot convert back is refused - written
    // as it came, it would be a logarithm under a quantity's name.
    let transform = model_target_transform(&info.metrics_json);
    if !transform.is_empty() && transform != "log10" {
        return fail(&format!(
            "this model was fitted on {transform}(target), which this build cannot convert back - nothing was written. Fit the model again with a log10 target transform, or with none"
        ));
    }
    let outs = with_back_transform(outs, &transform);
    let out_names: Vec<String> = outs.iter().map(|(s, _)| out_name_for(&base, s, &transform)).collect();
    if !transform.is_empty() {
        notes.push(format!(
            "this model was fitted on {transform}(target): {base}{LOG10_SUFFIX} is the model's own output and {base} is its back-transform, as in the run that fitted it"
        ));
    }
    let mut wells = Vec::new();
    let conn = db.lock().unwrap();
    // What each curve IS, said once for the run: the fit says the same of its own curves.
    let target_unit = info.target_curve.as_deref().and_then(|t| catalog_unit(&conn, t)).unwrap_or_default();
    let units: Vec<(String, String)> = out_names
        .iter()
        .zip(&outs)
        .filter_map(|(name, (s, _))| {
            let unit = if info.task == "regression" {
                unit_for_output(s, &transform, Some(&target_unit))
            } else {
                class_task_unit(&info.task, s)
            };
            unit.map(|u| (name.clone(), u))
        })
        .collect();
    let (class_out, plain_out): (Vec<String>, Vec<String>) = {
        let (c, p): (Vec<(&String, &(String, Vec<f32>))>, Vec<(&String, &(String, Vec<f32>))>) =
            out_names.iter().zip(&outs).partition(|(_, (s, _))| output_is_class(&info.task, s));
        (c.into_iter().map(|(n, _)| n.clone()).collect(), p.into_iter().map(|(n, _)| n.clone()).collect())
    };
    let mut start = 0usize;
    if let Some(p) = progress {
        p.set_current(Some("Writing predictions…".into()));
    }
    for aw in &apply {
        if let Some(p) = progress {
            p.start_item(&aw.well_id);
        }
        if let Some(e) = &aw.error {
            if let Some(p) = progress {
                p.finish_item(&aw.well_id, crate::jobs::ItemState::Failed, Some(e.clone()));
            }
            wells.push(MlWellResult { well_id: aw.well_id.clone(), rows_predicted: 0, error: Some(e.clone()) });
            continue;
        }
        let m = aw.idx.len();
        // Refused before anything is written — see the same guard on the fit path (SB-MLA-013).
        if m == 0 {
            let msg = no_rows_reason(aw);
            if let Some(p) = progress {
                p.finish_item(&aw.well_id, crate::jobs::ItemState::Failed, Some(msg.clone()));
            }
            wells.push(MlWellResult { well_id: aw.well_id.clone(), rows_predicted: 0, error: Some(msg) });
            continue;
        }
        let mut curves: Vec<(String, Vec<f32>)> = Vec::with_capacity(outs.len());
        for ((suffix, values), name) in outs.iter().zip(&out_names) {
            let mut full = vec![f32::NAN; aw.depth.len()];
            for (j, &i) in aw.idx.iter().enumerate() {
                full[i] = values[start + j];
            }
            if let Some(step) = out_step {
                let n = block_to_step(&aw.depth, &mut full, step, output_is_class(&info.task, suffix));
                blocks_written = blocks_written.max(n);
            }
            curves.push((name.clone(), full));
        }
        let refs: Vec<(&str, &[f32])> = curves.iter().map(|(n, v)| (n.as_str(), v.as_slice())).collect();
        // Provenance names the MODEL, not just the algorithm: "which model produced this curve"
        // is the question saving them was meant to answer.
        let spec = crate::ancestry::LogSetSpec {
            set_name: req.output_set.as_deref().map(str::trim).filter(|s| !s.is_empty())
                .unwrap_or(DEFAULT_ML_SET).to_string(),
            module: format!("ml:apply:{}", info.name),
            // SB-MLA-009 / SB-MLA-003. The blind record is COPIED from the model rather than
            // re-derived: it is a property of the fit, and this path has no fit. Copying is also
            // what keeps a curve made by applying a model saying the same thing as a curve made by
            // the run that fitted it. A model saved before either field existed carries neither,
            // and the absence is what such a model honestly has to offer.
            params_json: serde_json::to_string(&{
                let mut rec = serde_json::json!({
                    "model_id": info.model_id, "model_name": info.name,
                    "algorithm": info.algorithm, "trained_on": info.trained_on,
                });
                if let Some(h) = &info.train_hash {
                    rec["train_hash"] = serde_json::json!(h);
                }
                if let Some(b) = serde_json::from_str::<serde_json::Value>(&info.metrics_json)
                    .ok()
                    .and_then(|m| m.get("blind").cloned())
                {
                    rec["blind"] = b;
                }
                rec
            })
            .unwrap_or_default(),
            inputs_json: serde_json::to_string(&features).unwrap_or_default(),
        };
        let versioned = (|| -> Result<(), String> {
            let mut parameters = ml_request_parameters(req)?;
            let legacy: serde_json::Value = serde_json::from_str(&spec.params_json)
                .map_err(|error| format!("cannot preserve saved-model provenance: {error}"))?;
            if let (Some(target), Some(extra)) = (parameters.as_object_mut(), legacy.as_object()) {
                target.extend(extra.clone());
                // The set the inputs were READ from. Where the caller named none and the model
                // remembered its own, the record used to say "none" beside values read from the
                // model's set.
                if let Some(set) = &input_set {
                    target.insert("input_set".into(), serde_json::json!(set));
                    if req.input_set.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none() {
                        target.insert("input_set_from".into(), serde_json::json!("the saved model"));
                    }
                }
            }
            let mut inputs = features
                .iter()
                .map(|curve| {
                    (
                        aw.well_id.clone(),
                        format!("apply feature {curve}"),
                        curve.clone(),
                    )
                })
                .collect::<Vec<_>>();
            if let Some(mask) = req
                .mask_curve
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                inputs.push((aw.well_id.clone(), "apply mask".into(), mask.to_string()));
            }
            let outputs = refs
                .iter()
                .map(|(name, _)| (*name).to_string())
                .collect::<Vec<_>>();
            let complete = crate::ancestry::complete_curve_run_spec(&conn, &aw.well_id, &spec.set_name,
                &spec.module,
                &req.custody,
                &inputs,
                // The set the values were read from, which is the model's own where the caller
                // named none: the identity a run records is decided by the rule its read used.
                input_set.as_deref(),
                parameters,
                ml_zone_scope(req.interval, &req.custody),
                &outputs,
            )?;
            let (set_id, _)=
                crate::ancestry::create_complete_log_set(&conn, &aw.well_id, &complete)?;
            crate::ancestry::write_computed_curves_with_ancestry(&conn, &aw.well_id, &aw.depth, &refs, &set_id)})();
        match versioned {
            Ok(()) => {
                if let Err(e) = declare_written(&conn, &aw.well_id, &spec.module, &class_out, &plain_out, &units) {
                    notes.push(format!("what the new curves are (class or quantity, and their unit) was not recorded: {e}"));
                }
                if let Some(p) = progress {
                    p.finish_item(&aw.well_id, crate::jobs::ItemState::Ok, None);
                }
                wells.push(MlWellResult { well_id: aw.well_id.clone(), rows_predicted: m, error: None });
            }
            Err(e) => {
                if let Some(p) = progress {
                    p.finish_item(&aw.well_id, crate::jobs::ItemState::Failed, Some(e.to_string()));
                }
                wells.push(MlWellResult { well_id: aw.well_id.clone(), rows_predicted: 0, error: Some(e.to_string()) });
            }
        }
        start += m;
    }
    let mut notes = {
        let mut n = vec![format!(
            "applied the saved model '{}' ({} on {}), trained on {} well(s) - nothing was refitted",
            info.name,
            info.algorithm,
            info.target_curve.clone().unwrap_or_else(|| "-".into()),
            info.trained_on.len()
        )];
        // Which set the inputs were read from, decided above rather than by the caller.
        n.extend(notes);
        n
    };
    // SB-MLA-005 and SB-MLA-002, both checked HERE because this is the moment the artifact is
    // actually used. A warning at save time would name a runtime that had not yet diverged, and a
    // training set that is fine today can be superseded tomorrow by somebody re-running porosity.
    notes.extend(runtime_drift(info.runtime_json.as_deref(), &hdr.runtime));
    notes.extend(training_set_drift(&conn, info.training_json.as_deref()));
    MlResult {
        outputs: out_names,
        metrics: hdr.metrics,
        wells,
        notes,
        model_id: Some(info.model_id),
        model_name: Some(info.name),
        // Applying a saved model fits nothing, so there is no split to report. The split that
        // produced the model is part of the MODEL's record, not of this run.
        split: None,
        blind_plot: None,
        error: None,
    }
}

/// One python round-trip: returns (metrics, [(suffix, values-per-pooled-apply-sample)]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn exec_ml(
    python: &PathBuf,
    task: &str,
    algorithm: &str,
    params: &serde_json::Map<String, serde_json::Value>,
    d: usize,
    x_train: &[f32],
    y_train: Option<&[f32]>,
    x_apply: &[f32],
    n_apply: usize,
) -> Result<(serde_json::Value, Vec<(String, Vec<f32>)>), String> {
    exec_ml_full(
        python, task, algorithm, params, d, x_train, y_train, x_apply, n_apply, &[], &[], None,
        None, &[], &NormBasis::Data,
    )
    .map(|r| (r.metrics, r.outs))
}

/// What one fitting subprocess returned. A named struct rather than the 4-tuple this used to be:
/// SB-MLA-005 adds a fifth member, and a five-element tuple of two JSON values and two strings is a
/// transposition waiting to happen at the one call site that has to get provenance right.
pub(crate) struct MlRun {
    pub metrics: serde_json::Value,
    /// The runner's picture of the blind score, as it sent it. Never part of `metrics`: the metrics
    /// are stored with the model and with every curve, and this is a diagnostic for the screen.
    pub blind_plot: Option<serde_json::Value>,
    pub outs: Vec<(String, Vec<f32>)>,
    pub model_blob: Vec<u8>,
    /// Kept separate from `runtime` because it is stored in its own column and was there first.
    pub sklearn: String,
    /// SB-MLA-005 — the interpreter and libraries that actually ran this fit.
    pub runtime: serde_json::Value,
}

/// What a named input set turned out to be, for the wells the model learned from.
///
/// "Set" names two stores, and the run treats them differently. A **log set** is a version of an
/// interpretation (RAW / EDIT / FINAL, written by a module run): a curve it wrote is read from
/// that version. An **imported set** is a delivery of measured curves, named in the LAS wizard:
/// the run then works on the delivery's OWN depths and takes every curve the delivery holds from
/// it. A well with neither falls back to the current values, which is a silent change of
/// provenance for that well and is named.
///
/// This note used to say an imported set "does not need choosing here" and that the rows were
/// "the ones you wanted either way". That stopped being true when a run on an imported set began
/// reading that set's own depths and its own copy of a curve: on a field run the choice decided
/// whether TVDSS came from the delivery or from the survey, and whether 278 or 259 thousand rows
/// were fitted. So an imported set is now SAID to have been read as one.
///
/// Nothing to say, and `None`, when every well carries a log set of the name.
fn ml_set_note(set: &str, missing: &[&str], total: usize, imported: usize) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if imported > 0 {
        parts.push(format!(
            "'{set}' is an IMPORTED set (a delivery) in {imported} of {total} training well(s): there the run worked on that set's own depths and read every curve the set holds from it, and any other curve from the current values."
        ));
    }
    if !missing.is_empty() {
        parts.push(format!(
            "{} of {total} training well(s) have no log set and no imported set named '{set}', so their rows were read from the CURRENT store instead: {}.",
            missing.len(),
            missing.join(", "),
        ));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// How many bins the mode is read off.
///
/// A mode on continuous data has no meaning without a binning, and the two sides of a split must
/// share ONE binning or their modes are not comparable — so both are histogrammed over their
/// COMBINED range at this resolution. 64 is a display resolution rather than a fitted number: fine
/// enough to separate a sand mode from a shale mode in a GR distribution, coarse enough that a few
/// hundred samples still fill a bin.
const BALANCE_MODE_BINS: usize = 64;

/// One side of the split, described as a whole distribution rather than a centre and a width.
///
/// `lo`/`hi` are the COMBINED range of both sides, passed in so the mode is read off the same
/// binning on each — a mode from two different binnings is not a comparison.
fn balance_shape(values: &[f32], lo: f32, hi: f32) -> serde_json::Value {
    let n = values.len();
    if n == 0 {
        return serde_json::json!({ "n": 0 });
    }
    let mean = values.iter().map(|&v| v as f64).sum::<f64>() / n as f64;
    let m2 = values.iter().map(|&v| (v as f64 - mean).powi(2)).sum::<f64>() / n as f64;
    let m3 = values.iter().map(|&v| (v as f64 - mean).powi(3)).sum::<f64>() / n as f64;
    let sd = m2.sqrt();
    // Fisher-Pearson g1, the population form - the same one `scipy.stats.skew` returns by default,
    // so a user checking this against scipy gets the same number. Zero rather than NaN on a
    // constant curve: a curve with no spread has no asymmetry, which is a fact, not a gap.
    let skew = if m2 > 0.0 { m3 / m2.powf(1.5) } else { 0.0 };
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mode = if hi > lo {
        let counts = crate::distribution::histogram(values, lo, hi, BALANCE_MODE_BINS);
        let top = counts.iter().enumerate().max_by_key(|(_, &c)| c).map(|(i, _)| i).unwrap_or(0);
        lo as f64 + (top as f64 + 0.5) * (hi - lo) as f64 / BALANCE_MODE_BINS as f64
    } else {
        lo as f64
    };
    serde_json::json!({
        "n": n,
        "mean": mean,
        "sd": sd,
        "p10": crate::distribution::percentile(&sorted, 10.0) as f64,
        "p50": crate::distribution::percentile(&sorted, 50.0) as f64,
        "p90": crate::distribution::percentile(&sorted, 90.0) as f64,
        "mode": mode,
        "skew": skew,
    })
}

/// The evidence for "the blind wells look like the wells that were fitted", as a whole SHAPE.
///
/// Mean and standard deviation cannot answer it between them. Two sets can share both and still be
/// a unimodal clean sand on one side and a bimodal sand-shale pair on the other, or differ entirely
/// in which tail is long. A draw that matches in the centre and diverges at P10, at its mode or in
/// its skew produces a blind score that is a statement about a different rock population — and
/// nothing downstream can tell, because the score is one number.
///
/// This is why it is worth the columns: a whole-well hold-out on a handful of wells is a lottery
/// (measured on a real five-well set, the ten possible 2-well draws spanned 0.64 R²), and the
/// balance table is the only place the user can see which ticket they drew.
///
/// **Reported, never judged.** There is no threshold here on purpose — the `facies_tie` rule. What
/// counts as too different depends on how much the field actually varies, which is the
/// interpreter's knowledge and not SandiBumi's. What ships is both sides' shape and the centre
/// shift expressed in FIT standard deviations, which is the one form comparable across curves that
/// are in different units.
///
/// Computed HERE rather than in the runner, on `distribution.rs`, because that module is already
/// the shared statistics core and a third implementation in Python is exactly the drift this repo
/// keeps warning about. Doing it in Rust is also what lets the feature curves be NAMED: the runner
/// only receives names when a model is being saved, so the old table read `x0`, `x1`, `x2`.
/// What a clustering run actually found: one entry per cluster, in the curves' OWN units.
///
/// **In Rust, not the runner**, for the same reason `balance_table` below is: the subprocess is only
/// told the curve names when a model is being saved, which for an unsupervised task never happens —
/// so a table built there would be headed `x0`, `x1`, `x2`. Everything needed is on this side: the
/// names, the raw apply matrix, and the labels the run just produced. It also keeps
/// [`crate::distribution::percentile`] as the product's ONE percentile definition rather than
/// growing a second one in numpy that agrees with it until somebody changes one of them.
///
/// **`x_apply`, so the numbers are in the curves' own units.** The run standardises before it
/// clusters, and the standardised matrix is what is in hand at the moment the runner would report
/// this. A table of z-scores looks like perfectly reasonable numbers and cannot be checked against a
/// cutoff, a chartbook or another well — which is every use it has.
///
/// **Rejected and never-evaluated samples are both left out of every column.** A sample the
/// algorithm refused is a finding about that rock and belongs in the reject count; averaged into a
/// cluster it was refused from, it would move that cluster's mean toward rock that is not in it.
fn cluster_table(
    feature_names: &[String],
    d: usize,
    x_apply: &[f32],
    labels: &[f32],
) -> Vec<serde_json::Value> {
    if d == 0 || feature_names.len() != d || labels.is_empty() {
        return Vec::new();
    }
    let r4 = |x: f64| (x * 1e4).round() / 1e4;

    let mut ids: Vec<i64> =
        labels.iter().filter(|v| v.is_finite() && **v >= 0.0).map(|v| v.round() as i64).collect();
    ids.sort_unstable();
    ids.dedup();

    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let rows: Vec<usize> = labels
            .iter()
            .enumerate()
            .filter(|(_, v)| v.is_finite() && **v >= 0.0 && v.round() as i64 == id)
            .map(|(i, _)| i)
            .collect();
        let mut curves = serde_json::Map::new();
        for (j, name) in feature_names.iter().enumerate() {
            let mut vals: Vec<f32> = rows
                .iter()
                .filter_map(|&i| x_apply.get(i * d + j).copied())
                .filter(|v| v.is_finite())
                .collect();
            if vals.is_empty() {
                continue;
            }
            let n = vals.len() as f64;
            let mean = vals.iter().map(|v| *v as f64).sum::<f64>() / n;
            let var = vals.iter().map(|v| (*v as f64 - mean).powi(2)).sum::<f64>() / n;
            vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            curves.insert(
                name.clone(),
                serde_json::json!({
                    "n": vals.len(),
                    "mean": r4(mean),
                    "sd": r4(var.sqrt()),
                    // The spread, and it is not decoration: a mean alone cannot tell a tight cluster
                    // from a smeared one, and that IS the merge decision. Two clusters with the same
                    // mean and no overlap are two rocks that happen to average alike; two with the
                    // same mean and overlapping ranges are one rock split in half.
                    "p10": r4(crate::distribution::percentile(&vals, 10.0) as f64),
                    "p50": r4(crate::distribution::percentile(&vals, 50.0) as f64),
                    "p90": r4(crate::distribution::percentile(&vals, 90.0) as f64),
                }),
            );
        }
        out.push(serde_json::json!({
            "cluster": id,
            "n": rows.len(),
            "curves": serde_json::Value::Object(curves),
        }));
    }
    out
}

fn balance_table(
    names: &[String],
    d: usize,
    x_train: &[f32],
    y_train: Option<&[f32]>,
    blind_mask: &[f32],
) -> Vec<serde_json::Value> {
    let n = blind_mask.len();
    if n == 0 || d == 0 || x_train.len() < n * d {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(d + 1);
    let mut push = |label: String, pick: &dyn Fn(usize) -> f32| {
        let mut fit: Vec<f32> = Vec::new();
        let mut blind: Vec<f32> = Vec::new();
        for i in 0..n {
            let v = pick(i);
            if !v.is_finite() {
                continue;
            }
            if blind_mask[i] > 0.5 { blind.push(v) } else { fit.push(v) }
        }
        if fit.is_empty() || blind.is_empty() {
            return;
        }
        let lo = fit.iter().chain(blind.iter()).copied().fold(f32::INFINITY, f32::min);
        let hi = fit.iter().chain(blind.iter()).copied().fold(f32::NEG_INFINITY, f32::max);
        let f = balance_shape(&fit, lo, hi);
        let b = balance_shape(&blind, lo, hi);
        let (fm, bm) = (f["mean"].as_f64().unwrap_or(0.0), b["mean"].as_f64().unwrap_or(0.0));
        let fsd = f["sd"].as_f64().unwrap_or(0.0);
        out.push(serde_json::json!({
            "name": label,
            // The four keys the table has always carried, kept flat and unchanged so an older
            // reader of this metric still finds what it looks for.
            "fit_mean": fm, "blind_mean": bm,
            "fit_sd": fsd, "blind_sd": b["sd"],
            "fit": f, "blind": b,
            // The centre shift in FIT standard deviations. Unitless on purpose: it is the only
            // form in which a shift in GR and a shift in TVDSS can be read off one column.
            "mean_shift_sd": if fsd > 0.0 { (bm - fm) / fsd } else { 0.0 },
        }));
    };
    for (j, name) in (0..d).map(|j| (j, names.get(j).cloned().unwrap_or_else(|| format!("x{j}")))) {
        push(name, &|i| x_train[i * d + j]);
    }
    if let Some(y) = y_train.filter(|y| y.len() >= n) {
        push("(target)".to_string(), &|i| y[i]);
    }
    out
}

/// As `exec_ml`, but when `save_features` is `Some(names)` the fitted scaler + estimator come
/// back as a joblib blob (with the scikit-learn version that wrote it, so a later load failure
/// can name the mismatch instead of being a mystery).
#[allow(clippy::too_many_arguments)]
pub(crate) fn exec_ml_full(
    python: &PathBuf,
    task: &str,
    algorithm: &str,
    params: &serde_json::Map<String, serde_json::Value>,
    d: usize,
    x_train: &[f32],
    y_train: Option<&[f32]>,
    x_apply: &[f32],
    n_apply: usize,
    // The feature curves in resolved order. Distinct from `save_features`, which is `Some` only
    // when a model is being kept — the runner is told the names only in that case, which is why
    // the balance table used to read `x0`, `x1`, `x2`. This one is always known.
    feature_names: &[String],
    // One entry per feature, already resolved to feature order by `resolve_feature_transforms`, so
    // the runner receives positions and never has to match a curve name — the same discipline the
    // ordered-feature contract and the fixed-basis limits follow, for the same reason.
    feature_transforms: &[String],
    save_features: Option<&[String]>,
    // `groups` is one well index per training row. Without it the runner has no way to hold out a
    // WELL, and every validation number it reports is a random-sample fold — see `cv_score`.
    // `blind_mask` is 1.0 for a row held out of the fit, one entry per training row; empty = no
    // split was asked for. A MASK rather than a list of wells, so that holding out whole wells and
    // drawing individual rows reach the runner as the same thing and cannot diverge there.
    groups: Option<&[f32]>,
    blind_mask: &[f32],
    // SB-MLA-033. Already resolved against the feature order by `resolve_norm_basis`, so the runner
    // receives positions and never has to match a curve name — the same discipline the ordered
    // feature contract follows, for the same reason.
    norm: &NormBasis,
) -> Result<MlRun, String> {
    let n_train = if d == 0 { 0 } else { x_train.len() / d };
    let groups = groups.filter(|g| g.len() == n_train);
    // A mask of the wrong length is dropped rather than sent: the runner reads a fixed byte count
    // from the payload, so a short one would silently shift every column after it.
    let blind_mask = if blind_mask.len() == n_train { blind_mask } else { &[][..] };
    let (norm_basis, norm_limits) = match norm {
        NormBasis::Data => ("data", vec![]),
        NormBasis::Limits(pairs) => {
            ("limits", pairs.iter().map(|&(a, b)| vec![a, b]).collect::<Vec<_>>())
        }
    };
    let header = serde_json::json!({
        "task": task, "algorithm": algorithm, "params": params,
        "d": d, "n_train": n_train, "has_target": y_train.is_some(), "n_apply": n_apply,
        "save_model": save_features.is_some(),
        "features": save_features.unwrap_or(&[]),
        "has_groups": groups.is_some(),
        "has_blind": !blind_mask.is_empty(),
        "norm_basis": norm_basis,
        "norm_limits": norm_limits,
        "feature_transforms": feature_transforms,
    });

    let script = ScriptFile::new("fit", &ml_runner())
        .map_err(|e| format!("could not write the runner to a temporary file: {e}"))?;
    let mut cmd = Command::new(python);
    cmd.arg(script.path()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    hide_console(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("failed to start python: {e}"))?;
    {
        let stdin = child.stdin.as_mut().ok_or("failed to open python stdin")?;
        stdin.write_all(header.to_string().as_bytes()).map_err(|e| e.to_string())?;
        stdin.write_all(b"\n").map_err(|e| e.to_string())?;
        stdin.write_all(bytemuck::cast_slice(x_train)).map_err(|e| e.to_string())?;
        if let Some(y) = y_train {
            stdin.write_all(bytemuck::cast_slice(y)).map_err(|e| e.to_string())?;
        }
        stdin.write_all(bytemuck::cast_slice(x_apply)).map_err(|e| e.to_string())?;
        if let Some(g) = groups {
            stdin.write_all(bytemuck::cast_slice(g)).map_err(|e| e.to_string())?;
        }
        // LAST, matching the runner's `take` order — X, y, A, groups, blind.
        if !blind_mask.is_empty() {
            stdin.write_all(bytemuck::cast_slice(blind_mask)).map_err(|e| e.to_string())?;
        }
    } // drop closes stdin

    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("python ML run failed");
        return Err(last.trim().to_string());
    }
    let nl = output.stdout.iter().position(|&b| b == b'\n').ok_or("python returned no result header")?;
    #[derive(Deserialize)]
    struct OutHeader {
        suffixes: Vec<String>,
        metrics: serde_json::Value,
        #[serde(default)]
        model_len: usize,
        #[serde(default)]
        sklearn: String,
        #[serde(default)]
        runtime: serde_json::Value,
    }
    let hdr: OutHeader =
        serde_json::from_slice(&output.stdout[..nl]).map_err(|e| format!("bad ML result header: {e}"))?;
    let body = &output.stdout[nl + 1..];
    let expect = hdr.suffixes.len() * n_apply * 4;
    if body.len() != expect + hdr.model_len {
        return Err(format!(
            "python returned {} result bytes, expected {}",
            body.len(),
            expect + hdr.model_len
        ));
    }
    let mut outs = Vec::with_capacity(hdr.suffixes.len());
    for (i, s) in hdr.suffixes.iter().enumerate() {
        let mut vals = vec![0f32; n_apply];
        bytemuck::cast_slice_mut::<f32, u8>(&mut vals).copy_from_slice(&body[i * n_apply * 4..(i + 1) * n_apply * 4]);
        outs.push((s.clone(), vals));
    }
    // The balance table is built HERE rather than in the runner, so it reaches every caller of this
    // function — the ordinary path and the per-segment coverage path — from one place, and so it
    // can name the curves the runner is not told about unless a model is being saved.
    let mut metrics = hdr.metrics;
    // Taken out HERE, the one place every caller's metrics come from, so no caller can store it.
    let blind_plot = metrics.as_object_mut().and_then(|m| m.remove("blind_plot"));
    let balance = balance_table(feature_names, d, x_train, y_train, blind_mask);
    if !balance.is_empty() {
        if let Some(obj) = metrics.as_object_mut() {
            obj.insert("split_balance".into(), serde_json::Value::Array(balance));
        }
    }
    // Same argument as the balance table directly above, and the same place for it: the runner is
    // told the curve names only when a model is being saved, which for an unsupervised task never
    // happens. Everything needed is here — the names, the raw apply matrix, and the labels the run
    // just produced.
    if task == "clustering" {
        if let Some(labels) = outs.first().map(|(_, v)| v.as_slice()) {
            let table = cluster_table(feature_names, d, x_apply, labels);
            if !table.is_empty() {
                if let Some(obj) = metrics.as_object_mut() {
                    obj.insert("cluster_stats".into(), serde_json::Value::Array(table));
                    // The curves in the RUN'S order. Each row of the table holds its curves as a
                    // JSON object, and an object's keys come back in alphabetical order, so a
                    // reader of the table alone cannot tell which curve was first - the one the
                    // cluster ids are numbered by.
                    obj.insert("cluster_curves".into(), serde_json::json!(feature_names));
                }
            }
        }
    }
    Ok(MlRun {
        metrics,
        blind_plot,
        outs,
        model_blob: body[expect..].to_vec(),
        sklearn: hdr.sklearn,
        runtime: hdr.runtime,
    })
}

// ---------------------------------------------------------------------------------------------
// Model-comparison leaderboard (Wave B item 3): evaluate algorithm x feature-subset combos with
// BLIND-WELL cross-validation (whole wells held out via GroupKFold — the plain random 5-fold in
// ML_RUNNER leaks depth correlation because adjacent samples from one well land in both folds),
// plus permutation feature importance and a confusion matrix. One python round-trip evaluates
// every combo (single sklearn import); no curves are written — this ranks approaches to pick from.
// ---------------------------------------------------------------------------------------------

const ML_EVAL_RUNNER_BODY: &str = r#"
import sys, json
import numpy as np

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(2)

header = json.loads(sys.stdin.buffer.readline().decode("utf-8"))
task = header["task"]; d = header["d"]; n = header["n_train"]
folds = int(header.get("folds", 5)); seed = int(header.get("seed", SEED_DEFAULT))
standardize = bool(header.get("standardize", True)); combos = header["combos"]
p = header.get("params") or {}
params_for = header.get("params_for")
total = n * d + n + n
raw = sys.stdin.buffer.read(4 * total)
if len(raw) != 4 * total:
    fail("truncated input stream")
X = np.frombuffer(raw, dtype=np.float32, count=n * d, offset=0).reshape(n, d).astype(np.float64)
y = np.frombuffer(raw, dtype=np.float32, count=n, offset=4 * n * d).astype(np.float64)
groups = np.frombuffer(raw, dtype=np.float32, count=n, offset=4 * (n * d + n)).astype(np.int64)

try:
    import sklearn  # noqa: F401
except ImportError:
    fail('scikit-learn is not installed for this Python - run: "%s" -m pip install scikit-learn' % sys.executable)
from sklearn.preprocessing import StandardScaler
from sklearn.model_selection import GroupKFold, KFold
from sklearn.inspection import permutation_importance
from sklearn.metrics import r2_score, accuracy_score, f1_score, confusion_matrix
# A candidate whose optimiser GAVE UP is not a candidate that merely lost, and the leaderboard
# cannot tell them apart from the score. Counted per row and per fold, because "it failed in one
# well of five" and "it never converged anywhere" are different findings about the same model.
import warnings as _warnings
try:
    from sklearn.exceptions import ConvergenceWarning
except ImportError:
    ConvergenceWarning = None

# Nothing is standardized here. A transform fitted before the split has seen the held-out well,
# so every score reported as blind is optimistic by construction (SB-MLA-028). The scalers are
# fitted per fold, on the fold's training rows only, further down.

# The estimator a leaderboard row scores is built by the SAME build_model the training run calls,
# from the SAME parameter map (SB-MLA-026). A row must describe the model the user will actually fit.
def make_model(algo):
    return build_model(task, algo, p if algo == params_for else {}, seed, n)[0]

ng = int(len(np.unique(groups)))
use_group = ng >= 2
nsplits = min(folds, ng) if use_group else min(folds, n)
nsplits = max(2, nsplits)
splitter = GroupKFold(n_splits=nsplits) if use_group else KFold(n_splits=nsplits, shuffle=True, random_state=seed)
SP = list(splitter.split(X, y, groups)) if use_group else list(splitter.split(X, y))

# One scaler per fold, fitted on that fold's TRAINING rows and on nothing else.
# StandardScaler is per-column, so a single fit over every column serves every feature subset:
# subselecting standardized columns == standardizing the subset. That commutation is why this is
# one fit per fold rather than one per (fold x subset). It is not a licence to fit outside the
# fold - the rows are what must not leak, and the rows are what this restricts.
SC = []
for tr, te in SP:
    if standardize:
        s = StandardScaler().fit(X[tr])
        SC.append((s.mean_, s.scale_))
    else:
        SC.append((None, None))

def fold_xy(k, fidx):
    tr, te = SP[k]
    a = X[tr][:, fidx]; b = X[te][:, fidx]
    mu, sd = SC[k]
    if mu is not None:
        a = (a - mu[fidx]) / sd[fidx]
        b = (b - mu[fidx]) / sd[fidx]
    return tr, te, a, b

clf = task == "classification"
if clf:
    whole_number_refusal(y)
yt = y.astype(int) if clf else y
if clf:
    one_class_refusal(yt)
labels = sorted(int(v) for v in np.unique(yt)) if clf else None
scoring = "accuracy" if clf else "r2"

# Rows carried back for the predicted-vs-actual crossplot. Every point is an OUT-OF-FOLD
# prediction - made by a model that did not see that row - so the picture answers the same
# question the score does. A crossplot of fitted values would look better and mean nothing.
#
# Sampled EVENLY over the pooled row order rather than taking the first N: the rows are ordered
# well by well, so the first N would be one or two wells and the picture would describe them
# instead of the field. This is also what keeps the payload a bounded diagnostic rather than the
# curve data rule 3 is about - the cap is the reason it is not that.
CROSSPLOT_MAX = 2000
_step = max(1, int(np.ceil(n / float(CROSSPLOT_MAX))))
XP = np.arange(0, n, _step)[:CROSSPLOT_MAX]

def _finite(a):
    # NaN is not valid JSON, and serde rejects what Python's json emits for it. A row no fold
    # could predict comes back as null, which is the honest value: not zero, not omitted.
    return [None if not np.isfinite(v) else round(float(v), 6) for v in a]

rows = []
for combo in combos:
    algo = combo["algorithm"]; fidx = combo["feat_idx"]
    oof = np.full(n, np.nan)
    fold_scores = []
    fold_imps = []
    n_unconverged = 0
    conv_detail = ""
    err = None
    try:
        for k in range(len(SP)):
            m = make_model(algo)
            if m is None:
                err = "unknown algorithm '" + str(algo) + "'"; break
            tr, te, Xtr, Xte = fold_xy(k, fidx)
            with _warnings.catch_warnings(record=True) as caught:
                _warnings.simplefilter("always")
                m.fit(Xtr, yt[tr])
            for w in caught:
                if ConvergenceWarning is not None and issubclass(w.category, ConvergenceWarning):
                    n_unconverged += 1
                    conv_detail = " ".join(str(w.message).split())[:400]
                    break
            pred = m.predict(Xte)
            oof[te] = pred
            fold_scores.append(accuracy_score(yt[te], pred.astype(int)) if clf else r2_score(y[te], pred))
            # Importance is measured on the SAME held-out rows the score is, by the SAME model.
            # Permuting a column of the training data would report how much the model leaned on a
            # feature to memorize, not how much that feature carried to a well it had never seen -
            # and the two numbers sit in one leaderboard row, so they must answer one question.
            try:
                pi = permutation_importance(m, Xte, yt[te], n_repeats=5,
                                            random_state=seed, scoring=scoring)
                fold_imps.append(np.asarray(pi.importances_mean, dtype=np.float64))
            except Exception:
                pass
    except Exception as e:
        err = str(e)
    if err is not None:
        rows.append({"algorithm": algo, "feat_idx": fidx, "error": err})
        continue
    # TWO scores, because they are two different questions, and this row used to print one's
    # centre with the other's spread.
    #
    # `score` is the MEAN of the per-fold scores, each computed against its own held-out well -
    # the same estimator `run_ml` reports as `r2_cv`, so a model does not change value between
    # the table it was picked FROM and the run it was picked FOR. It is what `score_std` is the
    # spread of, so the "+/-" now qualifies the number in front of it.
    #
    # `<metric>_pooled_oof` is one score over every out-of-fold prediction at once, against the
    # GLOBAL mean. For R2 that is systematically HIGHER whenever the wells differ in level,
    # because between-well contrast sits in its denominator as variance the model is credited
    # with explaining - measured at +0.11 R2 on a five-well set whose per-well mean was 0.22.
    # Neither is wrong: pooled answers "how good is the field-wide curve", the mean of folds
    # answers "what will the NEXT well score". Both ship, each under its own name.
    metrics = {}
    if clf:
        oofi = oof.astype(int)
        score = float(np.mean(fold_scores)) if fold_scores else float("nan")
        pooled = float(accuracy_score(yt, oofi))
        metrics["macro_f1"] = float(f1_score(yt, oofi, average="macro", zero_division=0))
        conf = confusion_matrix(yt, oofi, labels=labels).tolist()
        labs = labels
    else:
        score = float(np.mean(fold_scores)) if fold_scores else float("nan")
        pooled = float(r2_score(y, oof))
        metrics["rmse"] = float(np.sqrt(np.mean((y - oof) ** 2)))
        conf = None; labs = None
    imp = [float("nan")] * len(fidx)
    imp_std = [float("nan")] * len(fidx)
    if fold_imps:
        M = np.vstack(fold_imps)
        imp = [float(v) for v in M.mean(axis=0)]
        # Spread ACROSS FOLDS, not across permutation repeats: it says whether a feature carried
        # to every held-out well or only to one. A mean of 0.30 +/- 0.28 is a different finding
        # from 0.30 +/- 0.02, and only the second one names a predictor.
        imp_std = [float(v) for v in M.std(axis=0)] if M.shape[0] > 1 else [0.0] * len(fidx)
    rows.append({"algorithm": algo, "feat_idx": fidx, "score": score,
                 "score_std": float(np.std(fold_scores)), "score_pooled": pooled,
                 "n_score_folds": int(len(fold_scores)),
                 "n_unconverged": int(n_unconverged), "converge_note": conv_detail,
                 "metrics": metrics,
                 "importances": imp, "importances_std": imp_std,
                 "n_imp_folds": int(len(fold_imps)), "confusion": conf, "labels": labs,
                 "blind_pred": _finite(oof[XP])})

# The actual values and the well each sampled row came from are the SAME for every model, so they
# ride once at the top rather than being repeated per row: fifteen copies of one column is fifteen
# chances for a reader to wonder which is authoritative.
out = {"rows": rows, "n_groups": ng, "n_splits": int(nsplits),
       "blind_actual": _finite(y[XP]), "blind_group": [int(v) for v in groups[XP]],
       "blind_sampled": int(len(XP)), "blind_total": int(n),
       "cv": "blind-well GroupKFold" if use_group else "random KFold"}
sys.stdout.buffer.write((json.dumps(out) + "\n").encode("utf-8"))
"#;

#[derive(Debug, Clone, Deserialize)]
pub struct MlEvalRequest {
    /// Read the feature and target curves from THIS log set (see [`MlRequest::input_set`]). A
    /// leaderboard scored against a different version of the same curves is not comparable with
    /// the run it is meant to inform.
    #[serde(default)]
    pub input_set: Option<String>,
    /// "regression" | "classification" (supervised only — the leaderboard needs a target).
    pub task: String,
    pub feature_curves: Vec<String>,
    pub target_curve: String,
    pub train_well_ids: Vec<String>,
    /// Algorithm ids to compare (same ids as the training runner); empty → nothing to do.
    pub algorithms: Vec<String>,
    /// The SAME hyperparameter map the training run will be given. Without it the leaderboard
    /// ranked every candidate at its defaults, so a user who set `degree = 3` or `n_estimators`
    /// chose from a table describing models they were not about to fit (SB-MLA-026).
    #[serde(default)]
    pub params: serde_json::Map<String, serde_json::Value>,
    /// Which algorithm `params` belongs to. The dialog holds one algorithm's settings at a time, so
    /// the map is applied to that row and every other row is scored at its defaults — which is what
    /// the run would fit for them, since the user has configured nothing else. Applied to all rows
    /// instead, an `C` set for SVR would silently re-rank logistic regression against a value
    /// nobody chose for it. `None` → every row at defaults.
    #[serde(default)]
    pub params_for: Option<String>,
    /// Feature subsets to try (each a subset of feature_curves by name); empty → the full set only.
    #[serde(default)]
    pub subsets: Vec<Vec<String>>,
    /// Score EVERY non-empty combination of `feature_curves` instead of the listed `subsets`.
    ///
    /// The question this answers is not "which model is best" but "which curves do I actually need",
    /// which is what decides whether the next well runs a tool. Overrides `subsets` when set —
    /// enumerating and then intersecting with a hand-written list would answer neither question.
    #[serde(default)]
    pub enumerate_subsets: bool,
    #[serde(default)]
    pub standardize: bool,
    #[serde(default)]
    pub seed: Option<i64>,
    #[serde(default)]
    pub folds: Option<usize>,
    /// Optional flag curve: samples where the mask == 1.0 are excluded from the pooled CV set, so
    /// the leaderboard scores the same (unmasked) population the real ML run trains on.
    #[serde(default)]
    pub mask_curve: Option<String>,
    /// Score the candidates in a TRANSFORMED target space — the same [`MlRequest::target_transform`]
    /// the run will be given. A leaderboard is only worth reading if it ranks the model the run will
    /// fit, and a model fitted on log10(k) is a different model from one fitted on k: in linear
    /// space an R2 over four decades of permeability is dominated by the few highest values, so the
    /// winner there is routinely not the winner in log space.
    #[serde(default)]
    pub target_transform: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct MlEvalRow {
    pub algorithm: String,
    pub features: Vec<String>,
    /// The MEAN of the per-fold scores — each fold scored against its own held-out well.
    ///
    /// This is the same estimator [`run_ml`] reports as `r2_cv`, deliberately: a model must not
    /// change value between the table it was chosen FROM and the run it was chosen FOR. It is also
    /// the number [`Self::score_std`] is the spread of, which was the defect — the row used to
    /// print the POOLED score's centre with this one's spread, so "0.327 ± 0.094" described a
    /// typical well that actually scored 0.216.
    pub score: Option<f64>,
    /// Spread of the per-fold scores. Qualifies [`Self::score`] and nothing else.
    pub score_std: Option<f64>,
    /// One score over every out-of-fold prediction at once, against the GLOBAL mean.
    ///
    /// Kept because it answers a real question — "how good is the field-wide curve?" — but it is
    /// not the one a leaderboard is read for. For R² it runs systematically HIGHER than the mean of
    /// folds whenever the wells differ in level, because between-well contrast sits in its
    /// denominator as variance the model gets credit for explaining. Measured at +0.11 R² on a
    /// five-well set. Ranking is by [`Self::score`], so the order answers "what will the next well
    /// score" rather than flattering models that merely spread the field's own contrast.
    #[serde(default)]
    pub score_pooled: Option<f64>,
    /// How many folds [`Self::score`] and [`Self::score_std`] are computed over. Below the run's
    /// `n_splits`, some fold produced no score, and the mean is over fewer wells than it appears.
    #[serde(default)]
    pub n_score_folds: usize,
    /// Folds in which the optimiser hit its iteration limit instead of converging.
    ///
    /// A candidate that GAVE UP is not a candidate that merely lost, and the score cannot tell them
    /// apart — an MLP that never converged returned −50 R² on real data and sat in the table looking
    /// like a model that had simply done badly. Counted per fold rather than as a flag, because
    /// "it failed in one well of five" and "it never converged anywhere" are different findings.
    #[serde(default)]
    pub n_unconverged: usize,
    /// scikit-learn's own words for the last such warning, so the fix it suggests is not lost.
    #[serde(default)]
    pub converge_note: String,
    pub metrics: serde_json::Value,
    /// Permutation importance, measured on each fold's HELD-OUT rows by the model that fold fitted,
    /// then averaged. It answers the same question `score` does — what carried to a well the model
    /// had not seen — so the two can be read in one row.
    pub importances: Vec<f64>,
    /// Spread of `importances` ACROSS FOLDS. A feature that matters in one well and nowhere else
    /// has a large one, and is not a predictor however high its mean.
    pub importances_std: Vec<f64>,
    /// How many folds contributed an importance measurement. Below `n_splits`, some fold could not
    /// be permuted (a single-class or single-sample held-out partition), and the mean is over fewer
    /// wells than the score is.
    pub n_imp_folds: usize,
    pub confusion: Option<Vec<Vec<i64>>>,
    pub labels: Option<Vec<i64>>,
    /// SB-MLA-027 — this model's OUT-OF-FOLD prediction for each sampled row, aligned position for
    /// position with [`MlEvalResult::blind_actual`].
    ///
    /// Out-of-fold, so every point was predicted by a model that had not seen that row: the picture
    /// answers the same question the score does. A crossplot of fitted values would look better and
    /// say nothing. `None` where no fold could predict that row — never zero, which is a value.
    pub blind_pred: Vec<Option<f64>>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct MlEvalResult {
    pub rows: Vec<MlEvalRow>,
    pub n_train: usize,
    pub n_groups: usize,
    pub cv: String,
    pub n_splits: usize,
    /// What [`MlEvalRow::score`] and [`MlEvalRow::score_pooled`] each are, in one sentence, carried
    /// ONCE because it is the same for every row. Shipped from here rather than written into the
    /// renderer so the table cannot describe the numbers differently from the code that made them.
    #[serde(default)]
    pub score_protocol: String,
    pub note: Option<String>,
    /// Echo of the request's `params_for`: which row was scored with the user's own settings. The
    /// requirement is that the leaderboard says so rather than presenting a mixed table cleanly —
    /// every other row is at library defaults, and a reader cannot tell by looking.
    pub params_for: Option<String>,
    /// The measured value at each sampled row — the x-axis of every model's crossplot.
    ///
    /// Carried ONCE rather than per row because it is the same column for every model: fifteen
    /// copies of one truth is fifteen chances for a reader to wonder which is authoritative, and
    /// one place to get an alignment wrong instead of fifteen.
    pub blind_actual: Vec<Option<f64>>,
    /// Which well each sampled row came from, BY NAME. A crossplot coloured by well is how an
    /// interpreter sees that a model is carried by two wells and fails on the third — the aggregate
    /// R² above it cannot show that, and it is the reading that decides whether the curve ships.
    pub blind_well: Vec<String>,
    /// How many rows the picture is drawn from, and how many there were. Stated because the sample
    /// is capped: a scatter that silently showed 2,000 of 60,000 points would read as all of them,
    /// and density is the first thing anybody judges from a crossplot.
    pub blind_sampled: usize,
    pub blind_total: usize,
    /// What each input curve is worth, measured by dropping it — see [`CurveValue`]. Empty unless
    /// at least two curve combinations were scored, because with one there is nothing to compare.
    #[serde(default)]
    pub curve_value: Vec<CurveValue>,
    pub error: Option<String>,
}

fn eval_fail(msg: &str) -> MlEvalResult {
    MlEvalResult {
        rows: vec![],
        n_train: 0,
        n_groups: 0,
        cv: String::new(),
        n_splits: 0,
        score_protocol: String::new(),
        note: None,
        params_for: None,
        blind_actual: vec![],
        blind_well: vec![],
        blind_sampled: 0,
        blind_total: 0,
        curve_value: vec![],
        error: Some(msg.to_string()),
    }
}

/// Cap on total (algorithm x subset) combos evaluated in one leaderboard run — a full-subset
/// sweep over many curves would otherwise fit thousands of models. Excess is dropped with a note.
const MAX_COMBOS: usize = 80;

/// Every non-empty subset of `d` features, LARGEST FIRST, stopping at `cap`.
///
/// **Order is the whole design.** There are 2^d − 1 of these and a cap is unavoidable, so what
/// matters is which ones a cap drops. Largest-first means it drops the smallest — and it guarantees
/// that the full set and every drop-one set come first, which are exactly the runs
/// [`curve_values`] needs to say what each curve is worth. Enumerated in bit order instead, a cap
/// would drop an arbitrary scatter and leave some curve never scored against a run without it,
/// with nothing in the table showing which.
fn subsets_largest_first(d: usize, cap: usize) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    if d == 0 || cap == 0 {
        return out;
    }
    for size in (1..=d).rev() {
        let mut idx: Vec<usize> = (0..size).collect();
        loop {
            out.push(idx.clone());
            if out.len() >= cap {
                return out;
            }
            // Next combination in lexicographic order: advance the rightmost index that still has
            // room, then repack everything after it tight against it.
            let mut i = size;
            let mut advanced = false;
            while i > 0 {
                i -= 1;
                if idx[i] < d - size + i {
                    idx[i] += 1;
                    for j in (i + 1)..size {
                        idx[j] = idx[j - 1] + 1;
                    }
                    advanced = true;
                    break;
                }
            }
            if !advanced {
                break;
            }
        }
    }
    out
}

/// What one input curve is WORTH, measured by dropping it.
///
/// A leaderboard ranks models. This ranks CURVES, which is the question that decides whether the
/// next well runs a tool — and it is a different question: a curve can be in the winning model and
/// still be worth nothing, because the model would have scored the same without it.
#[derive(Debug, Clone, Serialize)]
pub struct CurveValue {
    pub curve: String,
    /// Best blind score among scored combinations that INCLUDE this curve.
    pub best_with: Option<f64>,
    /// Best among those that EXCLUDE it. `None` where every scored combination carried it — the
    /// question was never asked, which is not the same as the answer being zero.
    pub best_without: Option<f64>,
    /// `best_with − best_without`: what having this curve buys, in the score's own units.
    pub gain: Option<f64>,
    /// Whether the single best-scoring combination overall uses it.
    pub in_best: bool,
}

/// Rank the input curves by what dropping each one costs.
///
/// **Best-with minus best-without, not the winning model's own importance.** Permutation importance
/// answers "how much does THIS model lean on this curve", which understates a curve that has a
/// stand-in: drop RHOB from a run that also has DT and a tree ensemble leans on DT instead, so
/// RHOB's importance reads low while the field would still lose nothing by not logging it. The
/// question here is what the BEST ACHIEVABLE answer loses, which is what a logging decision turns
/// on, so it is measured across whole re-fits rather than inside one.
fn curve_values(rows: &[MlEvalRow], features: &[String]) -> Vec<CurveValue> {
    let scored: Vec<(&Vec<String>, f64)> =
        rows.iter().filter_map(|r| r.score.map(|s| (&r.features, s))).collect();
    // Two combinations at minimum, or there is nothing to compare and every "value" would be an
    // artefact of having asked once.
    if scored.len() < 2 {
        return Vec::new();
    }
    let best_set: Vec<String> = scored
        .iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(f, _)| (*f).clone())
        .unwrap_or_default();

    let best_of = |keep: bool, c: &String| -> Option<f64> {
        scored
            .iter()
            .filter(|(f, _)| f.contains(c) == keep)
            .map(|(_, s)| *s)
            .max_by(f64::total_cmp)
    };

    let mut out: Vec<CurveValue> = features
        .iter()
        .map(|c| {
            let (w, wo) = (best_of(true, c), best_of(false, c));
            CurveValue {
                curve: c.clone(),
                best_with: w,
                best_without: wo,
                gain: match (w, wo) {
                    (Some(a), Some(b)) => Some(a - b),
                    _ => None,
                },
                in_best: best_set.contains(c),
            }
        })
        .collect();
    // Most valuable first — the reading is "run these, and these buy you nothing". A curve whose
    // value could not be measured sorts last rather than as if it were worth zero.
    out.sort_by(|a, b| match (a.gain, b.gain) {
        (Some(x), Some(y)) => y.total_cmp(&x),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    out
}

/// The one place the two leaderboard scores are described, shipped to the renderer so the table
/// cannot word them differently from the code that computes them.
pub(crate) const SCORE_PROTOCOL: &str =
    "Score is the MEAN of the per-well fold scores, and \u{00b1} is their spread - together they \
     answer 'what will the NEXT well score', and ranking is by that. Pooled is one score over \
     every out-of-fold row at once: it answers 'how good is the field-wide curve' and reads \
     HIGHER whenever the wells differ in level, because the contrast between wells counts as \
     variance the model is credited with explaining. Quoting one with the other's spread is how \
     a model gets cited as half again as good as it is.";

pub fn run_ml_eval(db: &Mutex<Connection>, req: &MlEvalRequest) -> MlEvalResult {
    if !matches!(req.task.as_str(), "regression" | "classification") {
        return eval_fail("the leaderboard is for supervised tasks (regression or classification)");
    }
    let features: Vec<String> =
        req.feature_curves.iter().map(|c| c.trim().to_uppercase()).filter(|c| !c.is_empty()).collect();
    if features.is_empty() {
        return eval_fail("select at least one input curve");
    }
    let target = req.target_curve.trim().to_uppercase();
    if target.is_empty() {
        return eval_fail("choose a target curve to compare against");
    }
    let mask_curve =
        req.mask_curve.as_deref().map(|m| m.trim().to_uppercase()).filter(|m| !m.is_empty());
    let algos: Vec<String> =
        req.algorithms.iter().map(|a| a.trim().to_string()).filter(|a| !a.is_empty()).collect();
    if algos.is_empty() {
        return eval_fail("no algorithms selected to compare");
    }
    if req.train_well_ids.len() < 2 {
        return eval_fail("blind-well comparison needs at least 2 training wells (whole wells are held out)");
    }
    let python = match crate::installation::require_session_capability(crate::installation::CAPABILITY_ML_MODELS) {
        Ok(python) => python,
        Err(refusal) => return eval_fail(&refusal),
    };

    // Pool complete labelled samples across the training wells, tracking each sample's well index
    // so python can hold out whole wells (GroupKFold).
    let d = features.len();
    let mut x_train: Vec<f32> = Vec::new();
    let mut y_train: Vec<f32> = Vec::new();
    let mut groups: Vec<f32> = Vec::new();
    // Names for the crossplot's per-point well label, taken here because this is where the
    // connection is held. Index-aligned with `req.train_well_ids`, which is what the runner's
    // `groups` column indexes into.
    let train_names: Vec<String>;
    {
        let conn = db.lock().unwrap();
        train_names = req.train_well_ids.iter().map(|id| well_name(&conn, id)).collect();
        let mut fetch_names = features.clone();
        fetch_names.push(target.clone());
        if let Some(mk) = &mask_curve {
            fetch_names.push(mk.clone());
        }
        for (g, well_id) in req.train_well_ids.iter().enumerate() {
            let Ok((depth, cols)) = fetch_curve_frame_from_set(&conn, well_id, &fetch_names, req.input_set.as_deref(), None) else { continue;
            };
            let Some(tv) = cols.get(&target) else { continue;
            };
            let Some(fcols) = features.iter().map(|f| cols.get(f)).collect::<Option<Vec<_>>>() else { continue;
            };
            let mcol = mask_curve.as_ref().and_then(|mk| cols.get(mk));
            for i in 0..depth.len() {
                // Exclude masked (== 1.0) samples from the CV pool, matching run_ml.
                if mcol.map_or(false, |m| m[i] == 1.0) {
                    continue;
                }
                if tv[i].is_finite() && fcols.iter().all(|c| c[i].is_finite()) {
                    for c in &fcols {
                        x_train.push(c[i]);
                    }
                    y_train.push(tv[i]);
                    groups.push(g as f32);
                }
            }
        }
    }
    // SB-MLA-035 / SB-MLA-026. The leaderboard must rank the model THE RUN WILL FIT, and a run
    // fitted on log10(target) is a different model from one fitted on the target. Rank them in the
    // untransformed space and the table is a ranking of models nobody is about to fit: on a
    // permeability spanning four decades, R2 in linear space is dominated by the handful of highest
    // values, so the winner there is routinely not the winner in log space.
    let transform = req
        .target_transform
        .as_deref()
        .map(str::trim)
        .map(str::to_lowercase)
        .filter(|t| !t.is_empty() && t != "none")
        .unwrap_or_default();
    let mut eval_note = None;
    if !transform.is_empty() {
        if req.task != "regression" {
            return eval_fail(&format!(
                "a {transform} target transform only applies to regression - a class label has no logarithm"
            ));
        }
        if transform != "log10" {
            return eval_fail(&format!("unknown target transform '{transform}' - use log10, or none"));
        }
        let dropped = apply_target_transform(&transform, d, &mut x_train, &mut y_train, &mut groups);
        if dropped > 0 {
            eval_note = Some(format!(
                "scored in {transform} space; {dropped} sample(s) of zero or less have no logarithm and were dropped"
            ));
        } else {
            eval_note = Some(format!("scored in {transform} space - these scores are not comparable with untransformed ones"));
        }
    }

    if req.task == "classification" {
        let left_out = drop_fractional_class_rows(d, &mut x_train, &mut y_train, &mut groups);
        if left_out > 0 {
            eval_note = Some(fractional_class_rows_note(left_out));
        }
    }

    let n_train = y_train.len();
    if n_train < 20 {
        return eval_fail(&format!(
            "only {n_train} labelled samples across the training wells - need at least 20 for cross-validation"
        ));
    }
    // Build the (algorithm x subset) combos as feature-index lists into `features`.
    let idx_of = |name: &str| features.iter().position(|f| f == name);
    let mut subset_idx: Vec<Vec<usize>> = Vec::new();
    let mut enum_note: Option<String> = None;
    if req.enumerate_subsets {
        // The budget is per ALGORITHM, so a two-algorithm ablation does not get half its curve
        // combinations silently chopped by the shared combo cap below — which truncates the
        // algorithm×subset list in order and would take every subset from the first algorithm and
        // almost none from the second, producing a table that looks like a comparison and is not.
        let per_algo = (MAX_COMBOS / algos.len().max(1)).max(1);
        subset_idx = subsets_largest_first(d, per_algo);
        let full = (1u64 << d.min(63)) - 1;
        if (subset_idx.len() as u64) < full {
            // Largest-first, so what a cap drops is always the SMALLEST combinations. Whether the
            // per-curve value below is still complete depends on whether the drop-one sets survived
            // — with those, every curve has been both included and excluded at least once, which is
            // exactly what the comparison needs. Said only when true: a note claiming completeness
            // it does not have is worse than the cap it is explaining.
            let complete = subset_idx.len() >= 1 + d;
            enum_note = Some(format!(
                "scored the {} largest of {full} curve combinations (cap) — the ones left out are \
                 the smallest. {}",
                subset_idx.len(),
                if complete {
                    "The full set and every drop-one set were scored, so the per-curve value is a \
                     complete comparison."
                } else {
                    "Not every drop-one set was reached, so a curve shown without a value was never \
                     scored against a run lacking it — narrow the curve list to get a full answer."
                },
            ));
        }
    } else if req.subsets.is_empty() {
        subset_idx.push((0..d).collect());
    } else {
        let mut seen: std::collections::HashSet<Vec<usize>> = std::collections::HashSet::new();
        for sub in &req.subsets {
            let mut idx: Vec<usize> =
                sub.iter().filter_map(|n| idx_of(&n.trim().to_uppercase())).collect();
            idx.sort_unstable();
            idx.dedup();
            if !idx.is_empty() && seen.insert(idx.clone()) {
                subset_idx.push(idx);
            }
        }
        if subset_idx.is_empty() {
            subset_idx.push((0..d).collect());
        }
    }
    let mut combos: Vec<(String, Vec<usize>)> = Vec::new();
    for a in &algos {
        for s in &subset_idx {
            combos.push((a.clone(), s.clone()));
        }
    }
    // Both notes matter and neither may silently replace the other: a truncated leaderboard reads
    // as "all of them", and a log-space score reads as a linear-space one.
    let mut notes: Vec<String> = eval_note.into_iter().collect();
    notes.extend(enum_note);
    if combos.len() > MAX_COMBOS {
        notes.push(format!(
            "evaluated the first {MAX_COMBOS} of {} algorithm×subset combos (cap) — narrow the algorithms or subsets",
            combos.len()
        ));
        combos.truncate(MAX_COMBOS);
    }
    let mut note = (!notes.is_empty()).then(|| notes.join(" • "));

    let seed = req.seed.unwrap_or(crate::facies::SEED_DEFAULT as i64);
    let folds = req.folds.unwrap_or(5).clamp(2, 10);
    match exec_ml_eval(&python, &req.task, d, n_train, &x_train, &y_train, &groups, &combos, req.standardize, seed, folds, &req.params, req.params_for.as_deref()) {
        Err(e) => eval_fail(&e),
        Ok(py) => {
            // `py.n_groups` is the number of wells that ACTUALLY contributed samples (masking can
            // empty a whole well), i.e. what Python used for GroupKFold — report THAT, not the
            // requested count. Warn when masking collapses it below 2, since Python then silently
            // falls back to a leaky (depth-adjacent) random KFold.
            let requested = req.train_well_ids.len();
            if py.n_groups < requested {
                let deg = if py.n_groups < 2 {
                    format!(
                        "only {} training well contributed samples after masking (of {requested}) — blind-well CV needs \u{2265}2 wells, so scores fell back to random KFold and may be optimistic",
                        py.n_groups
                    )
                } else {
                    format!(
                        "{} of {requested} training well(s) contributed no samples after masking; blind-well CV ran over the remaining {}",
                        requested - py.n_groups,
                        py.n_groups
                    )
                };
                note = Some(match note {
                    Some(existing) => format!("{existing}. {deg}"),
                    None => deg,
                });
            }
            let mut rows: Vec<MlEvalRow> = py
                .rows
                .into_iter()
                .map(|r| MlEvalRow {
                    algorithm: r.algorithm,
                    features: r.feat_idx.iter().filter_map(|&i| features.get(i).cloned()).collect(),
                    score: r.score,
                    score_std: r.score_std,
                    score_pooled: r.score_pooled,
                    n_score_folds: r.n_score_folds,
                    n_unconverged: r.n_unconverged,
                    converge_note: r.converge_note,
                    metrics: r.metrics,
                    importances: r.importances,
                    importances_std: r.importances_std,
                    n_imp_folds: r.n_imp_folds,
                    confusion: r.confusion,
                    labels: r.labels,
                    blind_pred: r.blind_pred,
                    error: r.error,
                })
                .collect();
            // Best first: successful rows by score desc, errored rows last.
            rows.sort_by(|a, b| match (a.score, b.score) {
                (Some(x), Some(y)) => y.partial_cmp(&x).unwrap_or(std::cmp::Ordering::Equal),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            });
            // A group index the runner reports but the caller's list does not cover would be a
            // bug rather than a well, so it is named as unknown rather than silently indexed.
            let blind_well: Vec<String> = py
                .blind_group
                .iter()
                .map(|&g| train_names.get(g).cloned().unwrap_or_else(|| "?".to_string()))
                .collect();
            // After the sort, so `in_best` reads the same winner the table shows.
            let curve_value = curve_values(&rows, &features);
            MlEvalResult {
                rows,
                n_train,
                n_groups: py.n_groups,
                cv: py.cv,
                n_splits: py.n_splits,
                score_protocol: SCORE_PROTOCOL.to_string(),
                note,
                params_for: req.params_for.clone(),
                blind_actual: py.blind_actual,
                blind_well,
                blind_sampled: py.blind_sampled,
                blind_total: py.blind_total,
                curve_value,
                error: None,
            }
        }
    }
}

#[derive(Deserialize)]
struct PyEvalRow {
    algorithm: String,
    feat_idx: Vec<usize>,
    #[serde(default)]
    score: Option<f64>,
    #[serde(default)]
    score_std: Option<f64>,
    #[serde(default)]
    score_pooled: Option<f64>,
    #[serde(default)]
    n_score_folds: usize,
    #[serde(default)]
    n_unconverged: usize,
    #[serde(default)]
    converge_note: String,
    #[serde(default)]
    metrics: serde_json::Value,
    #[serde(default)]
    importances: Vec<f64>,
    #[serde(default)]
    importances_std: Vec<f64>,
    #[serde(default)]
    n_imp_folds: usize,
    #[serde(default)]
    confusion: Option<Vec<Vec<i64>>>,
    #[serde(default)]
    labels: Option<Vec<i64>>,
    #[serde(default)]
    blind_pred: Vec<Option<f64>>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct PyEvalOut {
    rows: Vec<PyEvalRow>,
    n_groups: usize,
    n_splits: usize,
    cv: String,
    #[serde(default)]
    blind_actual: Vec<Option<f64>>,
    #[serde(default)]
    blind_group: Vec<usize>,
    #[serde(default)]
    blind_sampled: usize,
    #[serde(default)]
    blind_total: usize,
}

/// One python round-trip evaluating every combo. Returns parsed rows (feature INDICES; the caller
/// maps them back to names).
#[allow(clippy::too_many_arguments)]
pub(crate) fn exec_ml_eval(
    python: &PathBuf,
    task: &str,
    d: usize,
    n_train: usize,
    x_train: &[f32],
    y_train: &[f32],
    groups: &[f32],
    combos: &[(String, Vec<usize>)],
    standardize: bool,
    seed: i64,
    folds: usize,
    params: &serde_json::Map<String, serde_json::Value>,
    params_for: Option<&str>,
) -> Result<PyEvalOut, String> {
    let combos_json: Vec<serde_json::Value> = combos
        .iter()
        .map(|(a, idx)| serde_json::json!({ "algorithm": a, "feat_idx": idx }))
        .collect();
    let header = serde_json::json!({
        "task": task, "d": d, "n_train": n_train,
        "standardize": standardize, "seed": seed, "folds": folds, "combos": combos_json,
        "params": params, "params_for": params_for,
    });

    let script = ScriptFile::new("eval", &ml_eval_runner())
        .map_err(|e| format!("could not write the runner to a temporary file: {e}"))?;
    let mut cmd = Command::new(python);
    cmd.arg(script.path()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    hide_console(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("failed to start python: {e}"))?;
    {
        let stdin = child.stdin.as_mut().ok_or("failed to open python stdin")?;
        stdin.write_all(header.to_string().as_bytes()).map_err(|e| e.to_string())?;
        stdin.write_all(b"\n").map_err(|e| e.to_string())?;
        stdin.write_all(bytemuck::cast_slice(x_train)).map_err(|e| e.to_string())?;
        stdin.write_all(bytemuck::cast_slice(y_train)).map_err(|e| e.to_string())?;
        stdin.write_all(bytemuck::cast_slice(groups)).map_err(|e| e.to_string())?;
    }
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("python ML comparison failed");
        return Err(last.trim().to_string());
    }
    let nl = output.stdout.iter().position(|&b| b == b'\n').unwrap_or(output.stdout.len());
    serde_json::from_slice(&output.stdout[..nl]).map_err(|e| format!("bad ML comparison result: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Past their request-shape checks, the entry points refuse before any Python work unless the
    /// session Python carries every package the ML capability requires, so a test driving one past
    /// those checks needs exactly that.
    fn ml_can_run() -> bool {
        crate::installation::require_session_capability(crate::installation::CAPABILITY_ML_MODELS).is_ok()
    }

    fn python_with_sklearn() -> Option<PathBuf> {
        let p = find_python()?;
        let mut cmd = Command::new(&p);
        cmd.args(["-c", "import sklearn"]).stdout(Stdio::null()).stderr(Stdio::null());
        hide_console(&mut cmd);
        cmd.status().ok()?.success().then_some(p)
    }

    fn params(pairs: &[(&str, serde_json::Value)]) -> serde_json::Map<String, serde_json::Value> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    /// **SB-MLA-054.** The training frame is an exact-depth join, so a curve stored on a different
    /// sampling contributes nothing — and used to be indistinguishable, in every count the run
    /// reports, from a curve the well never had. One says "log this well and refit"; the other says
    /// "the log is there, put it on one frame". No number in the result told them apart.
    ///
    /// Pinned from both sides: the off-frame curve must be NAMED with both spacings, and a curve
    /// that genuinely is not there must NOT produce the note — otherwise the diagnostic would fire
    /// on every run with an absent optional curve and stop being read.
    #[test]
    fn a_curve_on_a_different_depth_grid_is_named_as_such_and_never_as_a_missing_curve() {
        use uuid::Uuid;
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let id = Uuid::new_v4();
        crate::db::insert_well(&conn, id, "SANDI-54", None, None, None).unwrap();
        // The well's own frame: 0.5 units.
        let n = 40usize;
        let depth: Vec<f32> = (0..n).map(|i| 2000.0 + i as f32 * 0.5).collect();
        crate::db::insert_standard_curves_as_opened_project(
            &conn,
            id,
            depth.clone(),
            vec![40.0; n],
            vec![10.0; n],
            vec![0.2; n],
            vec![2.4; n],
            vec![80.0; n],
            vec![f32::NAN; n],
        )
        .unwrap();
        let ids = id.to_string();
        // A computed curve on a DIFFERENT grid, offset so that NOT ONE depth coincides — and
        // chosen so that is provable rather than lucky. 0.0625 + 0.125i is always an odd multiple
        // of 0.0625, so it can never equal 0.5j; every value is a sum of powers of two and so is
        // exact in f32, which matters because the join compares raw bit patterns. A "realistic"
        // 0.1524 does NOT work: it rounds in f32 so that one sample lands on the frame by
        // accident, and one landed sample means the curve did contribute.
        let odd: Vec<f32> = (0..120).map(|i| 2000.0625 + i as f32 * 0.125).collect();
        let vals: Vec<f32> = odd.iter().map(|_| 1.0f32).collect();
        crate::equations::write_computed_curve(&conn, &ids, &odd, "OFFGRID", &vals).unwrap();

        let wells = vec![ids.clone()];

        // The curve exists and is unusable — say so, name it, and quote both spacings.
        let notes = frame_notes(&conn, &wells, &["OFFGRID".to_string()], None);
        assert!(!notes.is_empty(), "off-frame curve produced no note");
        let all = notes.join(" | ");
        assert!(all.contains("EXACT depth equality"), "join rule not stated: {all}");
        assert!(all.contains("OFFGRID") && all.contains("SANDI-54"), "curve/well not named: {all}");
        assert!(all.contains("0.1250") && all.contains("0.5000"), "spacings not quoted: {all}");
        assert!(all.contains("Reframe"), "no actionable fix named: {all}");

        // The other side. A curve this well simply does not carry is a MISSING curve, and must not
        // be reported as a framing problem — the fix is different and so is the diagnosis.
        assert!(
            frame_notes(&conn, &wells, &["NOSUCHCURVE".to_string()], None).is_empty(),
            "an absent curve was reported as an off-frame one"
        );
        // And a curve that IS on the frame stays silent, so the note means something when it fires.
        assert!(
            frame_notes(&conn, &wells, &["GR".to_string()], None).is_empty(),
            "a curve that landed on the frame produced a framing note"
        );
    }

    /// **SB-MLA-023, the half that fails the build.** The product has two k-means engines for
    /// platform reasons, and they were configured differently — 8 restarts and 100 iterations in
    /// the native one against scikit-learn's 10 and 300, with no tolerance at all on the native
    /// side. Restart count and iteration cap are precisely the two knobs that select WHICH local
    /// optimum k-means lands in, so the same curves, K and seed gave two different facies schemes
    /// depending on which door the user came in.
    ///
    /// This is the structural check, and it is the one that matters: the numbers must reach Python
    /// FROM the Rust definition, so there is no second copy of them to go stale. A test that merely
    /// asserted both said 10 would pass a pair of literals sitting in two files, which is the state
    /// this requirement exists to end.
    ///
    /// Needs no Python, so a divergence fails the gate — which is what the requirement asks for and
    /// what an end-to-end comparison alone could not deliver, since that one has to skip where
    /// scikit-learn is absent.
    #[test]
    fn the_two_kmeans_engines_are_configured_from_one_definition() {
        let emitted = ml_shared_constants_py();
        for (name, want) in [
            ("KMEANS_N_INIT", crate::facies::KMEANS_RESTARTS.to_string()),
            ("KMEANS_MAX_ITER", crate::facies::KMEANS_MAX_ITERS.to_string()),
            ("SEED_DEFAULT", (crate::facies::SEED_DEFAULT as i64).to_string()),
        ] {
            assert!(
                emitted.contains(&format!("{name} = {want}")),
                "the runner preamble must carry the native value of {name} ({want}):\n{emitted}",
            );
        }
        // The tolerance is emitted in scientific notation, so match it by parsing rather than by
        // spelling — `1e-4` and `0.0001` are the same number and either would be correct.
        let tol: f64 = emitted
            .lines()
            .find_map(|l| l.strip_prefix("KMEANS_TOL = "))
            .and_then(|v| v.trim().parse().ok())
            .expect("the preamble declares a tolerance");
        assert!((tol - crate::facies::KMEANS_TOL).abs() < 1e-12, "tolerance emitted as {tol}");

        // Both runners get the preamble, and both use the NAMES. A literal here would compile, run
        // and look right while silently forking the definition again.
        for (which, src) in [("train", ml_runner()), ("leaderboard", ml_eval_runner())] {
            assert!(src.contains("KMEANS_N_INIT = "), "{which} runner is missing the preamble");
            assert!(
                !src.contains("n_init=10") && !src.contains("max_iter=300"),
                "{which} runner still hardcodes a k-means constant beside the shared one",
            );
        }
        assert!(
            ML_RUNNER_BODY.contains("n_init=KMEANS_N_INIT")
                && ML_RUNNER_BODY.contains("max_iter=KMEANS_MAX_ITER")
                && ML_RUNNER_BODY.contains("tol=KMEANS_TOL"),
            "the KMeans call must read all three from the shared definition",
        );
        // SB-MLA-024 — one seed default, and neither runner may write its own.
        assert!(
            !ML_RUNNER_BODY.contains("\"seed\", 42") && !ML_EVAL_RUNNER_BODY.contains("\"seed\", 42"),
            "a seed default restated in Python is a second definition of the same concept",
        );
    }

    /// The end-to-end half of SB-MLA-023: with one definition behind both, the two engines must
    /// actually agree on data whose answer is not in doubt.
    ///
    /// Deliberately a THREE-blob fixture with wide separation. k-means is only well-posed where the
    /// clustering is unambiguous, and a fixture with overlapping groups would be testing whose
    /// pseudo-random draw got luckier — the native engine seeds from SplitMix64 and scikit-learn
    /// from NumPy's Mersenne Twister, so identical labelling in general is not on offer and
    /// claiming it would be a false pin. What IS on offer, and what a user notices, is that both
    /// find the same obvious answer with the same number of restarts and the same stopping rule.
    ///
    /// Skips where scikit-learn is absent, so the gate never depends on it — the structural test
    /// above is the one that fails the build.
    #[test]
    fn the_two_kmeans_engines_label_the_same_data_the_same_way() {
        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        // Three separated blobs in (GR-like, RHOB-like), interleaved so neither engine can be right
        // by accident of row order. Jitter is deterministic — a fixture that moved between runs
        // could not tell a divergence from a coincidence.
        let centres = [(25.0f32, 2.62f32), (75.0, 2.45), (140.0, 2.30)];
        let (mut gr, mut rhob, mut x_apply) = (Vec::new(), Vec::new(), Vec::new());
        for i in 0..60 {
            for (cx, cy) in centres {
                let j = (i % 7) as f32;
                let (a, b) = (cx + j * 0.3, cy + j * 0.002);
                gr.push(a);
                rhob.push(b);
                x_apply.extend_from_slice(&[a, b]);
            }
        }
        let n = gr.len();

        let mut logs = std::collections::HashMap::new();
        logs.insert("CURVE1".to_string(), gr);
        logs.insert("CURVE2".to_string(), rhob);
        let mut mod_params = std::collections::HashMap::new();
        mod_params.insert("K".to_string(), vec![3.0; n]);
        mod_params.insert("SEED".to_string(), vec![crate::facies::SEED_DEFAULT; n]);
        let ctx = crate::modules::ModuleContext {
            n,
            logs,
            params: mod_params,
            opts: std::collections::HashMap::new(),
            depth_unit: Default::default(),
        };
        let native = crate::facies::electrofacies(&ctx).expect("native clustering ran");
        let native = &native["FACIES"];

        let (_, outs) = exec_ml(
            &py,
            "clustering",
            "kmeans",
            &params(&[
                ("k", serde_json::json!(3)),
                ("seed", serde_json::json!(crate::facies::SEED_DEFAULT as i64)),
            ]),
            2,
            &[],
            None,
            &x_apply,
            n,
        )
        .expect("scikit-learn clustering ran");
        let sk = &outs[0].1;

        // Both order their cluster ids by ascending mean of the FIRST feature, so the labels are
        // directly comparable — no permutation matching, which would let a genuine disagreement
        // about WHICH samples group together pass as a relabelling.
        assert_eq!(native.len(), sk.len());
        let disagree = (0..n).filter(|&i| native[i] != sk[i]).count();
        assert_eq!(
            disagree, 0,
            "the two k-means engines disagreed on {disagree} of {n} samples of a three-blob \
             fixture — one definition means one answer here",
        );
    }

    #[test]
    fn regression_linear_recovers_line() {
        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        // y = 2x + 1 exactly; linear regression must recover it and predict new points.
        let x_train: Vec<f32> = (0..100).map(|i| i as f32).collect();
        let y_train: Vec<f32> = x_train.iter().map(|&x| 2.0 * x + 1.0).collect();
        let x_apply: Vec<f32> = vec![10.0, 50.5, 99.0];
        let (metrics, outs) = exec_ml(
            &py, "regression", "linear", &params(&[("standardize", serde_json::json!(false))]),
            1, &x_train, Some(&y_train), &x_apply, 3,
        )
        .expect("regression run failed");
        assert_eq!(outs.len(), 1);
        assert_eq!(outs[0].0, "");
        let pred = &outs[0].1;
        assert!((pred[0] - 21.0).abs() < 1e-3, "got {}", pred[0]);
        assert!((pred[1] - 102.0).abs() < 1e-3, "got {}", pred[1]);
        assert!((pred[2] - 199.0).abs() < 1e-3, "got {}", pred[2]);
        let r2 = metrics["r2_train"].as_f64().unwrap();
        assert!(r2 > 0.999, "r2_train = {r2}");

        // SB-MLA-001, from both sides on a real run. `standardize` was supplied and must be
        // recorded as supplied; `seed` and `degree` were never sent and must be recorded WITH the
        // fact that they were defaulted — a re-run cannot be built from a record that omits the
        // values nobody typed, and `seed` is the one with the largest effect on the answer.
        let eff = metrics["effective_params"].as_object().expect("effective params are reported");
        assert_eq!(eff["standardize"]["defaulted"], serde_json::json!(false));
        assert_eq!(eff["standardize"]["value"], serde_json::json!(false));
        assert_eq!(eff["seed"]["defaulted"], serde_json::json!(true), "seed was never supplied");
        assert_eq!(eff["seed"]["value"], serde_json::json!(42));
        assert!(eff["seed"]["source"].is_string(), "a defaulted value names where the default came from");
        assert_eq!(eff["degree"]["defaulted"], serde_json::json!(true), "the algorithm's own default counts too");
    }

    /// Who trained a model is one list, and three things are not on it: a well that was not
    /// selected, a selected well that gave no usable row, and a well a whole-well blind split
    /// held back. Each curve's role, and the training inputs its ancestry cites, read that list.
    ///
    /// Found on a field run: thirteen wells held blind were each recorded as "trained and
    /// applied - this well's own rock is part of what the model learned from", which is the
    /// sentence a report prints beside the curve; and nine selected wells that carried none of
    /// the curves were cited as training inputs, which refused the write of all the others.
    /// Pinned from both sides: with nothing held back and nothing empty, every selected well is
    /// cited as before.
    #[test]
    fn a_well_held_blind_is_recorded_as_held_blind_and_only_fitted_wells_are_cited_as_training() {
        let ids = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<String>>();
        let train = ids(&["A", "B", "C", "D"]);
        let (empty, blind) = (ids(&["D"]), ids(&["C"]));
        let fitted = fitted_wells(&train, &empty, &blind);
        assert_eq!(fitted, ids(&["A", "B"]));

        let role = |well: &str| ml_well_role(well, &train, &empty, &blind);
        assert!(role("A").starts_with("trained and applied"), "{}", role("A"));
        assert!(role("C").starts_with("held blind"), "a blind well is not training rock: {}", role("C"));
        assert!(role("D").starts_with("selected for training but contributed no usable rows"), "{}", role("D"));
        assert!(role("E").starts_with("applied only"), "{}", role("E"));

        let req = mk_req("regression", &["GR", "DT"], Some("RHOB"), &train, &train);
        let features = ids(&["GR", "DT"]);
        let cited = ml_fit_ancestry_inputs(&req, "C", &features, &fitted);
        let trained: Vec<&str> = cited.iter().filter(|(_, argument, _)| argument.starts_with("training")).map(|(well, _, _)| well.as_str()).collect();
        assert!(trained.iter().all(|well| *well == "A" || *well == "B"), "only fitted wells are training inputs: {cited:?}");
        assert!(trained.contains(&"A") && trained.contains(&"B"));
        assert!(cited.iter().any(|(well, argument, curve)| well == "C" && argument == "apply feature GR" && curve == "GR"), "the blind well still cites its own inputs: {cited:?}");
        assert!(cited.iter().any(|(well, argument, curve)| well == "A" && argument == "training target" && curve == "RHOB"));

        // The other side: nothing held back, nothing empty - every selected well trained.
        let all = fitted_wells(&train, &[], &[]);
        assert_eq!(all, train);
        let cited = ml_fit_ancestry_inputs(&req, "A", &features, &all);
        for well in ["A", "B", "C", "D"] {
            assert!(cited.iter().any(|(id, argument, _)| id == well && argument.starts_with("training feature")), "{well} is cited: {cited:?}");
        }
        assert!(ml_well_role("C", &train, &[], &[]).starts_with("trained and applied"));
    }

    /// The training inputs a written curve cites are read once per run, and the list each well
    /// cites is what it always was.
    ///
    /// Pinned from both sides. Reading them again for every well written cost 105 s a well on a
    /// field project once one input was a computed curve (36 training wells, three seconds a
    /// lookup), so the loop must not ask for them. And the split must lose nothing: a well's own
    /// inputs followed by the training inputs is, item for item and in order, the list the
    /// one-call form gives, or the record of every curve would have changed with the speed.
    #[test]
    fn the_training_inputs_of_an_ml_run_are_read_once_and_each_well_cites_the_same_list() {
        let ids = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<String>>();
        let train = ids(&["A", "B", "C"]);
        let fitted = fitted_wells(&train, &[], &ids(&["C"]));
        let mut req = mk_req("regression", &["GR", "FORMATION"], Some("RHOB"), &train, &train);
        req.mask_curve = Some("BADHOLE".into());
        let features = ids(&["GR", "FORMATION"]);
        for well in ["A", "C", "Z"] {
            let whole = ml_fit_ancestry_inputs(&req, well, &features, &fitted);
            let own = ml_fit_ancestry_inputs(&req, well, &features, &[]);
            let training = ml_fit_ancestry_inputs(&req, "", &features, &fitted).split_off(ml_fit_ancestry_inputs(&req, "", &features, &[]).len());
            assert!(own.iter().all(|(id, argument, _)| id == well && argument.starts_with("apply")), "{own:?}");
            assert!(training.iter().all(|(id, argument, _)| id != well || argument.starts_with("training")), "{training:?}");
            assert_eq!([own, training].concat(), whole, "well {well} cites what it always cited");
        }

        // In run_ml: resolved before the loop over the wells, and not asked for inside it.
        let src = include_str!("ml.rs");
        let body = &src[src.find("pub fn run_ml(").expect("run_ml")..src.find("/// A run that comes back with a whole-run error marks its job FAILED.").expect("the end of run_ml")];
        let once = body.find("let training_resolved:").expect("the training inputs are resolved in run_ml");
        let wells = body.find("for aw in &apply ").expect("the loop over the wells written");
        assert!(once < wells, "before the loop");
        assert!(!body[wells..].contains("&features, &fitted)"), "the loop must not ask for the training inputs again");
    }

    fn mk_req(task: &str, features: &[&str], target: Option<&str>, train: &[String], apply: &[String]) -> MlRequest {
        MlRequest {
            input_set: None,
            output_set: None,
            custody: crate::workflow::test_run_custody(),
            blind_fraction: None,
            split_seed: None,
            split_mode: None,
            task: task.into(),
            algorithm: if task == "clustering" { "kmeans".into() } else { "linear".into() },
            params: serde_json::Map::new(),
            feature_curves: features.iter().map(|s| s.to_string()).collect(),
            target_curve: target.map(|s| s.to_string()),
            mask_curve: None,
            train_well_ids: train.to_vec(),
            apply_well_ids: apply.to_vec(),
            output_curve: "PRED".into(),
            save_model_as: None,
            model_note: None,
            target_transform: None,
            coverage_segments: false,
            output_step: None,
            interval: DepthWindow::default(),
            norm_basis: None,
            norm_limits: vec![],
            feature_transforms: vec![],
        }
    }

    /// run_ml's own DB-integration guards (the pure exec_ml tests never reach them): the early
    /// request-shape refusals need no python; the <10-training-samples and n_apply==0 refusals
    /// fire after find_python but BEFORE sklearn, so they need only numpy.
    #[test]
    fn run_ml_guards_reject_bad_requests() {
        use crate::db;
        use duckdb::Connection;
        use std::sync::Mutex;
        use uuid::Uuid;

        let conn = Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let n = 5usize;
        let depths: Vec<f32> = (0..n).map(|i| 1000.0 + i as f32).collect();

        // Train well: only 5 complete GR + RHOB(target) samples.
        let train = Uuid::new_v4();
        db::insert_well(&conn, train, "TR-1", None, None, Some(0.0)).unwrap();
        db::insert_standard_curves_as_opened_project(
            &conn, train, depths.clone(),
            (0..n).map(|i| 20.0 + i as f32 * 5.0).collect(), // GR
            vec![f32::NAN; n], vec![f32::NAN; n],
            (0..n).map(|i| 2.2 + i as f32 * 0.05).collect(), // RHOB (target)
            vec![f32::NAN; n], vec![f32::NAN; n],
        )
        .unwrap();
        // Apply well with a real GR.
        let apply = Uuid::new_v4();
        db::insert_well(&conn, apply, "AP-1", None, None, Some(0.0)).unwrap();
        db::insert_standard_curves_as_opened_project(
            &conn, apply, depths.clone(),
            (0..n).map(|i| 30.0 + i as f32).collect(),
            vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n],
        )
        .unwrap();
        // Apply well whose GR is entirely missing → no complete apply samples.
        let empty = Uuid::new_v4();
        db::insert_well(&conn, empty, "AP-EMPTY", None, None, Some(0.0)).unwrap();
        db::insert_standard_curves_as_opened_project(
            &conn, empty, depths.clone(),
            vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n],
        )
        .unwrap();

        let db = Mutex::new(conn);
        let (tr, ap, em) = (train.to_string(), apply.to_string(), empty.to_string());

        // Early request-shape guards (no python needed).
        assert!(run_ml(&db, &mk_req("regression", &[], Some("RHOB"), &[tr.clone()], &[ap.clone()]), None).error.is_some(), "empty features");
        assert!(run_ml(&db, &mk_req("regression", &["GR"], Some("RHOB"), &[tr.clone()], &[]), None).error.is_some(), "empty apply");
        assert!(run_ml(&db, &mk_req("regression", &["GR"], None, &[tr.clone()], &[ap.clone()]), None).error.is_some(), "supervised without target");
        assert!(run_ml(&db, &mk_req("regression", &["GR"], Some("RHOB"), &[], &[ap.clone()]), None).error.is_some(), "supervised without train wells");

        if !ml_can_run() {
            eprintln!("skipping python-dependent run_ml guards: no Python with the ML packages");
            return;
        }
        // Only 5 labelled samples → the <10 refusal (fires before sklearn).
        let r = run_ml(&db, &mk_req("regression", &["GR"], Some("RHOB"), &[tr.clone()], &[ap.clone()]), None);
        assert!(
            r.error.as_deref().unwrap_or("").contains("labelled training samples"),
            "expected <10-samples refusal, got {:?}",
            r.error,
        );
        // Unsupervised clustering on a well with no complete samples → n_apply==0 refusal.
        let r = run_ml(&db, &mk_req("clustering", &["GR"], None, &[], &[em.clone()]), None);
        assert!(
            r.error.as_deref().unwrap_or("").contains("no complete samples"),
            "expected n_apply==0 refusal, got {:?}",
            r.error,
        );
    }

    /// A MASK curve (== 1.0 excludes) reaches the APPLY pool before python: an all-1.0 mask starves
    /// the pool → the n_apply==0 refusal, while the same data with no mask does not. Needs numpy.
    #[test]
    fn run_ml_mask_excludes_apply_samples() {
        use crate::db;
        use duckdb::Connection;
        use std::sync::Mutex;
        use uuid::Uuid;

        let conn = Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let n = 6usize;
        let depths: Vec<f32> = (0..n).map(|i| 1000.0 + i as f32).collect();
        let well = Uuid::new_v4();
        db::insert_well(&conn, well, "MASK-AP", None, None, Some(0.0)).unwrap();
        db::insert_standard_curves_as_opened_project(
            &conn, well, depths.clone(),
            (0..n).map(|i| 30.0 + i as f32).collect(), // GR present on every row
            vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n],
        )
        .unwrap();
        crate::equations::write_computed_curve(&conn, &well.to_string(), &depths, "MASK", &vec![1.0f32; n]).unwrap();

        let ids = well.to_string();
        let db = Mutex::new(conn);
        if !ml_can_run() {
            eprintln!("skipping: no Python with the ML packages");
            return;
        }
        let mut masked = mk_req("clustering", &["GR"], None, &[], &[ids.clone()]);
        masked.mask_curve = Some("MASK".into());
        let r = run_ml(&db, &masked, None);
        let msg = r.error.as_deref().unwrap_or("").to_string();
        assert!(
            msg.contains("no complete samples") && msg.contains("mask"),
            "all-1.0 mask must starve the apply pool AND name the mask as the cause, got {:?}",
            r.error,
        );
        // Control: identical data, no mask → the pool is NOT empty (never hits that refusal).
        let ctrl = run_ml(&db, &mk_req("clustering", &["GR"], None, &[], &[ids]), None);
        assert!(
            !ctrl.error.as_deref().unwrap_or("").contains("no complete samples"),
            "without a mask the well has complete samples, got {:?}",
            ctrl.error,
        );
    }

    /// **SB-MLA-006 — a curve made by a fitted model names that model.**
    ///
    /// The asymmetry was backwards. The APPLY path — the cheap case, where the model already exists
    /// and is named — recorded it on every curve; the FIT path, whose configuration is by far the
    /// harder one to reconstruct, recorded only the algorithm. And it could not have done otherwise:
    /// the model was persisted AFTER the well loop, so its id did not exist yet when each log set
    /// was created.
    ///
    /// The fix moves the save ahead of the loop, which sounds like it trades away the "a storage
    /// problem must not cost the predictions" rule. It does not: every failure in that block is a
    /// note rather than a return, and the curves are written either way — the second half of this
    /// test is what holds that line, because a run that saved nothing must still write its curves,
    /// citing no model at all rather than one that does not exist.
    #[test]
    fn a_curve_from_a_fitting_run_names_the_model_and_a_run_that_kept_none_names_none() {
        use crate::db;
        use duckdb::Connection;
        use std::sync::Mutex;
        use uuid::Uuid;

        let Some(_) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        let conn = Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let n = 40usize;
        let depths: Vec<f32> = (0..n).map(|i| 1000.0 + i as f32 * 0.5).collect();
        let well = Uuid::new_v4();
        db::insert_well(&conn, well, "SANDI-PROV", None, None, Some(0.0)).unwrap();
        let gr: Vec<f32> = (0..n).map(|i| 20.0 + i as f32 * 2.0).collect();
        // A target that is a clean function of GR, so the fit is never the thing under test here.
        let rhob: Vec<f32> = gr.iter().map(|g| 2.65 - g * 0.001).collect();
        // (gr, res_deep, nphi, rhob, dt, sp) — RHOB is the fourth curve column.
        db::insert_standard_curves_as_opened_project(
            &conn, well, depths.clone(), gr,
            vec![f32::NAN; n], vec![f32::NAN; n], rhob, vec![f32::NAN; n], vec![f32::NAN; n],
        )
        .unwrap();

        let ids = well.to_string();
        let db = Mutex::new(conn);
        let cited = |db: &Mutex<Connection>, set: &str| -> Option<String> {
            let c = db.lock().unwrap();
            let js: String = c
                .query_row(
                    "SELECT params_json FROM log_sets WHERE well_id = ?1 AND set_name = ?2 \
                     ORDER BY version DESC LIMIT 1",
                    duckdb::params![&ids, set],
                    |r| r.get(0),
                )
                .expect("the run created a log set");
            serde_json::from_str::<serde_json::Value>(&js)
                .ok()?
                .get("model_id")?
                .as_str()
                .map(str::to_string)
        };

        let mut saved = mk_req("regression", &["GR"], Some("RHOB"), &[ids.clone()], &[ids.clone()]);
        saved.save_model_as = Some("PROV_TEST".into());
        saved.output_set = Some("ML_SAVED".into());
        let r = run_ml(&db, &saved, None);
        assert!(r.error.is_none(), "the fitting run failed: {:?}", r.error);
        let model_id = r.model_id.clone().expect("the model was kept");
        assert_eq!(
            cited(&db, "ML_SAVED").as_deref(),
            Some(model_id.as_str()),
            "the curve must cite the model that produced it, not merely the algorithm",
        );
        // And the citation must resolve — a provenance string pointing at nothing asserts an audit
        // trail it cannot honour.
        {
            let c = db.lock().unwrap();
            assert!(db::get_ml_model(&c, &model_id).is_ok(), "the cited model must exist");
        }

        // The other side. No model asked for, so the curves are still written and cite NO model —
        // absent, not an empty string, because a null id invites no lookup that has to fail.
        let mut unsaved = mk_req("regression", &["GR"], Some("RHOB"), &[ids.clone()], &[ids.clone()]);
        unsaved.output_set = Some("ML_UNSAVED".into());
        let r2 = run_ml(&db, &unsaved, None);
        assert!(r2.error.is_none(), "a run that keeps no model must still write its curves: {:?}", r2.error);
        assert!(r2.model_id.is_none(), "nothing was asked to be saved");
        assert_eq!(cited(&db, "ML_UNSAVED"), None, "a curve must never cite a model that was not kept");
    }

    /// **SB-MLA-035, the half that needs no Python.** Three columns describe the same samples —
    /// features, target, well index — and the transform drops rows from the target's column. Drop
    /// them from `y` alone and every feature row after the first drop belongs to a different depth,
    /// and the model fits, scores and reports confidently on scrambled pairs. Nothing downstream
    /// can catch that; the row count still agrees with itself.
    ///
    /// Pinned from both sides. A zero permeability is a real reading and has no logarithm, so it is
    /// dropped and COUNTED rather than floored to some small number — a floor is an invented
    /// parameter that anchors the low end of the fit. And with no transform asked for, nothing is
    /// dropped and nothing is rewritten: the transform must be something the user chose, never
    /// something the pipeline decided a permeability-shaped curve deserved.
    #[test]
    fn a_log_transform_drops_a_row_from_every_column_or_from_none() {
        let d = 2;
        // Row i carries feature pair (i, i+100) and well index i, so a mis-drop is visible as a
        // pairing that no longer matches rather than merely as a wrong length.
        let mk = || {
            let y = vec![10.0f32, 0.0, 100.0, -3.0, 1000.0];
            let x: Vec<f32> = (0..y.len()).flat_map(|i| [i as f32, i as f32 + 100.0]).collect();
            let g: Vec<f32> = (0..y.len()).map(|i| i as f32).collect();
            (x, y, g)
        };

        let (mut x, mut y, mut g) = mk();
        let dropped = apply_target_transform("log10", d, &mut x, &mut y, &mut g);
        assert_eq!(dropped, 2, "a zero and a negative target both have no logarithm");
        assert_eq!(y.len(), 3);
        assert_eq!(g, vec![0.0, 2.0, 4.0], "the surviving rows must keep their own well index");
        assert_eq!(x, vec![0.0, 100.0, 2.0, 102.0, 4.0, 104.0], "features must ride with their target");
        for (got, want) in y.iter().zip([1.0f32, 2.0, 3.0]) {
            assert!((got - want).abs() < 1e-6, "target must be in log10 space, got {got}");
        }

        // The other side: no transform, no drop, no rewrite.
        let (mut x2, mut y2, mut g2) = mk();
        let (x0, y0, g0) = mk();
        assert_eq!(apply_target_transform("none", d, &mut x2, &mut y2, &mut g2), 0);
        assert_eq!((x2, y2, g2), (x0, y0, g0), "an unasked-for transform must change nothing");

        // The unit names the space, and an unknown target unit must not erase what IS known.
        assert_eq!(transformed_unit("log10", Some("mD")), "log10(mD)");
        assert_eq!(transformed_unit("log10", Some("  ")), "log10");
        assert_eq!(transformed_unit("log10", None), "log10");
    }

    /// **Sampling is not resolution, and a prediction says which one it fell short on.**
    ///
    /// Jauhar, 2026-08-07: *"rhob and dres with same sampling at 0.5 f can have different resolution
    /// or curve/wave frequency"*. He is right, and it is the harder half of the sampling question: a
    /// density pad reads a few inches and a deep induction reads several feet, so two curves on one
    /// 0.5 ft frame carry completely different vertical resolution. Blocking to a thickness cannot
    /// see that at all - both curves have the same sample spacing.
    ///
    /// A prediction is always smoother than its target, because the model can only carry through the
    /// detail its INPUTS contain. So this is measured and reported, never corrected: restoring the
    /// missing detail means synthesizing it, and a curve that looks better resolved without being
    /// better known is the more expensive failure.
    ///
    /// Pinned from both sides. A smooth prediction of a rough target must be REPORTED, and a
    /// prediction that already matches its target's roughness must be SILENT - a line printed on
    /// every run is a line the eye learns to skip, and this one has to be read when it appears.
    #[test]
    fn a_smooth_prediction_of_a_rough_log_says_so_and_a_faithful_one_stays_quiet() {
        // A rough target: fine detail on a trend, as a density pad reads it.
        let rough: Vec<f32> = (0..200)
            .map(|i| 2.4 + 0.02 * ((i % 2) as f32) + 0.0005 * i as f32)
            .collect();
        // A smooth prediction of the same thing: the trend, none of the detail. This is what a model
        // fed only low-resolution curves returns, and it plots as a perfectly plausible density.
        let smooth: Vec<f32> = (0..200).map(|i| 2.41 + 0.0005 * i as f32).collect();

        let note = resolution_note(&rough, &smooth, "RHOB").expect("a smoother prediction must be reported");
        assert!(note.contains("vertical resolution"), "{note}");
        assert!(note.contains("RHOB"), "the note must name the target it fell short of: {note}");
        assert!(note.contains("SMOOTHER"), "{note}");

        // The other side: a prediction that wiggles like its target says nothing.
        assert!(
            resolution_note(&rough, &rough, "RHOB").is_none(),
            "a prediction matching its target's roughness must not print a warning"
        );

        // Roughness is RELATIVE to the curve's own spread, or a permeability in millidarcies would
        // always look rougher than a porosity in fractions and the two could never be compared.
        let big: Vec<f32> = rough.iter().map(|v| v * 1000.0).collect();
        let (a, b) = (roughness(&rough).unwrap(), roughness(&big).unwrap());
        assert!((a - b).abs() < 1e-4, "scaling a curve must not change how rough it is: {a} vs {b}");

        // A gap contributes no step. Bridged, the jump across it would read as fine detail - the
        // exact opposite of the truth, since nothing was measured there at all.
        let mut holed = rough.clone();
        for i in 90..110 {
            holed[i] = f32::NAN;
        }
        let r = roughness(&holed).expect("a curve with a gap still has a roughness");
        assert!(r < a * 1.5, "a gap must not be counted as a step: {r} against {a}");

        // Too little to say anything is None, not zero: zero would read as "perfectly smooth".
        assert!(roughness(&[1.0, 2.0, 3.0]).is_none());
        assert!(roughness(&[2.5f32; 50]).is_none(), "a flat curve has no spread to be rough relative to");
    }

    /// **A tops-bounded run is bounded on BOTH sides of the work: what it learns from, and what it
    /// writes.**
    ///
    /// Jauhar, 2026-08-07: *"it should be tops bounded as well by user"*. A model fitted over a
    /// whole well learns one relation for every formation it passed through, and a deltaic sand and
    /// the carbonate below it do not share a porosity-permeability transform.
    ///
    /// Three things here are the ones that go wrong quietly:
    ///
    /// An open side must stay open. The last top in a well runs to TD, expressed as no base rather
    /// than a guessed one — read as "no window", the run silently widens back to the whole well and
    /// the interpreter gets a field-wide model under a zone's name.
    ///
    /// The base is EXCLUSIVE while the top is inclusive, so two abutting zones cannot both claim the
    /// sample sitting exactly on their shared marker. Swept zone by zone, an inclusive base would
    /// count that sample twice — once in each model, in both scores.
    ///
    /// And a NaN depth is in no window at all. `contains` on a non-finite depth has to be false, or
    /// a comparison that is false in both directions lets it fall through whichever branch was
    /// written second.
    #[test]
    fn a_tops_bounded_run_is_confined_on_both_sides_and_an_open_side_stays_open() {
        let both = DepthWindow { top: Some(2000.0), base: Some(2100.0) };
        assert!(!both.is_open());
        assert!(both.contains(2000.0), "the top marker's own sample is INSIDE its zone");
        assert!(both.contains(2099.9));
        assert!(!both.contains(2100.0), "the base marker belongs to the zone BELOW, or it is counted twice");
        assert!(!both.contains(1999.9));

        // An open side is open, not zero and not the top of the log.
        let to_td = DepthWindow { top: Some(2000.0), base: None };
        assert!(to_td.contains(9999.0), "no base means run to TD");
        assert!(!to_td.contains(1999.0));
        let from_top = DepthWindow { top: None, base: Some(2100.0) };
        assert!(from_top.contains(0.0), "no top means start at the top of the log");
        assert!(!from_top.contains(2100.0));

        // The default constrains nothing, which is what keeps every pre-existing payload whole.
        let open = DepthWindow::default();
        assert!(open.is_open());
        assert!(open.contains(-1.0) && open.contains(1e9));

        // A depth that is not a number is in no window, including the open one.
        assert!(!both.contains(f32::NAN));
        assert!(!open.contains(f32::NAN));

        // The description is what the run's note quotes, so an open side must not read as a number.
        assert_eq!(both.describe(), "2000 to 2100");
        assert_eq!(to_td.describe(), "2000 to TD");
        assert_eq!(from_top.describe(), "the top of the log to 2100");
        assert_eq!(open.describe(), "the whole well");
    }

    /// **A depth is predicted by the largest model whose curves it carries, and by nothing else.**
    ///
    /// Jauhar's cross-check (2026-08-07): four input curves, one of them logged over half the well.
    /// The ordinary path uses a depth only where every input has a value, so that one short curve
    /// deletes the other half of all four. The answer is one model per observed pattern — and the
    /// two ways of getting it wrong are opposite, so this pins both.
    ///
    /// Predict a four-curve depth with the three-curve model and a log that is sitting right there
    /// goes unused. Predict a three-curve depth with the four-curve model and the model is being fed
    /// a curve that does not exist at that depth. Neither shows up as an error — both produce a full,
    /// plausible curve — so the assignment is pinned from both sides here rather than trusted.
    ///
    /// The cap is pinned the same way. It rations by rock covered, not by curve count: keeping the
    /// biggest patterns would keep the rarest ones, and a depth whose own pattern lost the cap must
    /// fall back to the largest kept SUBSET rather than go blank. Only a depth that can feed no kept
    /// model at all is left unclaimed — never quietly handed to one it cannot feed.
    #[test]
    fn a_depth_is_predicted_by_the_largest_model_whose_curves_it_carries() {
        // Four features; bit k = feature k is present. GR=0, RHOB=1, NPHI=2, RT=3.
        const ALL: u32 = 0b1111;
        const NO_RT: u32 = 0b0111;
        const GR_ONLY: u32 = 0b0001;
        let a: Vec<u32> = vec![ALL, ALL, ALL, ALL, NO_RT, NO_RT, NO_RT];
        let b: Vec<u32> = vec![ALL, ALL, GR_ONLY, 0];
        let wells: Vec<&[u32]> = vec![&a, &b];

        let (cands, asg) = coverage_plan(&wells, 6);
        assert_eq!(
            cands,
            vec![ALL, NO_RT, GR_ONLY],
            "candidates must be the patterns that OCCUR (3 of them), never all 15 non-empty subsets, \
             and ordered largest-first for assignment"
        );
        assert_eq!(
            asg[0],
            vec![Some(0), Some(0), Some(0), Some(0), Some(1), Some(1), Some(1)],
            "the four-curve depths must go to the four-curve model even though the three-curve one \
             also fits them, and the three-curve depths must NOT go to the four-curve model"
        );
        assert_eq!(
            asg[1],
            vec![Some(0), Some(0), Some(2), None],
            "a depth carrying one curve is predicted by the one-curve model; a depth carrying none \
             is left unclaimed rather than handed to a model it cannot feed"
        );

        // The cap keeps what covers the most rock, and a cut pattern falls back to a kept subset.
        // NO_RT covers 3 rows and ALL covers 2, so ranking by curve count would keep the wrong one.
        let c: Vec<u32> = vec![NO_RT, NO_RT, NO_RT, ALL, ALL, GR_ONLY];
        let one: Vec<&[u32]> = vec![&c];
        let (cands1, asg1) = coverage_plan(&one, 1);
        assert_eq!(cands1, vec![NO_RT], "the cap must keep the pattern covering the most rock");
        assert_eq!(
            asg1[0],
            vec![Some(0), Some(0), Some(0), Some(0), Some(0), None],
            "a depth whose own pattern lost the cap must fall back to the largest kept SUBSET it can \
             feed - the four-curve depths here carry all three of NO_RT's curves - while a depth \
             carrying no kept subset stays unclaimed"
        );
    }

    /// **A prediction written at the target's sampling stops claiming the inputs' resolution.**
    ///
    /// Jauhar, 2026-08-07: *"sampling rate, each log has different resolution … Result should adjust
    /// their frequency to log target"*, then *"writing output at target sampling"*. A model fitted
    /// against a target read every 0.5 m predicts at every INPUT depth, so it emits a value every
    /// 0.1524 m. Nothing downstream can tell that curve from one a tool actually logged at that rate.
    ///
    /// Four things could go wrong here and three of them are silent:
    ///
    /// The frame must NOT change. `computed_curves` are read back by exact depth match, so a curve
    /// written at its own coarser sampling lands on depths the well does not have and reads back
    /// all-missing — a whole run lost with nothing saying so.
    ///
    /// A class curve must take the block's MODE, never its mean. The mean of facies 1 and facies 4
    /// is 2.5, which is not a facies and which nothing downstream can reject (SB-MLA-055).
    ///
    /// A depth with no prediction must stay MISSING. Filling it from its block would invent an answer
    /// exactly where the model declined to give one.
    ///
    /// And blocks must be anchored on an ABSOLUTE grid, not on each well's first sample. Per-well
    /// anchoring gives two wells the same block THICKNESS at different block BOUNDARIES, so a bed
    /// mid-block in one well straddles a boundary in the next — the numbers stay plausible and stop
    /// being comparable, which is the trap `TargetSpec.align` exists for.
    #[test]
    fn a_prediction_written_at_the_target_sampling_never_claims_the_inputs_resolution() {
        // 0.25 m sampling, blocked to 0.5 m. Bins are floor(d / 0.5): 0,0,1,1,2,2.
        let depth: Vec<f32> = vec![0.0, 0.25, 0.5, 0.75, 1.0, 1.25];
        let mut v: Vec<f32> = vec![1.0, 3.0, 10.0, 20.0, 5.0, f32::NAN];
        let n = block_to_step(&depth, &mut v, 0.5, false);
        assert_eq!(n, 3, "three 0.5 m blocks carry live samples");
        assert_eq!(v.len(), depth.len(), "the FRAME must not change - only the values");
        assert_eq!(&v[..5], &[2.0, 2.0, 15.0, 15.0, 5.0], "each block's mean, held across the block");
        assert!(v[5].is_nan(), "a depth the model did not answer must stay missing, not inherit its block");

        // A class curve. Same block, codes 1, 1, 4.
        let cd: Vec<f32> = vec![0.0, 0.1, 0.2];
        let mut cv: Vec<f32> = vec![1.0, 1.0, 4.0];
        block_to_step(&cd, &mut cv, 0.5, true);
        assert_eq!(cv, vec![1.0, 1.0, 1.0], "a class block takes its commonest CODE, never a mean");
        assert!(!cv.contains(&2.0), "the mean of facies 1 and facies 4 is 2.5 and is not a facies");

        // The absolute grid. These two depths straddle 0.5, so they are two blocks and keep their
        // own values. Anchored on this well's first sample (0.4) they would both land in one block
        // and be averaged to 5 — plausible, and not the same rock as the next well's blocks.
        let ad: Vec<f32> = vec![0.4, 0.6];
        let mut av: Vec<f32> = vec![2.0, 8.0];
        assert_eq!(block_to_step(&ad, &mut av, 0.5, false), 2);
        assert_eq!(av, vec![2.0, 8.0], "blocks are anchored on an absolute grid, not on the well's first sample");

        // A step that is not a thickness changes nothing rather than dividing by it.
        let mut zv: Vec<f32> = vec![1.0, 2.0];
        assert_eq!(block_to_step(&[0.0, 1.0], &mut zv, 0.0, false), 0);
        assert_eq!(zv, vec![1.0, 2.0]);

        // And the class/quantity split is decided by (task, suffix), never by looking at values: a
        // classifier's own output is codes, the `_PROB` beside it is a real number that averages.
        assert!(output_is_class("classification", ""));
        assert!(!output_is_class("classification", "_PROB"));
        assert!(output_is_class("clustering", ""));
        assert!(!output_is_class("regression", ""));
        assert!(!output_is_class("reduction", "1"));
    }

    /// **SB-MLA-035 — a transformed quantity is a distinct quantity, with its own name and its own
    /// unit.** Permeability is fitted in log10 space because that is where the relation is linear;
    /// what the model then predicts is log10(mD), and until now it was written under the name the
    /// user typed, in a registry that had nowhere to record a unit at all. The failure is quiet and
    /// expensive: a mean of −0.4 under a header reading mD is not a wrong-looking number, it is
    /// 0.398 mD reported as a negative permeability, and every average, cutoff and net-pay sum
    /// built on it inherits the error.
    ///
    /// So the two quantities become two curves. The model's own output keeps the log unit under a
    /// name that says so; the back-transform is written as a SEPARATE, separately-united curve and
    /// announced in the notes, which is the "explicit step" the requirement asks for — an in-place
    /// back-transform would be the invisible one.
    ///
    /// Skips where scikit-learn is absent, so the green gate never depends on it; the row-lockstep
    /// half above is the one that fails the build.
    #[test]
    fn a_log_fitted_prediction_and_its_back_transform_are_two_curves_with_two_units() {
        use crate::db;
        use duckdb::Connection;
        use std::sync::Mutex;
        use uuid::Uuid;

        let Some(_) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        let conn = Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let n = 60usize;
        let depths: Vec<f32> = (0..n).map(|i| 1000.0 + i as f32 * 0.5).collect();
        let well = Uuid::new_v4();
        db::insert_well(&conn, well, "SANDI-LOG10", None, None, Some(0.0)).unwrap();
        let gr: Vec<f32> = (0..n).map(|i| 20.0 + i as f32).collect();
        db::insert_standard_curves_as_opened_project(
            &conn, well, depths.clone(), gr.clone(),
            vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n],
        )
        .unwrap();
        // A permeability spanning four decades — the shape that makes the log fit the right one —
        // carried in the generic store WITH ITS UNIT, which is where an imported core measurement
        // actually arrives.
        let wid = well.to_string();
        let perm: Vec<f32> = gr.iter().map(|g| 10f32.powf(g / 15.0)).collect();
        let cid = db::upsert_curve_meta(&conn, &wid, "RAW", "PERM", Some("mD"), None, Some("test"), None).unwrap();
        db::insert_curve_samples(&conn, &cid, &depths, &perm).unwrap();

        let dbm = Mutex::new(conn);
        let mut req = mk_req("regression", &["GR"], Some("PERM"), &[wid.clone()], &[wid.clone()]);
        req.output_curve = "PERM_EST".into();
        req.output_set = Some("ML_LOG10".into());
        req.target_transform = Some("log10".into());
        let r = run_ml(&dbm, &req, None);
        assert!(r.error.is_none(), "the log-fitted run failed: {:?}", r.error);

        // Two curves, two names, and the plain name is NOT the log-space one.
        assert!(
            r.outputs.contains(&"PERM_EST_LOG10".to_string()) && r.outputs.contains(&"PERM_EST".to_string()),
            "a transformed run must write both quantities, got {:?}",
            r.outputs,
        );

        let conn = dbm.lock().unwrap();
        assert_eq!(
            db::curve_unit_for(&conn, &wid, "PERM_EST_LOG10").as_deref(),
            Some("log10(mD)"),
            "the model's own output carries the unit of the space it was fitted in",
        );
        assert_eq!(
            db::curve_unit_for(&conn, &wid, "PERM_EST").as_deref(),
            Some("mD"),
            "the back-transform carries the target's own unit",
        );

        let read = |name: &str| -> Vec<f32> {
            let mut st = conn
                .prepare("SELECT value FROM computed_curves WHERE well_id = ?1 AND curve_name = ?2 ORDER BY depth")
                .unwrap();
            st.query_map(duckdb::params![&wid, name], |r| r.get::<_, f32>(0))
                .unwrap()
                .filter_map(Result::ok)
                .collect()
        };
        let logs = read("PERM_EST_LOG10");
        let lin = read("PERM_EST");
        assert_eq!(logs.len(), n);
        assert_eq!(lin.len(), n);
        for (l, v) in logs.iter().zip(&lin) {
            assert!(
                (10f32.powf(*l) - v).abs() <= v.abs() * 1e-3 + 1e-6,
                "the back-transform must be 10^(log-space prediction): 10^{l} vs {v}",
            );
        }
        // The trap the requirement names: the curve wearing the mD header must not carry log-space
        // numbers. Across four decades of permeability a mean below 1 would be exactly that.
        let mean_lin = lin.iter().sum::<f32>() / lin.len() as f32;
        assert!(mean_lin > 1.0, "the mD curve reads {mean_lin} - that is a log-space number under an mD header");
        let (max_log, max_lin) = (
            logs.iter().cloned().fold(f32::MIN, f32::max),
            lin.iter().cloned().fold(f32::MIN, f32::max),
        );
        assert!(
            max_log < max_lin / 10.0,
            "the two curves must be in genuinely different spaces, got {max_log} and {max_lin} - \
             a copy of one curve under two names would pass every other check here",
        );

        // And the report says which space its scores are in, so an R2 cannot be quoted as a claim
        // about the other one.
        assert_eq!(r.metrics.get("target_transform").and_then(|v| v.as_str()), Some("log10"));
        assert_eq!(r.metrics.get("metric_space").and_then(|v| v.as_str()), Some("log10(mD)"));
        assert!(
            r.notes.iter().any(|nt| nt.contains("PERM_EST_LOG10") && nt.contains("log10(mD)")),
            "the transform must be announced by name, got {:?}",
            r.notes,
        );

    }

    /// **SB-MLA-003 — a saved model identifies the exact training ROWS, not merely the wells.**
    ///
    /// `trained_on` plus `n_train` narrows a re-run but does not pin it: the same wells at a later
    /// log-set version are different rows with the same names and very possibly the same count. So
    /// the pin is from both sides. Identical rows must give an identical hash — otherwise every
    /// re-fit reads as a new training set and the record becomes noise nobody checks — and a single
    /// changed VALUE must give a different one, even where the well list, the sample count and the
    /// feature list are untouched, which is exactly the case `trained_on` cannot see.
    ///
    /// The two canonicalisations are pinned as well, because both are ways for "nothing changed" to
    /// hash as "something changed": an f32 NaN has millions of bit patterns and −0.0 is not 0.0's
    /// bit pattern, so hashing the raw bytes of numerically identical matrices would not be stable.
    #[test]
    fn a_training_fingerprint_is_stable_for_the_same_rows_and_changes_for_one_different_value() {
        let feats = vec!["GR".to_string(), "RHOB".to_string()];
        let x: Vec<f32> = (0..20).map(|i| i as f32 * 0.5).collect();
        let y: Vec<f32> = (0..10).map(|i| i as f32).collect();
        let g: Vec<f32> = vec![0.0; 10];
        let base = training_fingerprint(&feats, 2, &x, &y, &g);
        assert_eq!(base, training_fingerprint(&feats, 2, &x, &y, &g), "the same rows must fingerprint the same");
        assert_eq!(base.len(), 16, "a fixed-width hex digest, so it can be shown and compared by eye");

        // One value, in the middle, changed by an amount no well list or count would notice.
        let mut x2 = x.clone();
        x2[7] += 0.001;
        assert_ne!(base, training_fingerprint(&feats, 2, &x2, &y, &g), "one changed feature value is a different training set");
        let mut y2 = y.clone();
        y2[3] += 0.001;
        assert_ne!(base, training_fingerprint(&feats, 2, &x, &y2, &g), "one changed target value is a different training set");

        // Order is part of the matrix. The same rows shuffled fit the same model only for
        // order-independent algorithms, and the record cannot know which was used.
        let mut y3 = y.clone();
        y3.swap(0, 9);
        assert_ne!(base, training_fingerprint(&feats, 2, &x, &y3, &g), "row order is part of the record");

        // The names ride along: identical numbers under different mnemonics are a different set,
        // and a reordered feature list is a different model under this repo's ordering contract.
        assert_ne!(
            base,
            training_fingerprint(&["GR".into(), "NPHI".into()], 2, &x, &y, &g),
            "the feature names are part of the fingerprint",
        );
        assert_ne!(
            base,
            training_fingerprint(&["RHOB".into(), "GR".into()], 2, &x, &y, &g),
            "feature ORDER is part of the fingerprint",
        );

        // And the canonicalisations, from both sides: numerically identical must hash identically.
        let pos = vec![0.0f32; 10];
        let neg = vec![-0.0f32; 10];
        assert_eq!(
            training_fingerprint(&feats, 1, &pos, &y, &g),
            training_fingerprint(&feats, 1, &neg, &y, &g),
            "-0.0 and 0.0 are the same number and must be the same row",
        );
        let nan_a = vec![f32::NAN; 4];
        let nan_b = vec![f32::from_bits(0x7fc0_0001); 4];
        assert!(nan_b[0].is_nan());
        assert_eq!(
            training_fingerprint(&feats, 1, &nan_a, &y, &g),
            training_fingerprint(&feats, 1, &nan_b, &y, &g),
            "two NaNs are the same missing value however they were produced",
        );
    }

    /// **SB-MLA-009 — blind-well performance travels with the curve, and its ABSENCE travels too.**
    ///
    /// A net-pay number computed from a predicted permeability whose blind-well R² was 0.31 is a
    /// different claim from one computed from a measured permeability, and nothing downstream can
    /// tell which it received unless the curve says. The cautionary case is a delivered project
    /// where a predicted curve reached a training correlation of 0.99 against a blind-well range of
    /// 0.31–0.70 — a factor of three between the number an analyst sees by default and the number
    /// that describes what the curve can actually predict.
    ///
    /// Which is why the second half matters more than the first: where no blind test was run the
    /// record must say so and carry NO NUMBER. A training metric standing in for a blind one is
    /// that 0.99, and it is worse than a blank because it reads as an answer.
    ///
    /// Pure — `blind_record` is the one place the decision is made, so it can be pinned without a
    /// fit. The end-to-end half rides on the SB-MLA-006 provenance test's log-set reader.
    #[test]
    fn a_curve_carries_the_blind_score_or_says_there_was_none_and_never_a_training_one() {
        let sp = SplitReport {
            fit_wells: vec!["SANDI-1".into(), "SANDI-2".into()],
            blind_wells: vec!["SANDI-3".into()],
            fit_rows: 900,
            blind_rows: 300,
            requested_fraction: 0.3,
            achieved_fraction: 0.25,
            seed: 42,
            mode: "well".into(),
            wells_pooled: 3,
        };
        // A flattering training score sits right beside the blind one in the same object — which is
        // the whole hazard, and why the record names the key it took.
        let m = serde_json::json!({ "r2_train": 0.99, "r2_cv": 0.80, "r2_blind": 0.31 });

        let rec = blind_record(&m, Some(&sp), "regression");
        assert_eq!(rec["performed"], serde_json::json!(true));
        assert_eq!(rec["value"], serde_json::json!(0.31), "the BLIND score, never the training one");
        assert_eq!(rec["metric"], serde_json::json!("R2"));
        assert_eq!(rec["protocol"], serde_json::json!("whole wells"));
        assert_eq!(rec["answers_new_well"], serde_json::json!(true));
        assert_eq!(rec["n_blind_wells"], serde_json::json!(1));

        // Sample mode scores the model on depths centimetres from ones it was fitted on, so it
        // does NOT answer "will this work on the next well" — and the record has to say which
        // question was answered, or the number gets quoted as the other one.
        let by_sample = SplitReport { mode: "sample".into(), blind_wells: vec![], ..sp };
        let rec2 = blind_record(&m, Some(&by_sample), "regression");
        assert_eq!(rec2["protocol"], serde_json::json!("random rows, stratified"));
        assert_eq!(rec2["answers_new_well"], serde_json::json!(false));

        // The other side, and the one that matters most. No split → no number at all.
        let none = blind_record(&m, None, "regression");
        assert_eq!(none["performed"], serde_json::json!(false));
        assert!(none.get("value").is_none(), "a run with no blind test must carry no score: {none}");
        assert!(none["why"].as_str().unwrap_or("").contains("no blind test"), "the absence is stated, not implied");

        // A split whose score never arrived is the same absence, not a half-answer.
        let no_score = blind_record(&serde_json::json!({ "r2_train": 0.99 }), Some(&by_sample), "regression");
        assert_eq!(no_score["performed"], serde_json::json!(false));
        assert!(no_score.get("value").is_none(), "an unscored split must not borrow the training number");

        // A classifier reports accuracy, and must not be handed the regression key.
        let cm = serde_json::json!({ "accuracy_train": 0.98, "accuracy_blind": 0.62, "r2_blind": 0.31 });
        let rc = blind_record(&cm, Some(&by_sample), "classification");
        assert_eq!(rc["metric"], serde_json::json!("accuracy"));
        assert_eq!(rc["value"], serde_json::json!(0.62));
    }

    /// **SB-MLA-010 — the deliverable names every model-derived curve it prints, and no other.**
    ///
    /// Pinned from both sides, because either half alone would pass with the wrong implementation.
    ///
    /// The obvious half is that an ML curve appears, with the model, the ORDERED inputs and the blind
    /// sentence. The half that decides whether the block is worth printing is the SECOND: a reader
    /// checks a provenance table to answer "is the PERM in this report measured?", so a table listing
    /// a run whose curves were superseded hours ago is worse than no table — it names a model that
    /// did not make the number on the page. Driving it from `computed_curves.set_id` is what makes
    /// the two agree; a query over `log_sets` alone reads identically and is wrong.
    ///
    /// Third, a deterministic module's log set must NOT be swept in. VSH from a Larionov equation is
    /// not a prediction, and putting it under a heading that says "PREDICTED by a fitted model" would
    /// be the requirement's own defect committed in the opposite direction.
    #[test]
    fn a_deliverable_names_every_model_derived_curve_it_prints_and_no_superseded_one() {
        use crate::ancestry::{LogSetSpec, create_log_set, write_computed_curves_versioned};
        let conn = duckdb::Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let well = uuid::Uuid::new_v4();
        crate::db::insert_well(&conn, well, "SANDI-1", None, None, Some(0.0)).unwrap();
        let id = well.to_string();
        let depth: Vec<f32> = (0..5).map(|i| 1000.0 + i as f32).collect();
        let vals = vec![1.0f32; 5];

        let ml_params = |score: f64| {
            serde_json::json!({
                "algorithm": "rf",
                "model_name": "PERM_FROM_CORE",
                "target": "PERM_CORE",
                "train_hash": "0123456789abcdef",
                "blind": { "performed": true, "metric": "R2", "value": score,
                           "protocol": "whole wells", "answers_new_well": true,
                           "n_blind_wells": 2, "n_blind_rows": 300 },
            })
            .to_string()
        };
        // The order is the apply contract, so it is the order the block must print.
        let inputs = serde_json::to_string(&["GR", "RHOB", "NPHI"]).unwrap();

        // Run 1, then run 2 over the SAME curve name: the second write deletes the first's rows.
        let mk = |score: f64| {
            let spec = LogSetSpec {
                set_name: "ML".into(),
                module: "ml:regression:rf".into(),
                params_json: ml_params(score),
                inputs_json: inputs.clone(),
            };
            let (set_id, _) = create_log_set(&conn, &id, &spec).unwrap();
            write_computed_curves_versioned(&conn, &id, &depth, &[("PERM_ML", &vals[..])], &set_id).unwrap();
        };
        mk(0.11);
        mk(0.62);

        // A deterministic module, live on the same well.
        let eq = LogSetSpec {
            set_name: "VSH".into(),
            module: "equation:vsh_linear".into(),
            params_json: "{}".into(),
            inputs_json: "[\"GR\"]".into(),
        };
        let (eq_set, _) = create_log_set(&conn, &id, &eq).unwrap();
        write_computed_curves_versioned(&conn, &id, &depth, &[("VSH", &vals[..])], &eq_set).unwrap();

        let rows = ml_provenance(&conn, &id);
        assert_eq!(rows.len(), 1, "one live ML curve, one row - not one per run ever made: {rows:?}");
        let r = &rows[0];
        assert_eq!(r.curves, "PERM_ML");
        assert_eq!(r.model, "PERM_FROM_CORE");
        assert_eq!(r.features, "GR, RHOB, NPHI", "printed in the order the model was fitted in");
        assert!(r.blind.contains("0.620"), "the SURVIVING run's blind score: {}", r.blind);
        assert!(!r.blind.contains("0.110"), "the superseded run's score must not be on the page");
        assert!(r.train_hash.starts_with("0123"), "the rows that made it are quotable: {}", r.train_hash);

        // The printed cells, which is what both renderers consume.
        let cells = r.cells();
        assert_eq!(cells.len(), ML_PROV_HEADERS.len(), "a cell per column, or one renderer drops a fact");
        assert!(cells[0].contains("a prediction of PERM_CORE"), "the target is named beside the curve: {}", cells[0]);
        assert!(ML_PROV_CAVEAT.contains("PREDICTED"), "the caveat is the requirement's own sentence");
        assert!(ML_PROV_CAVEAT.is_ascii(), "the PDF writer replaces non-ASCII, so the two documents would differ");

        // The other side: a well with no ML curve gets no block at all, rather than an empty table
        // under a heading that implies there is a model somewhere.
        let clean = uuid::Uuid::new_v4();
        crate::db::insert_well(&conn, clean, "SANDI-2", None, None, Some(0.0)).unwrap();
        assert!(ml_provenance(&conn, &clean.to_string()).is_empty());
    }

    /// **SB-MLA-060 — no vendor model or weight file is read, converted or imported.**
    ///
    /// This one is already true, so the test is not a fix: it is the LOCK. The boundary would be
    /// crossed for an entirely reasonable-sounding product reason — "let the customer keep using the
    /// model they already trained" — and the cost of crossing it is not recoverable, so it must fail
    /// the build rather than be caught in review. Reading a weight file to apply it is using the
    /// capability; reading it to understand it is reconstruction. Neither is available.
    ///
    /// Three checks, because there are three doors. A DEPENDENCY that can parse a model artifact is
    /// the widest one — a crate added for some other reason brings the capability with it. A Python
    /// IMPORT is the same door on the other side of the subprocess boundary, where `cargo` cannot
    /// see it. And the SOURCE of model bytes is the invariant itself: the only bytes any runner
    /// deserializes come from a buffer handed to it on stdin, which came from SandiBumi's own
    /// `ml_models` table — no runner opens a file at all.
    ///
    /// Interchange with an incumbent stays possible where the requirement allows it: the vendor's
    /// *outputs*, exported as ordinary curves, come in through LAS and DLIS like any other log.
    #[test]
    fn no_code_path_reads_a_vendor_model_or_weight_file() {
        use std::path::Path;
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));

        // 1. Dependencies. A model-format reader in the manifest is the capability, whether or not
        //    anything calls it yet.
        let manifest = std::fs::read_to_string(root.join("Cargo.toml")).expect("Cargo.toml");
        for crate_name in [
            "onnxruntime", "tract-onnx", "tract-core", "tch", "candle-core", "burn",
            "tensorflow", "safetensors", "hdf5", "netcdf",
        ] {
            assert!(
                !manifest.lines().any(|l| l.trim_start().starts_with(crate_name)),
                "'{crate_name}' can read a trained-model artifact - SB-MLA-060 forbids the capability, \
                 not merely its use",
            );
        }

        // 2. The subprocess side. cargo cannot see a Python import, and the runners are strings.
        for (which, src) in [
            ("train", ml_runner()),
            ("leaderboard", ml_eval_runner()),
            ("apply", ml_apply_runner()),
        ] {
            for module in ["torch", "tensorflow", "keras", "onnx", "h5py", "tflite"] {
                assert!(
                    !src.contains(&format!("import {module}")),
                    "the {which} runner imports {module}, which exists to read somebody else's weights",
                );
            }
            // 3. The invariant. No runner opens a file — every byte it deserializes arrived on
            //    stdin from SandiBumi's own table.
            assert!(
                !src.contains("open("),
                "the {which} runner opens a file; model bytes must arrive on stdin from ml_models",
            );
        }
        assert!(
            ML_APPLY_RUNNER.contains("joblib.load(_io.BytesIO(blob))"),
            "the apply runner must deserialize from the in-memory blob it was handed, never a path",
        );
        assert_eq!(
            ML_APPLY_RUNNER.matches("joblib.load").count(),
            1,
            "one load site, or the one that is checked is not the only one",
        );

        // 4. And no file-format handler anywhere names a model artifact. A dialog filter is how the
        //    first one would arrive: the reader gets written because the picker already offers it.
        let mut offenders: Vec<String> = Vec::new();
        let scan = |dir: std::path::PathBuf, ext: &str, out: &mut Vec<String>| -> usize {
            let Ok(entries) = std::fs::read_dir(&dir) else { return 0;
            };
            let mut seen = 0usize;
            for e in entries.flatten() {
                let p = e.path();
                if !p.extension().map(|x| x == ext).unwrap_or(false) {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&p) else { continue;
                };
                seen += 1;
                for bad in [".onnx", ".hdf5", ".caffemodel", ".tflite", ".safetensors", ".ckpt", ".pth"] {
                    // This very test names them, so it cannot be its own offender.
                    if text.contains(bad) && !p.ends_with("ml.rs") {
                        out.push(format!("{} names {bad}", p.display()));
                    }
                }
            }
            seen
        };
        let rs = scan(root.join("src"), "rs", &mut offenders);
        let ts = scan(root.parent().expect("repo root").join("src").join("ui"), "ts", &mut offenders);
        assert!(offenders.is_empty(), "a vendor model artifact is named in the source: {offenders:?}");
        // A file scan that found nothing passes for the wrong reason, which on a check this
        // load-bearing is worse than a failure — it would go on passing after the tree moved.
        assert!(rs > 40 && ts > 20, "the scan reached {rs} Rust and {ts} TypeScript files - it is looking in the wrong place");
    }

    /// SB-MLA-001. Every parameter the runner reads must go through `P`, which records what was
    /// actually used and whether it was a default. A stray `p.get` is the whole defect — it reads
    /// a value, changes the answer with it, and leaves nothing in the record — and `cargo check`
    /// cannot see it, because the runner is a string.
    ///
    /// The second assertion is the one that would have caught a real mistake made writing this:
    /// a blanket rewrite of `p.get(` also rewrites the one inside `P` itself, and `P` calling `P`
    /// is a stack overflow at RUN time, in a subprocess, on a machine with scikit-learn — which
    /// the green gate would never reach.
    #[test]
    fn every_parameter_the_runner_reads_is_recorded_as_supplied_or_defaulted() {
        for (name, src) in [("run", ml_runner()), ("eval", ml_eval_runner())] {
            assert!(
                !src.contains("p.get("),
                "{name} runner reads a parameter without recording it - use P(p, key, default)",
            );
            assert!(src.contains("def P(p, key, default):"), "{name} runner is missing the recorder");
        }
        // P must not call itself. `dict.get(p, key)` is the un-rewritable spelling.
        let body = ml_runner();
        let start = body.find("def P(p, key, default):").expect("recorder present");
        let end = body[start..].find("def P_used").expect("P_used follows P") + start;
        assert!(
            body[start..end].contains("dict.get(p, key)"),
            "the recorder must read the dict directly, or a rewrite of p.get turns it into infinite recursion",
        );
        // And the record has to reach the caller, or none of the above is observable.
        assert!(body.contains(r#"metrics["effective_params"] = EFFECTIVE"#), "the record is never emitted");
    }

    /// The percentage is a share of the DATA; the thing held back is a whole WELL. The lopsided
    /// case is the one that matters and the one a well-count split got wrong: five wells of
    /// 3000/1000/500/300/200 rows asked for 30% must land near 1500 ROWS, where "two of the five
    /// wells" would give either 12% or 68% of the rock depending on which two the shuffle drew.
    ///
    /// Pinned from both sides. Too small an ask still yields ONE blind well rather than none, and
    /// 1.0 still leaves one well to fit on — a blind test that silently produces no blind well is
    /// the clean-looking nothing SB-CORE-002 forbids, and a "split" with nothing to train on is
    /// that failure mirrored. And a well holding most of the field is NOT held out for a 30% test:
    /// without that, the guarantee could be met by a fallback that grabs the first shuffled well
    /// and calls 97% a 30% split.
    #[test]
    fn a_share_of_the_samples_is_reached_with_whole_wells_and_always_leaves_one_on_each_side() {
        let rows = |c: &[usize], b: &[usize]| -> usize { b.iter().map(|&i| c[i]).sum() };

        // Five EQUAL wells: 30% of the data is 1.5 wells' worth, so either 1 or 2 lands 10 points
        // off and the pick is the seed's. What must hold is that it is one of those two - never 0,
        // never 3.
        let equal = [1000usize; 5];
        let b = split_blind_wells(&equal, 0.3, 42);
        assert!((1..=2).contains(&b.len()), "1.5 wells' worth is 1 or 2, got {}", b.len());

        // Five LOPSIDED wells - the case that made the old well-count split wrong. Asking for 30%
        // of 5000 rows (1500) must land near 1500 rows, NOT on "two of the five wells", which here
        // would be either 600 rows (12%) or 3400 (68%) depending on the draw.
        let lop = [3000usize, 1000, 500, 300, 200];
        for seed in 1..30u64 {
            let b = split_blind_wells(&lop, 0.3, seed);
            let got = rows(&lop, &b);
            assert!(
                (900..=2100).contains(&got),
                "seed {seed}: asked 1500 rows, got {got} from wells {b:?}"
            );
        }

        // A well that is most of the field cannot be held out for a 30% test, and the fallback is
        // the CLOSEST well rather than the first shuffled one.
        let whale = [10_000usize, 400, 300];
        for seed in 1..30u64 {
            let b = split_blind_wells(&whale, 0.3, seed);
            assert!(!b.contains(&0), "seed {seed}: the 10k-row well is not 30% of anything");
        }

        // Floors and degenerate asks.
        assert_eq!(split_blind_wells(&equal, 0.01, 42).len(), 1, "a tiny ask still holds one well");
        assert_eq!(split_blind_wells(&equal, 1.0, 42).len(), 4, "all-blind still leaves one to fit on");
        assert!(split_blind_wells(&[1000], 0.5, 42).is_empty(), "one well cannot be split");
        assert!(split_blind_wells(&equal, 0.0, 42).is_empty(), "no split asked for");
        assert!(split_blind_wells(&[0, 0, 0], 0.3, 42).is_empty(), "no rows, nothing to divide");

        // Every index is a real well, and no well is on both sides of the line.
        let seven = [900usize, 100, 400, 250, 800, 150, 600];
        let b = split_blind_wells(&seven, 0.4, 1);
        assert!(b.iter().all(|&i| i < 7));
        let mut u = b.clone();
        u.dedup();
        assert_eq!(u, b, "a well is held out once or not at all");
    }

    /// Jauhar, 2026-08-07: *"real 30% of data, from existing assume 10000 of data, random sample
    /// 3000 data from there with similar statistic taken to be tested as blind"*. Two claims, and
    /// the test pins both because either alone would pass a wrong implementation.
    ///
    /// EXACTLY 3000 of 10000 — a plain per-stratum rounding drifts (ten strata of 1000 at 30% is
    /// fine, but ten of 55 rounds to 170 against a target of 165), and a user who asked for 3000
    /// should get 3000, not "about 3000".
    ///
    /// And REPRESENTATIVE — every stratum contributes its own 30%, which is the entire difference
    /// between this and a flat random draw. Pinned on a deliberately lopsided population where a
    /// flat draw would routinely miss the rare stratum: without stratification the rarest class
    /// lands wholly on one side often enough to make a blind accuracy meaningless, and nothing
    /// downstream could tell.
    #[test]
    fn a_sample_split_draws_the_exact_count_and_keeps_every_stratum_in_proportion() {
        // 10 000 rows, ten strata, deliberately unequal: 5 000 / 2 000 / 1 000 / … / 20.
        let sizes = [5000usize, 2000, 1000, 700, 500, 400, 200, 120, 60, 20];
        let mut strata: Vec<i64> = Vec::new();
        for (s, n) in sizes.iter().enumerate() {
            strata.extend(std::iter::repeat(s as i64).take(*n));
        }
        assert_eq!(strata.len(), 10_000);

        let mask = split_blind_samples(&strata, 0.30, 42);
        let held = mask.iter().filter(|v| **v > 0.5).count();
        assert_eq!(held, 3000, "asked for 3000 of 10000 rows");

        // Each stratum contributes its own share, within one row of rounding plus the total
        // correction. A flat random draw would satisfy the count above and fail this.
        let mut at = 0usize;
        for (s, n) in sizes.iter().enumerate() {
            let got = mask[at..at + n].iter().filter(|v| **v > 0.5).count();
            let want = (*n as f64 * 0.30).round() as usize;
            assert!(
                got.abs_diff(want) <= 2,
                "stratum {s} ({n} rows): held {got}, proportional share is {want}"
            );
            assert!(got > 0 && got < *n, "stratum {s} keeps rows on both sides");
            at += n;
        }
    }

    /// A stratum of ONE cannot be divided, and the row goes to the FIT side. Blind is where a score
    /// is computed, and a class the model was never shown scores zero for a reason that is not the
    /// model's — so the undividable row is spent on training, where it at least teaches something.
    ///
    /// The floors from the well split hold here too, and for the same reason: a blind test that
    /// produces no blind row, or leaves nothing to fit on, is the clean-looking nothing
    /// SB-CORE-002 forbids.
    #[test]
    fn an_undividable_stratum_goes_to_the_fit_side_and_both_sides_keep_rows() {
        // Four singleton strata beside one real one.
        let strata: Vec<i64> = vec![0, 1, 2, 3, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9];
        let mask = split_blind_samples(&strata, 0.5, 7);
        for i in 0..4 {
            assert!(mask[i] < 0.5, "a stratum of one row is not held blind (row {i})");
        }
        let held = mask.iter().filter(|v| **v > 0.5).count();
        assert!(held > 0 && held < strata.len(), "both sides carry rows");

        // Degenerate asks, pinned from both sides.
        assert!(split_blind_samples(&[0, 0, 0], 0.0, 1).iter().all(|v| *v < 0.5), "no split asked for");
        assert!(split_blind_samples(&[0], 0.5, 1).iter().all(|v| *v < 0.5), "one row cannot be split");
        let all = split_blind_samples(&vec![0i64; 20], 1.0, 1);
        assert!(all.iter().any(|v| *v < 0.5), "all-blind still leaves something to fit on");

        // Seeded and reproducible - SB-MLA-008.
        assert_eq!(split_blind_samples(&strata, 0.5, 7), split_blind_samples(&strata, 0.5, 7));
        let pop: Vec<i64> = (0..500).map(|i| i % 5).collect();
        assert_ne!(
            split_blind_samples(&pop, 0.3, 1),
            split_blind_samples(&pop, 0.3, 2),
            "the seed must actually choose the rows"
        );
    }

    /// A classifier stratifies on the CLASS; a regressor has no classes, so it stratifies on
    /// deciles of the target. Raw values would give a continuous target as many strata as rows, and
    /// every one of them would be a stratum of one — which the guard above sends to the fit side,
    /// leaving nothing blind at all. This pins the boundary between the two readings.
    #[test]
    fn a_continuous_target_is_stratified_by_decile_and_a_class_target_by_class() {
        let classes: Vec<f32> = vec![0.0, 0.0, 1.0, 1.0, 2.0, 2.0];
        assert_eq!(strata_for(&classes, true), vec![0, 0, 1, 1, 2, 2]);

        // 100 distinct porosities: as classes that would be 100 strata of one.
        let cont: Vec<f32> = (0..100).map(|i| i as f32 * 0.003).collect();
        assert_eq!(strata_for(&cont, true).len(), 100);
        let dec = strata_for(&cont, false);
        let mut uniq: Vec<i64> = dec.clone();
        uniq.sort_unstable();
        uniq.dedup();
        assert!(uniq.len() <= 10 && uniq.len() >= 8, "deciles, got {} strata", uniq.len());
        assert!(dec[0] < dec[99], "the strata follow the target, low to high");

        // And the whole point: the continuous target still splits.
        let mask = split_blind_samples(&dec, 0.3, 3);
        let held = mask.iter().filter(|v| **v > 0.5).count();
        assert_eq!(held, 30, "30 of 100 rows");
    }

    /// The fraction the user typed and the fraction they got are different numbers whenever whole
    /// wells cannot divide the rows exactly — which is most of the time. Reporting only the request
    /// would make the blind score a claim about an unstated amount of rock, so the two are pinned
    /// to travel together and the achieved one is pinned to be the truth about the ROWS, not a copy
    /// of the ask.
    #[test]
    fn the_split_reports_the_share_of_data_it_reached_not_the_share_it_was_asked_for() {
        let counts = [3000usize, 1000, 500, 300, 200];
        let total: usize = counts.iter().sum();
        let blind = split_blind_wells(&counts, 0.3, 42);
        let blind_rows: usize = blind.iter().map(|&i| counts[i]).sum();
        let achieved = blind_rows as f64 / total as f64;

        assert!(blind_rows > 0 && blind_rows < total, "both sides carry rows");
        assert!(
            (achieved - 0.3).abs() < 0.2,
            "asked 30% of the data, reached {:.1}% - the target is on ROWS",
            achieved * 100.0
        );
        // The whole point: it is allowed to miss, and the miss must be visible rather than rounded
        // away into the requested number.
        assert!(
            (achieved * (total as f64) - blind_rows as f64).abs() < 1e-9,
            "the achieved fraction is computed from the rows, not restated from the request"
        );
    }

    /// A blind score that moves when nothing changed cannot be cited, so the shuffle is seeded and
    /// the seed travels in the request (SB-MLA-008). The second half matters as much: if the seed
    /// were ignored the split would be a fixed prefix, and "random" would be a claim rather than a
    /// behaviour — every study in the field would hold out the same wells.
    #[test]
    fn the_same_seed_splits_the_same_wells_and_a_different_seed_does_not() {
        let c = [700usize, 300, 1200, 450, 900, 150, 600, 800, 250, 1100, 350, 500];
        assert_eq!(split_blind_wells(&c, 0.25, 7), split_blind_wells(&c, 0.25, 7));
        let mut differs = false;
        for s in 1..40u64 {
            if split_blind_wells(&c, 0.25, s) != split_blind_wells(&c, 0.25, 7) {
                differs = true;
                break;
            }
        }
        assert!(differs, "the seed must actually choose the wells, not decorate a fixed order");
    }

    /// SB-MLA-T13 on the python path. When SOME apply wells have data the run proceeds, so the
    /// whole-run `n_apply == 0` refusal never fires and the empty wells fall through to the
    /// write loop — the case that was writing an all-NaN curve and calling it a warning. The
    /// refusal must name WHICH emptiness it is: masked out and never measured call for opposite
    /// fixes (widen the mask, or go and find the curve), and "no complete samples" said both.
    #[test]
    fn a_well_with_nothing_to_predict_names_which_emptiness_it_is() {
        let aw = |depth: usize, masked: usize| ApplyWell {
            well_id: "W".into(),
            depth: vec![0.0; depth],
            idx: vec![],
            masked,
            error: None,
        };

        let never_measured = no_rows_reason(&aw(100, 0));
        assert!(
            never_measured.contains("input curve") && !never_measured.contains("mask"),
            "nothing masked -> the cause is the data, not the mask: {never_measured:?}",
        );

        let all_masked = no_rows_reason(&aw(100, 100));
        assert!(
            all_masked.contains("mask") && all_masked.contains("100"),
            "everything masked -> the cause is the mask, and it states how many: {all_masked:?}",
        );

        let both = no_rows_reason(&aw(100, 40));
        assert!(
            both.contains("mask") && both.contains("40") && both.contains("input curve"),
            "a partial mask leaves both causes in play, so both are named: {both:?}",
        );
    }

    /// The blind wells are wells the model never saw. Four wells at 50% leaves two on each side,
    /// and the run must report by NAME which two were fitted and which two were scored — a blind
    /// score is a claim about specific rock, and "70%" does not say whose. Needs sklearn.
    #[test]
    #[ignore]
    fn a_blind_split_scores_the_model_on_wells_it_was_never_fitted_on() {
        use crate::db;
        use duckdb::Connection;
        use std::sync::Mutex;
        use uuid::Uuid;

        let conn = Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let n = 60usize;
        let mut ids = Vec::new();
        for w in 0..4 {
            let id = Uuid::new_v4();
            db::insert_well(&conn, id, &format!("SANDI-{w}"), None, None, Some(0.0)).unwrap();
            let depths: Vec<f32> = (0..n).map(|i| 1000.0 + i as f32).collect();
            // Each well spans its own GR window, so a model fitted on two of them is genuinely
            // extrapolating into the other two - a split by SAMPLE would hide that completely.
            let gr: Vec<f32> = (0..n).map(|i| 20.0 + (w * 60) as f32 + i as f32).collect();
            let rhob: Vec<f32> = (0..n).map(|i| 2.0 + (i % 7) as f32 * 0.05).collect();
            db::insert_standard_curves_as_opened_project(
                &conn, id, depths.clone(), gr.clone(), vec![f32::NAN; n], vec![f32::NAN; n],
                rhob.clone(), vec![f32::NAN; n], vec![f32::NAN; n],
            )
            .unwrap();
            let t: Vec<f32> = (0..n).map(|i| 0.4 - 0.002 * gr[i] + 0.05 * rhob[i]).collect();
            crate::equations::write_computed_curve(&conn, &id.to_string(), &depths, "PHIT_CORE", &t).unwrap();
            ids.push(id.to_string());
        }
        let dbm = Mutex::new(conn);
        if !ml_can_run() {
            eprintln!("skipping: no Python with the ML packages");
            return;
        }

        let mut req = mk_req("regression", &["GR", "RHOB"], Some("PHIT_CORE"), &ids, &ids);
        req.blind_fraction = Some(0.5);
        req.split_seed = Some(11);
        let r = run_ml(&dbm, &req, None);
        assert!(r.error.is_none(), "run failed: {:?}", r.error);

        let sp = r.split.expect("a run with a blind fraction reports the split it performed");
        assert_eq!(sp.blind_wells.len(), 2, "4 wells at 50% is 2 blind");
        assert_eq!(sp.fit_wells.len(), 2);
        for b in &sp.blind_wells {
            assert!(!sp.fit_wells.contains(b), "a well is fitted on or held blind, never both");
        }

        let m = &r.metrics;
        assert!(m.get("r2_blind").and_then(|v| v.as_f64()).is_some(), "a blind score is reported: {m}");
        // The counts are the split, restated from the runner's own view of the rows it received.
        // If they disagreed with the well lists above, one of the two would be describing a run
        // that did not happen.
        assert_eq!(m["n_blind_wells"].as_u64(), Some(2));
        assert_eq!(m["n_fit_wells"].as_u64(), Some(2));
        assert_eq!(
            m["n_fit"].as_u64().unwrap() + m["n_blind"].as_u64().unwrap(),
            m["n_train"].as_u64().unwrap(),
            "every labelled row is on exactly one side of the split",
        );
        // The relation is exactly linear, so a correct blind fit still recovers it. This is what
        // stops the test passing on a run that held out the wells and then quietly fitted on them.
        let r2b = m["r2_blind"].as_f64().unwrap();
        assert!(r2b > 0.99, "the underlying relation is linear, so the blind r2 should be high: {r2b}");
    }

    /// The picture of a blind score names every sampled row and every well by well id, never by
    /// the runner's own index, and an index the run does not know is shown as unknown.
    #[test]
    fn the_blind_picture_names_its_rows_by_well_and_sends_no_runner_index() {
        let ids = vec!["well-a".to_string(), "well-b".to_string()];
        let raw = serde_json::json!({
            "actual": [2.1, 2.2, null], "pred": [2.0, 2.3, 2.4], "group": [1, 0, 7],
            "sampled": 3, "total": 9,
            "hist": { "lo": -0.2, "hi": 0.2, "counts": [1, 5, 2], "outside": 1 },
            "wells": [
                { "group": 1, "n": 6, "r2": 0.9, "rmse": 0.05, "bias": 0.01 },
                { "group": 0, "n": 3, "r2": null, "rmse": 0.07, "bias": -0.02 },
            ],
        });
        let p = blind_plot_for(Some(raw), &ids).expect("a picture the runner sent is kept");
        assert_eq!(p.well, vec!["well-b", "well-a", "?"], "each row by its well, an unknown index as unknown");
        assert_eq!(p.wells[0].well, "well-b");
        assert_eq!(p.wells[1].well, "well-a");
        assert_eq!(p.wells[1].r2, None, "a well with no R2 stays without one, it is not zero");
        assert_eq!(p.actual[2], None, "a missing value stays missing");
        let sent = serde_json::to_value(&p).unwrap();
        assert!(sent.get("group").is_none(), "the runner's index is not sent: {sent}");
        assert!(sent["wells"][0].get("group").is_none(), "nor per well: {sent}");
        assert_eq!(sent["well"][0], "well-b");
        assert!(blind_plot_for(None, &ids).is_none(), "no picture where the runner sent none");
    }

    /// The picture is what the blind score is a score OF, so the two must agree: every blind row
    /// is in the histogram or counted outside it, the wells' row counts add up to the blind rows,
    /// and the wells' errors pooled give back the run's own RMSE and bias. And it is stored
    /// nowhere - not in the run's metrics, not with the saved model, not in a curve's record.
    /// Needs sklearn.
    #[test]
    #[ignore]
    fn the_blind_picture_agrees_with_the_blind_score_and_is_stored_nowhere() {
        use crate::db;
        use duckdb::Connection;
        use std::sync::Mutex;
        use uuid::Uuid;

        let conn = Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let n = 60usize;
        let mut ids = Vec::new();
        for w in 0..4 {
            let id = Uuid::new_v4();
            db::insert_well(&conn, id, &format!("SANDI-{w}"), None, None, Some(0.0)).unwrap();
            let depths: Vec<f32> = (0..n).map(|i| 1000.0 + i as f32).collect();
            let gr: Vec<f32> = (0..n).map(|i| 20.0 + (w * 60) as f32 + i as f32).collect();
            let rhob: Vec<f32> = (0..n).map(|i| 2.0 + (i % 7) as f32 * 0.05).collect();
            db::insert_standard_curves_as_opened_project(
                &conn, id, depths.clone(), gr.clone(), vec![f32::NAN; n], vec![f32::NAN; n],
                rhob.clone(), vec![f32::NAN; n], vec![f32::NAN; n],
            )
            .unwrap();
            // Curved in GR, so a model fitted on two wells misses in the other two and the
            // picture has real errors to agree about.
            let t: Vec<f32> = (0..n).map(|i| 0.4 - 0.002 * gr[i] + 0.05 * rhob[i] + 0.00001 * (gr[i] - 100.0).powi(2)).collect();
            crate::equations::write_computed_curve(&conn, &id.to_string(), &depths, "PHIT_CORE", &t).unwrap();
            ids.push(id.to_string());
        }
        let dbm = Mutex::new(conn);
        if !ml_can_run() {
            eprintln!("skipping: no Python with the ML packages");
            return;
        }

        let mut req = mk_req("regression", &["GR", "RHOB"], Some("PHIT_CORE"), &ids, &ids);
        req.blind_fraction = Some(0.5);
        req.split_seed = Some(11);
        req.save_model_as = Some("PICTURE".into());
        let r = run_ml(&dbm, &req, None);
        assert!(r.error.is_none(), "run failed: {:?}", r.error);
        let sp = r.split.clone().expect("the split is reported");
        let m = &r.metrics;
        let n_blind = m["n_blind"].as_u64().unwrap() as usize;
        let p = r.blind_plot.as_ref().expect("a regression with a blind split sends its picture");

        assert_eq!(p.total, n_blind, "the picture is of the blind rows");
        assert!(p.sampled > 0 && p.sampled <= p.total);
        assert!(p.actual.len() == p.sampled && p.pred.len() == p.sampled && p.well.len() == p.sampled, "one row, one prediction, one well");
        assert!(p.well.iter().all(|w| sp.blind_wells.contains(w)), "every row drawn is from a blind well: {:?}", p.well);
        let in_bins: u64 = p.hist.counts.iter().sum();
        assert_eq!(in_bins + p.hist.outside, n_blind as u64, "every blind row is in a bin or counted outside");
        assert_eq!(p.hist.below + p.hist.above, p.hist.outside, "a row beyond the axis fell off one end or the other");
        assert_eq!(p.wells.len(), 2);
        assert_eq!(p.wells.iter().map(|w| w.n).sum::<usize>(), n_blind, "the wells add up to the blind rows");
        let pooled_mse: f64 = p.wells.iter().map(|w| w.n as f64 * w.rmse * w.rmse).sum::<f64>() / n_blind as f64;
        let pooled_bias: f64 = p.wells.iter().map(|w| w.n as f64 * w.bias).sum::<f64>() / n_blind as f64;
        let rmse = m["rmse_blind"].as_f64().unwrap();
        let bias = m["bias_blind"].as_f64().unwrap();
        assert!(rmse > 1e-4, "the fixture leaves a real error to agree about: {rmse}");
        assert!((pooled_mse.sqrt() - rmse).abs() < 1e-9 * rmse.max(1.0), "the wells pooled give the run's RMSE: {} vs {rmse}", pooled_mse.sqrt());
        assert!((pooled_bias - bias).abs() < 1e-9, "and its bias: {pooled_bias} vs {bias}");

        // Stored nowhere.
        assert!(m.get("blind_plot").is_none(), "not in the metrics the pane and the record read: {m}");
        let conn = dbm.lock().unwrap();
        let models = db::list_ml_models(&conn).unwrap();
        assert_eq!(models.len(), 1, "the model was saved");
        assert!(!models[0].metrics_json.contains("blind_plot"), "not with the saved model");
        assert!(models[0].metrics_json.contains("bias_blind"), "the bias is a score and is kept");
        let in_records: i64 = conn
            .query_row("SELECT count(*) FROM log_sets WHERE params_json LIKE '%blind_plot%'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(in_records, 0, "not in the record of any curve the run wrote");
    }

    /// The sample-mode twin of the test above, on the same four wells, and the contrast between
    /// them is the point. Jauhar asked for a real row-level draw: 30% of the pooled samples, taken
    /// with similar statistics, whatever well each row came from.
    ///
    /// Three things must hold that the well-mode path cannot show. The count is EXACT (four wells
    /// of 60 rows is 240; 30% is 72, not "about 70"). Both sides draw on EVERY well, so the well
    /// lists are deliberately empty rather than listing all four under both headings. And the
    /// balance table comes back, because "similar statistic" is a claim that has to be evidenced
    /// rather than asserted — each well here occupies its own GR window, so an unstratified draw
    /// would show visibly different means. Needs sklearn.
    #[test]
    #[ignore]
    fn a_sample_split_draws_rows_from_every_well_and_reports_how_alike_the_two_sides_are() {
        use crate::db;
        use duckdb::Connection;
        use std::sync::Mutex;
        use uuid::Uuid;

        let conn = Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let n = 60usize;
        let mut ids = Vec::new();
        for w in 0..4 {
            let id = Uuid::new_v4();
            db::insert_well(&conn, id, &format!("SANDI-{w}"), None, None, Some(0.0)).unwrap();
            let depths: Vec<f32> = (0..n).map(|i| 1000.0 + i as f32).collect();
            let gr: Vec<f32> = (0..n).map(|i| 20.0 + (w * 60) as f32 + i as f32).collect();
            let rhob: Vec<f32> = (0..n).map(|i| 2.0 + (i % 7) as f32 * 0.05).collect();
            db::insert_standard_curves_as_opened_project(
                &conn, id, depths.clone(), gr.clone(), vec![f32::NAN; n], vec![f32::NAN; n],
                rhob.clone(), vec![f32::NAN; n], vec![f32::NAN; n],
            )
            .unwrap();
            let t: Vec<f32> = (0..n).map(|i| 0.4 - 0.002 * gr[i] + 0.05 * rhob[i]).collect();
            crate::equations::write_computed_curve(&conn, &id.to_string(), &depths, "PHIT_CORE", &t).unwrap();
            ids.push(id.to_string());
        }
        let dbm = Mutex::new(conn);
        if !ml_can_run() {
            eprintln!("skipping: no Python with the ML packages");
            return;
        }

        let mut req = mk_req("regression", &["GR", "RHOB"], Some("PHIT_CORE"), &ids, &ids);
        req.blind_fraction = Some(0.30);
        req.split_seed = Some(11);
        req.split_mode = Some("sample".into());
        let r = run_ml(&dbm, &req, None);
        assert!(r.error.is_none(), "run failed: {:?}", r.error);

        let sp = r.split.expect("a run with a blind fraction reports the split it performed");
        assert_eq!(sp.mode, "sample");
        assert_eq!(sp.blind_rows + sp.fit_rows, 240, "four wells of 60 labelled rows");
        assert_eq!(sp.blind_rows, 72, "30% of 240 is exact, not approximate");
        assert!((sp.achieved_fraction - 0.30).abs() < 1e-9, "a row draw hits the fraction exactly");
        assert!(
            sp.blind_wells.is_empty() && sp.fit_wells.is_empty(),
            "every well is on both sides, so naming them would say nothing",
        );
        assert_eq!(sp.wells_pooled, 4, "how much rock this is, which the well lists no longer say");

        let m = &r.metrics;
        assert_eq!(m["n_blind"].as_u64(), Some(72), "the runner received the mask Rust drew");
        assert_eq!(m["n_fit"].as_u64(), Some(168));
        // Cross-validation stays grouped by WELL in sample mode, deliberately - so the run carries
        // one score that cannot leak beside the one that can.
        assert!(m.get("r2_cv").and_then(|v| v.as_f64()).is_some(), "a well-grouped CV score too: {m}");

        // "Similar statistic" - evidenced. Each well spans its own GR window, so an unstratified
        // draw would show the two sides' means pulling apart.
        let bal = m["split_balance"].as_array().expect("the balance table travels with the split");
        assert!(bal.iter().any(|e| e["name"] == "(target)"), "the target is compared, not only the inputs");
        for e in bal {
            let (fm, bm) = (e["fit_mean"].as_f64().unwrap(), e["blind_mean"].as_f64().unwrap());
            let sd = e["fit_sd"].as_f64().unwrap().max(1e-9);
            assert!(
                (fm - bm).abs() < 0.25 * sd,
                "{}: fit mean {fm:.4} against blind mean {bm:.4} is not a representative draw",
                e["name"],
            );
        }
    }

    /// SB-MLA-T13 end to end: a two-well clustering run where one well is clusterable and one
    /// carries no reading. The good well is written; the empty well is REFUSED, and refused
    /// before a log set is allocated — a run that reports failure must not also version an
    /// interpretation. Needs sklearn.
    #[test]
    #[ignore]
    fn an_empty_well_beside_a_good_one_is_refused_and_writes_nothing() {
        use crate::db;
        use duckdb::Connection;
        use std::sync::Mutex;
        use uuid::Uuid;

        let conn = Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let n = 40usize;
        let depths: Vec<f32> = (0..n).map(|i| 1000.0 + i as f32).collect();
        let nan = || vec![f32::NAN; n];

        let good = Uuid::new_v4();
        db::insert_well(&conn, good, "SANDI-GOOD", None, None, Some(0.0)).unwrap();
        db::insert_standard_curves_as_opened_project(
            &conn, good, depths.clone(),
            (0..n).map(|i| 20.0 + (i as f32 * 3.0) % 110.0).collect(),
            nan(), nan(), nan(), nan(), nan(),
        )
        .unwrap();

        let empty = Uuid::new_v4();
        db::insert_well(&conn, empty, "SANDI-EMPTY", None, None, Some(0.0)).unwrap();
        db::insert_standard_curves_as_opened_project(&conn, empty, depths.clone(), nan(), nan(), nan(), nan(), nan(), nan())
            .unwrap();

        let (gid, eid) = (good.to_string(), empty.to_string());
        let dbm = Mutex::new(conn);
        if !ml_can_run() {
            eprintln!("skipping: no Python with the ML packages");
            return;
        }
        let r = run_ml(&dbm, &mk_req("clustering", &["GR"], None, &[], &[gid.clone(), eid.clone()]), None);
        assert!(r.error.is_none(), "the run itself succeeds - one well had data: {:?}", r.error);

        let good_res = r.wells.iter().find(|w| w.well_id == gid).expect("good well reported");
        assert!(good_res.error.is_none() && good_res.rows_predicted > 0, "good well: {good_res:?}");

        let empty_res = r.wells.iter().find(|w| w.well_id == eid).expect("empty well reported");
        let msg = empty_res.error.clone().unwrap_or_default();
        assert!(
            msg.contains("input curve") || msg.contains("curve data"),
            "the empty well must be refused BY NAME, not reported clean: {empty_res:?}",
        );
        assert_eq!(empty_res.rows_predicted, 0);

        // And it wrote nothing: no curve, and no log-set version allocated for it.
        let conn = dbm.lock().unwrap();
        let written: i64 = conn
            .query_row(
                "SELECT count(*) FROM computed_curves WHERE well_id = ?",
                duckdb::params![&eid],
                |r| r.get(0),
            )
            .unwrap_or(0);
        assert_eq!(written, 0, "a refused well must not leave an all-missing curve behind");
    }

    // --- Saved models ------------------------------------------------------

    /// Two wells with a clean linear relation: WELL A is cored (has the target), WELL B is not.
    /// Returns (db, id_a, id_b).
    fn two_well_db() -> (std::sync::Mutex<duckdb::Connection>, String, String) {
        use crate::db;
        use duckdb::Connection;
        use uuid::Uuid;

        let conn = Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let n = 40usize;
        let mk = |name: &str, with_target: bool| -> String {
            let id = Uuid::new_v4();
            db::insert_well(&conn, id, name, None, None, Some(0.0)).unwrap();
            let depths: Vec<f32> = (0..n).map(|i| 1000.0 + i as f32).collect();
            let gr: Vec<f32> = (0..n).map(|i| 20.0 + i as f32).collect();
            let rhob: Vec<f32> = (0..n).map(|i| 2.0 + (i % 7) as f32 * 0.05).collect();
            db::insert_standard_curves_as_opened_project(
                &conn, id, depths.clone(), gr.clone(), vec![f32::NAN; n], vec![f32::NAN; n],
                rhob.clone(), vec![f32::NAN; n], vec![f32::NAN; n],
            )
            .unwrap();
            if with_target {
                // PHIT = 0.4 - 0.002*GR + 0.05*RHOB — recoverable exactly by a linear fit, so a
                // correctly applied model must reproduce it and a wrongly-ordered one cannot.
                let t: Vec<f32> =
                    (0..n).map(|i| 0.4 - 0.002 * gr[i] + 0.05 * rhob[i]).collect();
                crate::equations::write_computed_curve(&conn, &id.to_string(), &depths, "PHIT_CORE", &t).unwrap();
            }
            id.to_string()
        };
        let a = mk("CORED-1", true);
        let b = mk("BLIND-1", false);
        (std::sync::Mutex::new(conn), a, b)
    }

    /// **SB-MLA-005 — a runtime step is named component by component, and a missing record is not
    /// a mismatch.**
    ///
    /// Pinned from both sides. The obvious half is that a changed version is reported. The half that
    /// decides whether anybody keeps reading these warnings is the second: a model saved before the
    /// record existed must produce NO warning at all. A check that treated "not recorded" as "does
    /// not match" would fire on every model in every project that predates today, and a warning that
    /// fires on everything is one nobody reads when it finally means something.
    #[test]
    fn a_runtime_step_is_named_component_by_component_and_an_unrecorded_one_is_not_a_mismatch() {
        // What the real probe writes: every component it asked about, `null` where it was absent.
        let now = serde_json::json!({
            "python": "3.12.4", "numpy": "2.1.0", "scipy": null,
            "sklearn": "1.6.0", "joblib": "1.4.2", "xgboost": "2.1.0",
        });
        let same = serde_json::json!({
            "python": "3.12.4", "numpy": "2.1.0", "scipy": null,
            "sklearn": "1.5.0", "joblib": "1.4.2", "xgboost": "2.1.0",
        })
        .to_string();
        let notes = runtime_drift(Some(&same), &now);
        assert_eq!(notes.len(), 1, "one note, not one per component");
        assert!(notes[0].contains("sklearn 1.5.0 -> 1.6.0"), "the component is named: {}", notes[0]);
        assert!(!notes[0].contains("numpy"), "a component that matches is not listed: {}", notes[0]);
        assert!(!notes[0].contains("scipy"), "absent then and absent now is not a step: {}", notes[0]);

        // joblib is the SERIALISER. A step here is the one that unpickles the blob, so it must be
        // named rather than folded into "the runtime differs".
        let jl = serde_json::json!({ "joblib": "1.2.0" }).to_string();
        assert!(runtime_drift(Some(&jl), &now)[0].contains("joblib 1.2.0 -> 1.4.2"));

        // Recorded, and now gone: install it, do not match a version.
        let gone = serde_json::json!({ "scipy": "1.14.0" }).to_string();
        assert!(runtime_drift(Some(&gone), &now)[0].contains("scipy 1.14.0 -> not installed"));

        // The reverse, and the case xgboost exists in this record for: the fit had no xgboost, so it
        // ran on the substituted scikit-learn estimator (SB-MLA-012). This machine HAS xgboost, so
        // the same request would fit a different algorithm — the one step a naive "compare the
        // versions we both have" check cannot see, because one side has no version at all.
        let subbed = serde_json::json!({ "xgboost": null }).to_string();
        assert!(
            runtime_drift(Some(&subbed), &now)[0].contains("xgboost not installed -> 2.1.0"),
            "an absence that has become a presence is a runtime step"
        );

        // The other side, and the one that keeps the warning worth reading.
        assert!(runtime_drift(None, &now).is_empty(), "a model with no record cannot have drifted");
        assert!(
            runtime_drift(Some(&now.to_string()), &now).is_empty(),
            "an identical runtime says nothing"
        );
        // A component present now but never recorded is silent: the model predates the probe asking
        // about it, so there is no evidence either way.
        let partial = serde_json::json!({ "python": "3.12.4" }).to_string();
        assert!(runtime_drift(Some(&partial), &now).is_empty());
        // And the mirror: a component the CURRENT probe did not ask about cannot manufacture a step.
        let older_probe = serde_json::json!({ "python": "3.12.4" });
        assert!(runtime_drift(Some(&same), &older_probe).is_empty());
    }

    /// **A model carries the log set it was fitted on, so propagating it needs nothing restated.**
    ///
    /// Jauhar, 2026-08-07: *"user dont need to re input well, data, rerun model again to
    /// propagate"*. The feature list was already locked to the artifact and its ORDER enforced by
    /// the runner; the set those features are READ from was still taken from the caller, so a model
    /// fitted on FINAL porosity could be applied against the live store with nothing saying so —
    /// the same class of defect as a reordered matrix, and the last half of the contract still
    /// outside it.
    ///
    /// Pinned from both sides. A single recorded set is inherited. Every case where there is no ONE
    /// answer returns `None` rather than choosing on the user's behalf — and the three that produce
    /// it are genuinely different situations that happen to demand the same silence: no record at
    /// all, a well read from the live store, and wells read from two different sets.
    #[test]
    fn a_model_carries_the_log_set_it_was_fitted_on_and_never_guesses_between_two() {
        let w = |set: Option<&str>, name: &str| TrainWellRecord {
            well_id: format!("id-{name}"),
            well: name.into(),
            rows: 100,
            masked: 0,
            incomplete: 0,
            set_name: set.map(str::to_string),
            set_id: set.map(|_| "sid".to_string()),
            set_version: set.map(|_| 1),
        };
        let json = |wells: Vec<TrainWellRecord>| {
            serde_json::to_string(&TrainingRecord { mask_curve: None, wells }).unwrap()
        };

        // Every well from one set: that is the set to inherit.
        let one = json(vec![w(Some("FINAL"), "SANDI-1"), w(Some("FINAL"), "SANDI-2")]);
        assert_eq!(training_sets(Some(&one)).as_deref(), Some("FINAL"));

        // Two sets. There is no single answer, and picking one would silently decide which rock the
        // propagation reads - so it declines and the caller's own choice stands.
        let two = json(vec![w(Some("FINAL"), "SANDI-1"), w(Some("RAW"), "SANDI-2")]);
        assert!(training_sets(Some(&two)).is_none(), "two sets have no one answer to inherit");

        // One well read from the live store. The model is NOT "trained on FINAL" - part of it was
        // trained on values that can move - so there is nothing safe to carry forward.
        let mixed = json(vec![w(Some("FINAL"), "SANDI-1"), w(None, "SANDI-2")]);
        assert!(training_sets(Some(&mixed)).is_none(), "a live-store well leaves no frozen set");

        // Nothing recorded, and nothing at all.
        assert!(training_sets(None).is_none(), "a model saved before the record existed");
        assert!(training_sets(Some(&json(vec![]))).is_none(), "no wells, no set");
        assert!(training_sets(Some("not json")).is_none());
    }

    /// **SB-MLA-002 — the training log set is recorded, and a set that has moved is named.**
    ///
    /// The point is not that applying the model is wrong. It is that the rock the model learned from
    /// is no longer what that set name returns, so a re-fit today would not reproduce this model and
    /// a reviewer comparing the two would have nothing to point at. Both drift cases are pinned, and
    /// so is the case that must stay quiet.
    #[test]
    fn a_model_records_the_log_set_its_rows_came_from_and_names_it_when_it_has_moved() {
        use crate::ancestry::{LogSetSpec, create_log_set};
        let conn = duckdb::Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let well = uuid::Uuid::new_v4();
        crate::db::insert_well(&conn, well, "SANDI-1", None, None, Some(0.0)).unwrap();
        let id = well.to_string();
        let spec = LogSetSpec {
            set_name: "FINAL".into(),
            module: "equation:phie".into(),
            params_json: "{}".into(),
            inputs_json: "[]".into(),
        };
        let (v1, ver1) = create_log_set(&conn, &id, &spec).unwrap();
        assert_eq!(ver1, 1);

        let roster = |set_id: Option<&str>, version: Option<i64>| {
            serde_json::to_string(&TrainingRecord {
                mask_curve: None,
                wells: vec![TrainWellRecord {
                    well_id: id.clone(),
                    well: "SANDI-1".into(),
                    rows: 500,
                    masked: 0,
                    incomplete: 0,
                    set_name: Some("FINAL".into()),
                    set_id: set_id.map(str::to_string),
                    set_version: version,
                }],
            })
            .unwrap()
        };

        // Nothing has changed: silence.
        assert!(training_set_drift(&conn, Some(&roster(Some(&v1), Some(1)))).is_empty());

        // Somebody re-ran porosity. The set name still resolves — to different rock.
        create_log_set(&conn, &id, &spec).unwrap();
        let moved = training_set_drift(&conn, Some(&roster(Some(&v1), Some(1))));
        assert_eq!(moved.len(), 1);
        assert!(moved[0].contains("superseded"), "{}", moved[0]);
        assert!(moved[0].contains("SANDI-1 (FINAL v1 -> v2)"), "named, not merely counted: {}", moved[0]);

        // A set id that is not there at all is a different situation and says so.
        let vanished = training_set_drift(&conn, Some(&roster(Some("no-such-set"), Some(1))));
        assert_eq!(vanished.len(), 1);
        assert!(vanished[0].contains("no longer exists"), "{}", vanished[0]);

        // A model fitted from the CURRENT store has no set to check, and must not be warned about:
        // it never claimed to come from a frozen set, and inventing a warning would train the reader
        // to ignore the ones that mean something.
        assert!(training_set_drift(&conn, Some(&roster(None, None))).is_empty());
        assert!(training_set_drift(&conn, None).is_empty(), "a model saved before the record existed");
    }

    /// **SB-MLA-004 — the mask's effect is recorded per well, and never confused with a missing
    /// curve.**
    ///
    /// A single "rows not used" count would satisfy a careless reading of the requirement and be
    /// useless: masked rows and incomplete rows call for OPPOSITE fixes — widen the mask, or go and
    /// find the missing curve. So both are counted, and the test drives one well of each kind plus
    /// one that is both, and checks the two numbers never borrow from each other.
    #[test]
    fn the_mask_effect_is_recorded_per_well_and_is_never_confused_with_a_missing_curve() {
        use crate::db;
        use uuid::Uuid;
        let conn = duckdb::Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let n = 10usize;
        let depths: Vec<f32> = (0..n).map(|i| 1000.0 + i as f32).collect();
        let gr: Vec<f32> = (0..n).map(|i| 20.0 + i as f32).collect();

        // One well with a complete frame, and a BADHOLE flag over its first three depths.
        let a = Uuid::new_v4();
        db::insert_well(&conn, a, "SANDI-1", None, None, Some(0.0)).unwrap();
        let mut rhob: Vec<f32> = vec![2.3; n];
        // ... and two depths where the TARGET was never measured. Nothing to do with the mask.
        rhob[8] = f32::NAN;
        rhob[9] = f32::NAN;
        db::insert_standard_curves_as_opened_project(
            &conn, a, depths.clone(), gr.clone(), vec![f32::NAN; n], vec![f32::NAN; n], rhob,
            vec![f32::NAN; n], vec![f32::NAN; n],
        )
        .unwrap();
        let flag: Vec<f32> = (0..n).map(|i| if i < 3 { 1.0 } else { 0.0 }).collect();
        crate::equations::write_computed_curve(&conn, &a.to_string(), &depths, "BADHOLE", &flag).unwrap();

        let features = vec!["GR".to_string()];
        let ids = vec![a.to_string()];
        let (_x, y, _g, empty, roster) =
            assemble_training(&conn, &ids, &features, "RHOB", Some(&"BADHOLE".to_string()), None, DepthWindow::default());

        assert!(empty.is_empty(), "the well contributed, so it is not an empty well");
        assert_eq!(y.len(), 5, "10 depths, 3 masked, 2 with no target");
        let r = &roster[0];
        assert_eq!(r.rows, 5);
        assert_eq!(r.masked, 3, "exactly the flagged depths");
        assert_eq!(r.incomplete, 2, "the unmeasured target is NOT the mask's doing");
        assert_eq!(r.rows + r.masked + r.incomplete, n, "every depth is accounted for");
        assert_eq!(r.well, "SANDI-1", "a UUID in a provenance record is not actionable");

        // The other side: the same well with no mask loses nothing to one.
        let (_x2, y2, _g2, _e2, roster2) =
            assemble_training(&conn, &ids, &features, "RHOB", None, None, DepthWindow::default());
        assert_eq!(y2.len(), 8, "the three flagged depths are ordinary rows without a mask");
        assert_eq!(roster2[0].masked, 0, "no mask, nothing attributed to one");
        assert_eq!(roster2[0].incomplete, 2);

        // And the half the counts alone cannot carry: WHICH flag this was. A model recording only
        // "3 samples excluded" cannot be re-run, because the next analyst has no way to know whether
        // that was BADHOLE, a coal flag or a hand-drawn interval — and the requirement asks for the
        // curve "or its explicit absence", which are two different facts rather than a value and a
        // blank. `null` here is the second of them, not a missing field.
        let named = serde_json::to_string(&TrainingRecord {
            mask_curve: Some("BADHOLE".into()),
            wells: roster.clone(),
        })
        .unwrap();
        let back: TrainingRecord = serde_json::from_str(&named).unwrap();
        assert_eq!(back.mask_curve.as_deref(), Some("BADHOLE"));
        assert_eq!(back.wells[0].masked, 3, "the roster survives the wrapper");

        let unmasked =
            serde_json::to_string(&TrainingRecord { mask_curve: None, wells: roster2 }).unwrap();
        let back2: TrainingRecord = serde_json::from_str(&unmasked).unwrap();
        assert!(back2.mask_curve.is_none(), "no mask is recorded as no mask");
        assert!(
            unmasked.contains("\"mask_curve\":null"),
            "written explicitly, so a reader can tell it from a field that was never set: {unmasked}"
        );
    }

    /// A saved model with the boring fields filled in. Deliberately NOT a `Default` impl on
    /// `NewMlModel`: requiring every field at the real call site is the property that makes the
    /// struct worth having, and a `..Default::default()` would hand the omission back.
    fn model_fixture<'a>(
        name: &'a str,
        feature_curves: &'a [String],
        trained_on: &'a [String],
        data: &'a [u8],
        train_hash: Option<&'a str>,
    ) -> crate::db::NewMlModel<'a> {
        crate::db::NewMlModel {
            name,
            task: "regression",
            algorithm: "rf",
            feature_curves,
            target_curve: Some("PERM"),
            params_json: "{}",
            metrics_json: "{}",
            trained_on,
            n_train: 100,
            standardize: true,
            note: None,
            data,
            train_hash,
            training_json: None,
            runtime_json: None,
            sklearn_version: Some("1.5.0"),
        }
    }

    /// **SB-MLA-033.** A fixed basis is a set of numbers only the analyst can supply — a GR
    /// normalised 0–150 and the same GR normalised 0–200 give different clusters and both look
    /// right. So an incomplete or unusable basis is REFUSED by name rather than completed from the
    /// data, which is precisely the thing the user asked to stop doing.
    ///
    /// Pinned from both sides. A complete basis must resolve, or the refusals are just a broken
    /// feature; and the DEFAULT must stay data-derived, or every payload written before this
    /// existed would start refusing.
    #[test]
    fn a_fixed_basis_is_refused_rather_than_completed_when_a_curve_has_no_limits() {
        let feats: Vec<String> = vec!["GR".into(), "RHOB".into()];
        let lim = |c: &str, lo: f64, hi: f64| CurveLimit { curve: c.into(), low: lo, high: hi };

        // Complete and usable — resolves.
        let ok = resolve_norm_basis(
            Some("limits"),
            &[lim("GR", 0.0, 150.0), lim("RHOB", 1.9, 2.9)],
            &feats,
        )
        .expect("a complete basis must resolve");
        match ok {
            NormBasis::Limits(p) => assert_eq!(p, vec![(0.0, 150.0), (1.9, 2.9)]),
            NormBasis::Data => panic!("asked for limits, got the data-derived basis"),
        }

        // One curve uncovered — refused, and the message NAMES it, because "invalid basis" leaves
        // the user checking every row of the table by hand.
        let err = resolve_norm_basis(Some("limits"), &[lim("GR", 0.0, 150.0)], &feats).unwrap_err();
        assert!(err.contains("RHOB"), "the uncovered curve must be named: {err}");
        assert!(!err.to_lowercase().contains("gr,"), "the covered curve must not be blamed: {err}");

        // Inverted and zero-width pairs are refused too. Both have a plausible-looking repair —
        // swap them, nudge them apart — and both would silently change the transform.
        for (lo, hi) in [(150.0, 0.0), (150.0, 150.0)] {
            let e = resolve_norm_basis(
                Some("limits"),
                &[lim("GR", lo, hi), lim("RHOB", 1.9, 2.9)],
                &feats,
            )
            .unwrap_err();
            assert!(e.contains("GR"), "the bad pair must be named: {e}");
        }

        // The other side: nothing declared is the data-derived basis, exactly as before this
        // existed. An older payload carries neither field and must run unchanged.
        for basis in [None, Some(""), Some("data")] {
            assert!(
                matches!(resolve_norm_basis(basis, &[], &feats), Ok(NormBasis::Data)),
                "{basis:?} must stay data-derived"
            );
        }
        // An unrecognised value is refused rather than falling through to either branch.
        assert!(resolve_norm_basis(Some("minmax"), &[], &feats).is_err());
    }

    /// **SB-MLA-033, the silent half.** The basis reaches the runner as bare positions, so a pair
    /// out of step with the matrix would normalise GR by RHOB's range — and that computes, plots and
    /// ships. Limits are therefore matched BY NAME and re-ordered into the resolved feature order,
    /// the same discipline the ordered-feature contract follows, for the same reason.
    ///
    /// Pinned from both sides: supplied out of order they must follow the FEATURES, and a
    /// case-different name must still match, or a user typing `gr` would get a spurious refusal.
    #[test]
    fn fixed_limits_follow_the_feature_order_not_the_order_they_were_supplied_in() {
        let feats: Vec<String> = vec!["GR".into(), "RHOB".into(), "NPHI".into()];
        // Supplied in a deliberately different order, one of them lower-cased.
        let limits = vec![
            CurveLimit { curve: "NPHI".into(), low: 0.0, high: 0.6 },
            CurveLimit { curve: "gr".into(), low: 0.0, high: 150.0 },
            CurveLimit { curve: "RHOB".into(), low: 1.9, high: 2.9 },
        ];
        let NormBasis::Limits(pairs) = resolve_norm_basis(Some("limits"), &limits, &feats).unwrap()
        else {
            panic!("expected fixed limits");
        };
        assert_eq!(
            pairs,
            vec![(0.0, 150.0), (1.9, 2.9), (0.0, 0.6)],
            "the basis must be in FEATURE order, not supplied order"
        );
    }

    /// **SB-MLA-033, the reporting half — the add-a-well trap.** On a data-derived basis, adding one
    /// well recomputes every mean and scale, so every boundary expressed in it moves *in the wells
    /// that were already there*. Nothing about the new run looks wrong; the old interpretation
    /// simply no longer means what it did, and both answers are equally plausible on the screen.
    ///
    /// Pinned from both sides, and the second side is what makes the first usable: a retrain on
    /// data that did NOT move the basis must stay quiet, or the note fires on every retrain and
    /// stops being read. The movement is quoted in standard deviations of the OLD basis because
    /// that is the unit every carried-over threshold is already in.
    #[test]
    fn a_retrain_that_moves_the_feature_space_says_so_and_one_that_does_not_stays_quiet() {
        use crate::db;
        let conn = duckdb::Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let feats: Vec<String> = vec!["GR".into(), "RHOB".into()];
        let on: Vec<String> = vec!["A".into()];
        let blob = vec![1u8, 2, 3];

        // The model the name already points at: GR centred on 75 with a spread of 20.
        let basis = |mean: [f64; 2], scale: [f64; 2]| {
            serde_json::json!({
                "norm_basis": "data",
                "standardize_basis_mean": mean,
                "standardize_basis_scale": scale,
            })
        };
        let first = basis([75.0, 2.4], [20.0, 0.15]).to_string();
        let mut fixture = model_fixture("PERM_RF", &feats, &on, &blob, None);
        fixture.metrics_json = &first;
        let (_, stored) = db::insert_ml_model(&conn, &fixture).unwrap();
        assert_eq!(stored, "PERM_RF");

        // Retrain after adding a shalier well: GR's centre moves half a standard deviation of the
        // basis the earlier model was reading in.
        let moved = basis([85.0, 2.4], [24.0, 0.15]);
        let note = basis_shift_note(&conn, "PERM_RF", "PERM_RF_1", &moved, &feats)
            .expect("a basis that moved must be reported");
        assert!(note.contains("RESCALED"), "{note}");
        assert!(note.contains("GR"), "the largest mover must be named: {note}");
        assert!(note.contains("0.50"), "the shift is in OLD standard deviations: {note}");
        assert!(note.contains("120%"), "the spread change must be quoted: {note}");
        assert!(note.contains("Fixed limits"), "the fix must be named: {note}");

        // Quiet where nothing moved — same data, same space, nothing to warn about.
        assert!(
            basis_shift_note(&conn, "PERM_RF", "PERM_RF_1", &basis([75.0, 2.4], [20.0, 0.15]), &feats)
                .is_none(),
            "an unchanged basis must not produce a note"
        );
        // Quiet where there was no earlier model of that name: nothing was replaced.
        assert!(
            basis_shift_note(&conn, "PERM_RF", "PERM_RF", &moved, &feats).is_none(),
            "a first save has nothing to compare against"
        );
        // A basis over different inputs is not comparable, and says so rather than lining the
        // vectors up by position — that would compare GR's mean against RHOB's.
        let other: Vec<String> = vec!["GR".into(), "NPHI".into()];
        let mismatch = basis_shift_note(&conn, "PERM_RF", "PERM_RF_1", &moved, &other)
            .expect("a feature-list change must be reported, not silently skipped");
        assert!(mismatch.contains("different inputs"), "{mismatch}");
    }

    #[test]
    fn a_retrained_model_never_overwrites_the_one_a_delivered_curve_was_made_with() {
        use crate::db;
        let conn = duckdb::Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let feats = vec!["GR".to_string()];
        let blob = vec![1u8, 2, 3];
        let one: Vec<String> = vec!["A".into()];
        let two: Vec<String> = vec!["A".into(), "B".into()];
        let (_, first) = db::insert_ml_model(&conn, &model_fixture("PERM_RF", &feats, &one, &blob, Some("aaaa"))).unwrap();
        let (_, second) = db::insert_ml_model(&conn, &model_fixture("PERM_RF", &feats, &two, &blob, Some("bbbb"))).unwrap();
        assert_eq!(first, "PERM_RF");
        assert_eq!(second, "PERM_RF_1", "a second fit is a NEW model, not a replacement");
        assert_eq!(db::list_ml_models(&conn).unwrap().len(), 2);
    }

    /// **SB-MLA-007 — a model a delivered curve cites is not deletable without a word, and one
    /// nothing cites is.**
    ///
    /// Deleting a cited model corrupts nothing: the curve keeps its numbers. It does something
    /// quieter and more expensive — the curve goes on naming a model id that resolves to nothing, so
    /// the provenance block in a report names something nobody can produce, and the failure surfaces
    /// in front of a client months later as a question that cannot be answered.
    ///
    /// Pinned from both sides, because the second is what decides whether the first is any use. A
    /// check that flagged every model would be one people learn to click past, so a model nothing
    /// cites must come back clean — and so must one whose log set carries no curves, since a
    /// superseded version is not in the deliverable and protecting it would make the refusal noise.
    #[test]
    fn a_model_a_delivered_curve_cites_is_not_deletable_without_a_word() {
        use crate::db;
        use crate::ancestry::{LogSetSpec, create_log_set, write_computed_curves_versioned};
        use uuid::Uuid;

        let conn = duckdb::Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let well = Uuid::new_v4();
        db::insert_well(&conn, well, "SANDI-CITE", None, None, Some(0.0)).unwrap();
        let well_id = well.to_string();

        let feats: Vec<String> = vec!["GR".into()];
        let on: Vec<String> = vec!["SANDI-CITE".into()];
        let blob = vec![1u8, 2, 3];
        let (cited_id, _) = db::insert_ml_model(&conn, &model_fixture("CITED", &feats, &on, &blob, None)).unwrap();
        let (lonely_id, _) = db::insert_ml_model(&conn, &model_fixture("LONELY", &feats, &on, &blob, None)).unwrap();

        // A curve made by CITED, recorded the way the fit path records it.
        let depths: Vec<f32> = (0..20).map(|i| 1000.0 + i as f32).collect();
        let vals: Vec<f32> = (0..20).map(|i| 0.1 + i as f32 * 0.001).collect();
        let spec = LogSetSpec {
            set_name: "ML".into(),
            module: "ml:regression:rf".into(),
            params_json: serde_json::json!({ "algorithm": "rf", "model_id": cited_id, "model_name": "CITED" })
                .to_string(),
            inputs_json: "[\"GR\"]".into(),
        };
        let (set_id, _) = create_log_set(&conn, &well_id, &spec).unwrap();
        write_computed_curves_versioned(&conn, &well_id, &depths, &[("PHIT_ML", vals.as_slice())], &set_id).unwrap();

        // The cited one is found, and the citation says WHERE — a refusal naming no curve is one
        // nobody can act on.
        let cited = model_citations(&conn, &cited_id);
        assert_eq!(cited.len(), 1, "the delivered curve must be found: {cited:?}");
        assert_eq!(cited[0].well_name, "SANDI-CITE");
        assert_eq!(cited[0].set_name, "ML");
        assert_eq!(cited[0].curves, vec!["PHIT_ML".to_string()]);

        // The other side. A model nothing cites is clean, or the check becomes noise.
        assert!(
            model_citations(&conn, &lonely_id).is_empty(),
            "a model no curve names must not be protected, or the refusal is one people click past"
        );

        // A log set with no rows is not in any deliverable. Protecting it would flag a model whose
        // curves were re-run and superseded, which is the commonest case of all.
        let empty_spec = LogSetSpec {
            set_name: "ML".into(),
            module: "ml:regression:rf".into(),
            params_json: serde_json::json!({ "model_id": lonely_id }).to_string(),
            inputs_json: "[]".into(),
        };
        create_log_set(&conn, &well_id, &empty_spec).unwrap();
        assert!(
            model_citations(&conn, &lonely_id).is_empty(),
            "a set carrying no curves is not in a deliverable and must not protect its model"
        );
    }

    /// **SB-MLA-007, second half — a curve whose model was force-deleted says the reference is
    /// unresolvable, and one whose model is still there does not.**
    ///
    /// The refusal can be overridden, so the deleted case is reachable by design. Once it happens the
    /// provenance block is the last line of defence: printing the model NAME alone reads as a live
    /// reference, and a report naming a model nobody can produce asserts an audit trail it cannot
    /// honour — which is the hazard the guard exists for, arriving by the one route the guard allows.
    ///
    /// The second assertion is the load-bearing one. A block that marked every row would tell a
    /// reader nothing, so the live case must come back with the bare name.
    #[test]
    fn a_curve_whose_model_was_deleted_says_so_and_one_whose_model_remains_does_not() {
        use crate::db;
        use crate::ancestry::{LogSetSpec, create_log_set, write_computed_curves_versioned};
        use uuid::Uuid;

        let conn = duckdb::Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let well = Uuid::new_v4();
        db::insert_well(&conn, well, "SANDI-GONE", None, None, Some(0.0)).unwrap();
        let well_id = well.to_string();

        let feats: Vec<String> = vec!["GR".into()];
        let on: Vec<String> = vec!["SANDI-GONE".into()];
        let blob = vec![9u8; 8];
        let (doomed, _) = db::insert_ml_model(&conn, &model_fixture("DOOMED", &feats, &on, &blob, None)).unwrap();
        let (kept, _) = db::insert_ml_model(&conn, &model_fixture("KEPT", &feats, &on, &blob, None)).unwrap();

        let depths: Vec<f32> = (0..10).map(|i| 900.0 + i as f32).collect();
        let vals: Vec<f32> = (0..10).map(|i| 0.2 + i as f32 * 0.001).collect();
        for (name, id, curve) in [("ML_A", &doomed, "PERM_A"), ("ML_B", &kept, "PERM_B")] {
            let spec = LogSetSpec {
                set_name: name.into(),
                module: "ml:regression:rf".into(),
                params_json: serde_json::json!({ "model_id": id, "model_name": name }).to_string(),
                inputs_json: "[\"GR\"]".into(),
            };
            let (set_id, _) = create_log_set(&conn, &well_id, &spec).unwrap();
            write_computed_curves_versioned(&conn, &well_id, &depths, &[(curve, vals.as_slice())], &set_id).unwrap();
        }

        // Both models are live: neither row may claim otherwise.
        let before = ml_provenance(&conn, &well_id);
        assert_eq!(before.len(), 2, "both ML log sets carry curves: {before:?}");
        assert!(
            before.iter().all(|r| !r.model.contains("DELETED")),
            "a live model must print as a bare name, or the mark tells a reader nothing: {before:?}"
        );

        db::delete_ml_model(&conn, &doomed).unwrap();

        let after = ml_provenance(&conn, &well_id);
        let gone = after.iter().find(|r| r.curves.contains("PERM_A")).expect("the curve outlives its model");
        let still = after.iter().find(|r| r.curves.contains("PERM_B")).expect("the untouched set is unchanged");
        assert!(
            gone.model.contains("DELETED"),
            "the deliverable must say the reference is unresolvable, not just name it: {}",
            gone.model
        );
        assert!(gone.model.contains("ML_A"), "and must still say WHICH model, or the record is useless");
        assert_eq!(still.model, "ML_B", "the surviving model's row is untouched");
    }

    /// **SB-MLA-017 — a log set written before a cancel says it came from a cancelled run, and one
    /// from a run that finished says nothing.**
    ///
    /// A partially written set is the worst artifact this pane can leave. It is not corrupt and it is
    /// not empty: on the Wells pane it carries the same set name and the same module string a
    /// complete run writes, so it reads as a finished interpretation over a smaller well selection —
    /// and the wells that were cut look like wells somebody chose to exclude.
    ///
    /// The third assertion is the one that would actually bite. The mark shares `params_json` with
    /// the model reference (SB-MLA-006) and the blind record (SB-MLA-009), so a stamp that rebuilt
    /// the object instead of adding to it would erase the provenance it was written to qualify.
    #[test]
    fn a_log_set_written_before_a_cancel_says_so_and_a_completed_one_stays_silent() {
        use crate::db;
        use crate::ancestry::{LogSetSpec, create_log_set};
        use uuid::Uuid;

        let conn = duckdb::Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let well = Uuid::new_v4();
        db::insert_well(&conn, well, "SANDI-CUT", None, None, Some(0.0)).unwrap();
        let well_id = well.to_string();

        let spec = |set: &str| LogSetSpec {
            set_name: set.into(),
            module: "ml:regression:rf".into(),
            params_json: serde_json::json!({
                "algorithm": "rf",
                "model_id": "m-123",
                "model_name": "PERM_RF",
                "blind": { "performed": true, "metric": "r2", "value": 0.81 },
            })
            .to_string(),
            inputs_json: "[\"GR\"]".into(),
        };
        let (cut, _) = create_log_set(&conn, &well_id, &spec("ML_CUT")).unwrap();
        let (whole, _) = create_log_set(&conn, &well_id, &spec("ML_WHOLE")).unwrap();

        // Two of five wells were written before the user pressed Cancel.
        let marked = mark_cancelled_sets(&conn, std::slice::from_ref(&cut), 2, 5);
        assert_eq!(marked, 1, "the set that was written must be marked");

        let read = |set_id: &str| -> serde_json::Value {
            let s: Option<String> = conn
                .query_row("SELECT params_json FROM log_sets WHERE set_id = ?1", duckdb::params![set_id], |r| r.get(0))
                .unwrap();
            serde_json::from_str(&s.unwrap()).unwrap()
        };

        let c = read(&cut);
        assert_eq!(c["cancelled"]["wells_written"], 2);
        assert_eq!(c["cancelled"]["wells_in_scope"], 5);
        assert!(
            c["cancelled"]["note"].as_str().unwrap_or("").contains("cut, not excluded"),
            "the mark is read by a person deciding whether to deliver the curve, so it says so in words: {}",
            c["cancelled"]
        );

        // The mark QUALIFIES the provenance; it must not replace it.
        assert_eq!(c["model_id"], "m-123", "the model reference must survive the stamp");
        assert_eq!(c["blind"]["value"], 0.81, "and so must the blind record");
        assert_eq!(c["algorithm"], "rf");

        // The other side: a run that finished leaves nothing to explain, and a mark on every set
        // would tell a reader nothing.
        let w = read(&whole);
        assert!(w.get("cancelled").is_none(), "a completed run's set must stay silent: {w}");
    }

    /// **SB-MLA-021 — a rejected sample is a class, and it is never drawn as one of the clusters.**
    ///
    /// "This sample is an outlier the model refuses to classify" and "this sample had no RHOB" are
    /// different statements about the rock. Writing both as missing left the class curve unable to
    /// say which, and the aggregate `noise_pct` could only say how much, never where.
    ///
    /// The colour half is the part that would have shipped wrong. Both palette lookups fold an index
    /// back into range with `((i % n) + n) % n`, so `-1` would have painted as a real cluster's
    /// colour — an outlier drawn as a legitimate facies on the log view and in the printed
    /// deliverable, which is worse than the gap it replaced.
    #[test]
    fn a_rejected_sample_is_a_class_of_its_own_and_is_never_coloured_as_a_cluster() {
        // One definition, emitted into the runner rather than written there — the same rule the
        // k-means constants follow, for the same reason: a literal would run and look right.
        let preamble = ml_shared_constants_py();
        assert!(
            preamble.contains(&format!("CLUSTER_REJECT = {CLUSTER_REJECT}")),
            "the runner preamble must carry the reject code:\n{preamble}"
        );
        assert!(CLUSTER_REJECT < 0, "the reject code must sort below every cluster id");
        assert!(
            ML_RUNNER_BODY.contains("out[labels < 0] = CLUSTER_REJECT"),
            "the runner must WRITE the reject code, not leave the sample missing"
        );
        assert!(
            !ML_RUNNER_BODY.contains("# DBSCAN noise (-1) stays NaN"),
            "the old conflating behaviour must be gone, not merely supplemented"
        );

        // The colour separation. A reject must not collide with ANY cluster colour, including the
        // one the modulo wrap would have handed it.
        let reject = crate::composite::facies_color_for_test(CLUSTER_REJECT);
        for c in 0..24i64 {
            assert_ne!(
                crate::composite::facies_color_for_test(c),
                reject,
                "cluster {c} shares the reject colour, so an outlier prints as real rock"
            );
        }
        // Any negative, not only this code: an unrecognised class must not be painted as rock.
        assert_eq!(crate::composite::facies_color_for_test(-7), reject);
    }

    /// **Round-3 item 5 — the textured prediction is a SECOND curve, named for what it is, and it is
    /// never what you get by default.**
    ///
    /// Jauhar asked for two versions. The reason two names matter rather than two dialog settings is
    /// that the dialog is seen once and the curve is read for years: a smooth prediction and one
    /// carrying simulated detail plot identically to a reader who was not told which is which, and
    /// the simulated one looks BETTER — more detailed, more like a real log — which is exactly
    /// backwards from how much it can be trusted.
    ///
    /// Under a transform the texturing is of the model's own log-space output, so it must be named
    /// after that curve. `PERM_SIM` beside a `PERM` in millidarcies would be read as millidarcies and
    /// plot orders of magnitude out.
    #[test]
    fn a_spectrally_textured_prediction_is_a_second_named_curve_and_never_the_default() {
        // Named for the simulation, not the method: what matters to whoever picks the curve up is
        // that the detail was invented, not that a Fourier transform was involved.
        assert_eq!(out_name_for("PERM", SIM_SUFFIX, ""), "PERM_SIM");
        assert_eq!(out_name_for("PERM", "", ""), "PERM", "the plain prediction keeps the base name");
        assert_eq!(
            out_name_for("PERM", SIM_SUFFIX, "log10"),
            "PERM_LOG10_SIM",
            "under a transform the texturing is OF the log-space curve and must say so"
        );

        // Same space as the curve it was made from, so an export cannot put an undeclared log-space
        // curve beside one in millidarcies.
        assert_eq!(unit_for_output(SIM_SUFFIX, "", Some("mD")).as_deref(), Some("mD"));
        assert_eq!(
            unit_for_output(SIM_SUFFIX, "log10", Some("mD")),
            unit_for_output("", "log10", Some("mD")),
            "the textured curve carries whatever unit the model's own output carries"
        );

        // One spelling, emitted, for the same reason the reject code is.
        assert!(ml_shared_constants_py().contains(&format!("SIM_SUFFIX = \"{SIM_SUFFIX}\"")));
        assert!(
            ML_RUNNER_BODY.contains("outs.append((SIM_SUFFIX, sim))"),
            "the runner must emit under the shared name, not a literal it could misspell"
        );

        // OFF unless asked for. The plain prediction is the defensible curve; a textured one that
        // arrived unrequested would be quoted as a measurement by somebody who never chose it.
        assert!(
            ML_RUNNER_BODY.contains("P(p, \"spectral_texture\", False)"),
            "spectral texture must default to off, and go through P so the record says it was off"
        );
        // The added detail must never move the answer the plain curve already gives.
        assert!(
            ML_RUNNER_BODY.contains("deficit[0] = 0.0"),
            "the DC term must be forced to zero or the textured curve shifts the mean"
        );
        assert!(
            ML_RUNNER_BODY.contains("np.maximum(0.0, want ** 2 - have ** 2)"),
            "only the DEFICIT is added, so a prediction already as rough as its target is left alone"
        );
        // ...and the deficit is measured against a SMOOTHED periodogram. Without this the estimator
        // is inconsistent, half its bins read low by chance, and rectifying at zero turns every one
        // of those into energy added to a curve that did not need it — measured: a prediction
        // already at its target's resolution came back rougher than the log it was matched to.
        assert!(
            ML_RUNNER_BODY.contains("smooth_band(np.abs(np.fft.rfft(centred)) ** 2, SPEC_SMOOTH)"),
            "the segment's spectrum must be smoothed, or the deficit is measured against noise"
        );
    }

    /// **A model may not be fitted against a curve carrying simulated detail.**
    ///
    /// This is the failure the two-curve design exists to prevent, and it is the one a naming
    /// convention does NOT prevent on its own: the input list offers every curve in the well, and
    /// `PERM_SIM` sorts directly beside `PERM`. Tick the wrong one and the model learns invented
    /// high-frequency detail, reports the usual scores for it, and the provenance records only that
    /// a curve named `PERM_SIM` was an input — true, and silent about what it means.
    ///
    /// Pinned from both sides. A refusal that also caught ordinary curves would be one people route
    /// around, and `SIMPSON` or `MAX_SIM_1` must go through: the rule is a SUFFIX, not a substring.
    #[test]
    fn a_model_may_not_be_fitted_against_a_curve_carrying_simulated_detail() {
        let sim = |v: &[&str], t: Option<&str>| {
            refuse_simulated_inputs(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>(), t)
        };

        // As a feature, as a target, and named in the refusal so the user knows which to swap.
        let f = sim(&["GR", "perm_sim"], None).expect("a simulated feature is refused");
        assert!(f.contains("PERM_SIM"), "the refusal must name the offender: {f}");
        assert!(f.contains("without _SIM"), "and must say what to use instead: {f}");
        assert!(sim(&["GR"], Some("PHIE_SIM")).is_some(), "a simulated TARGET is refused too");

        // Both offenders named, once each, rather than only the first.
        let both = sim(&["A_SIM", "GR", "A_SIM", "B_SIM"], None).unwrap();
        assert!(both.contains("A_SIM") && both.contains("B_SIM"), "{both}");
        assert_eq!(both.matches("A_SIM").count(), 1, "deduped: {both}");

        // The other side. A refusal that fired on ordinary curves would be routed around, and the
        // rule is a suffix — a curve that merely CONTAINS the letters must run.
        assert!(sim(&["GR", "RHOB", "NPHI"], Some("PERM")).is_none());
        assert!(sim(&["SIMPSON", "MAX_SIM_1", "SIMILARITY"], Some("PERM")).is_none());
        assert!(sim(&[], None).is_none());
    }

    /// **The runner is launched from a FILE, so its length is not a cliff — and a temp file cannot
    /// outlive the run.**
    ///
    /// This is a scar, not a precaution. `python -c <source>` was the launch mechanism, Windows caps
    /// a command line near 32 KB, and the runner crossed it — every ML feature failed at once with
    /// `The filename or extension is too long. (os error 206)`, a message naming neither Python nor
    /// machine learning. The trigger was added comments. Nothing guarded it, so the ceiling was
    /// invisible until it was a total outage, and the natural "fix" under it — delete some comments —
    /// would have restored service while leaving the cliff exactly where it was.
    ///
    /// So the assertion is not "the runner is short enough". It is that **no runner is launched with
    /// `-c` at all**, which is the property that has no ceiling. The runners are deliberately checked
    /// against the old limit too, purely to record that they are past it: this is not a hypothetical.
    #[test]
    fn a_runner_is_launched_from_a_file_so_its_length_is_not_a_cliff() {
        const CMDLINE_CEILING: usize = 32_767;

        // The evidence. If these ever fall back under the ceiling the test still passes — it is the
        // launch mechanism that matters — but the numbers are here so nobody re-litigates this.
        let sizes = [("fit", ml_runner().len()), ("apply", ml_apply_runner().len()), ("eval", ml_eval_runner().len())];
        assert!(
            sizes.iter().any(|(_, n)| *n > CMDLINE_CEILING),
            "a runner used to exceed {CMDLINE_CEILING} chars and that is why this exists: {sizes:?}"
        );

        // The property that actually holds: no runner rides on the command line.
        let src = include_str!("ml.rs");
        for bad in ["-c\", &ml_runner()", "-c\", &ml_apply_runner()", "-c\", &ml_eval_runner()"] {
            assert!(
                !src.contains(bad),
                "a runner is being passed with -c again, which reinstates a ~{CMDLINE_CEILING}-char \
                 cliff that fails with an error naming neither Python nor ML: {bad}"
            );
        }

        // And the file does not outlive the run — a fit per well across a field would otherwise
        // leave one temp file per run behind for the session.
        let path = {
            let s = ScriptFile::new("selftest", "print('hi')\n").expect("temp script");
            assert!(s.path().exists(), "the script must exist while the run holds it");
            s.path().to_path_buf()
        };
        assert!(!path.exists(), "the temp script must be removed when the run drops it");
    }

    /// **SB-MLA-022 — the ordered-feature contract is checked on the DEFAULT gate.**
    ///
    /// The runtime refusal lives inside the joblib artifact and needs a real interpreter, so the test
    /// that exercises it is `#[ignore]`d and legitimately so. That left one of the four things this
    /// tree does better than any incumbent resting on somebody remembering to run the ignored set.
    ///
    /// The gap is closable without scikit-learn because the strongest guarantee here is STRUCTURAL,
    /// not behavioural: an apply request has no feature list at all, so a caller cannot state an
    /// order to get wrong. `apply_ml_model` drives the fetch from the artifact's own list. A refusal
    /// catches a bad order; having nowhere to express one means it cannot arise from this product at
    /// all, and that property is checkable here.
    #[test]
    fn an_apply_request_cannot_state_a_feature_order_for_the_model_to_refuse() {
        // An EXHAUSTIVE struct literal, deliberately. If a `feature_curves` field is ever added to
        // the apply request this stops COMPILING with "missing field", which is a stronger and
        // earlier guard than any runtime assertion — and the reason is here for whoever hits it: a
        // caller-supplied order is a second place to state the feature list, therefore a second
        // place to get it wrong, and a model fed [RHOB, GR] where it was fitted on [GR, RHOB]
        // returns confident nonsense that nothing downstream can catch.
        let _shape = MlApplyRequest {
            input_set: None,
            interval: DepthWindow::default(),
            output_set: None,
            custody: crate::workflow::test_run_custody(),
            model_id: "m-1".into(),
            apply_well_ids: vec!["w-1".into()],
            output_curve: "PERM_ML".into(),
            mask_curve: None,
        };

        // And a feature list offered over IPC is ignored rather than honoured — an older or
        // hand-built caller cannot smuggle one in.
        let json = serde_json::json!({
            "model_id": "m-1",
            "apply_well_ids": ["w-1"],
            "output_curve": "PERM_ML",
            "feature_curves": ["RHOB", "GR"],
            "custody": crate::workflow::test_run_custody(),
        });
        let req: MlApplyRequest =
            serde_json::from_value(json).expect("an unknown feature list must be ignored, not fatal");
        assert_eq!(req.model_id, "m-1", "the model id is the only thing that selects features");

        // And the runner still refuses a mismatch, for models applied by anything that is not this
        // request type. Source-level, which is the weaker kind of assertion — the behavioural test
        // is `a_model_refuses_a_matrix_whose_columns_are_in_the_wrong_order`, which needs sklearn.
        let src = ml_apply_runner();
        assert!(
            src.contains("features") && (src.contains("!=") || src.contains("fail(")),
            "the apply runner must still check the artifact's feature list"
        );
    }

    #[test]
    fn listing_models_never_carries_their_bytes() {
        use crate::db;
        let conn = duckdb::Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let blob = vec![7u8; 4096];
        let feats: Vec<String> = vec!["GR".into()];
        let on: Vec<String> = vec!["A".into()];
        let (id, _) = db::insert_ml_model(&conn, &model_fixture("M", &feats, &on, &blob, None)).unwrap();
        let listed = db::list_ml_models(&conn).unwrap();
        assert_eq!(listed[0].bytes, 4096, "the size is reported so the picker can show it");
        assert_eq!(listed[0].feature_curves, vec!["GR".to_string()]);
        let (_, bytes) = db::get_ml_model(&conn, &id).unwrap();
        assert_eq!(bytes.len(), 4096, "only the apply path fetches the model itself");
    }

    /// End to end: fit on the cored well SAVING the model, then apply that same model to a well
    /// it has never seen — no refit — and check it reproduces the relation. Needs sklearn+joblib.
    #[test]
    #[ignore]
    fn a_saved_model_applies_to_an_unseen_well_without_refitting() {
        let (dbm, cored, blind) = two_well_db();
        if !ml_can_run() {
            eprintln!("skipping: no Python with the ML packages");
            return;
        }
        let mut req = mk_req("regression", &["GR", "RHOB"], Some("PHIT_CORE"), &[cored.clone()], &[cored.clone()]);
        req.output_curve = "PHIT_ML".into();
        req.save_model_as = Some("PHIT_FROM_CORE".into());
        let fit = run_ml(&dbm, &req, None);
        assert!(fit.error.is_none(), "fit failed: {:?}", fit.error);
        let model_id = fit.model_id.clone().expect("the model was kept");
        assert_eq!(fit.model_name.as_deref(), Some("PHIT_FROM_CORE"));

        // The blind well has no target at all — only a saved model can give it one.
        let applied = apply_ml_model(
            &dbm,
            &MlApplyRequest {
                input_set: None,
                output_set: None,
                custody: crate::workflow::test_run_custody(),
                model_id,
                apply_well_ids: vec![blind.clone()],
                output_curve: "PHIT_ML".into(),
                mask_curve: None,
                interval: DepthWindow::default(),
            },
            None,
        );
        assert!(applied.error.is_none(), "apply failed: {:?}", applied.error);
        assert_eq!(applied.wells.len(), 1);
        assert!(applied.wells[0].error.is_none(), "{:?}", applied.wells[0].error);
        assert_eq!(applied.wells[0].rows_predicted, 40);

        // The prediction must reproduce the relation the model was fitted on.
        let conn = dbm.lock().unwrap();
        let (_, cols) = crate::equations::fetch_curve_frame(&conn, &blind, &["GR".into(), "RHOB".into(), "PHIT_ML".into()]).unwrap();
        let gr = cols.get("GR").unwrap();
        let rhob = cols.get("RHOB").unwrap();
        let pred = cols.get("PHIT_ML").unwrap();
        for i in 0..gr.len() {
            let want = 0.4 - 0.002 * gr[i] + 0.05 * rhob[i];
            assert!((pred[i] - want).abs() < 1e-3, "row {i}: predicted {} want {want}", pred[i]);
        }
    }

    /// **A saved model names and converts its outputs as the run that fitted it did.**
    ///
    /// Found on a field study, 2027-01-02: a model fitted on log10 of its target and then applied
    /// wrote the logarithm under the plain curve name, where the fit writes the back-transform. A
    /// density read 0.385 in the applied curve and 2.427 in the fit's own, under names that differ
    /// by one letter, and the applied curve had no unit to give it away. For a permeability that is
    /// 2 where the rock is 100 mD, in exactly the wells that have no core to check against.
    ///
    /// Both sides: under a transform the model's own output takes the `_LOG10` name and the plain
    /// name is its back-transform; with none the outputs are returned as they came.
    #[test]
    fn a_saved_model_fitted_on_a_transformed_target_writes_the_back_transform_under_the_plain_name() {
        let outs = vec![
            (String::new(), vec![2.0f32, f32::NAN]),
            (BAND_MIN_SUFFIX.to_string(), vec![1.0f32, 1.0]),
        ];
        let under = with_back_transform(outs.clone(), "log10");
        let names: Vec<String> = under.iter().map(|(s, _)| out_name_for("PERM", s, "log10")).collect();
        assert_eq!(names, ["PERM_LOG10", "PERM_LOG10_MIN", "PERM"], "the plain name is the back-transform");
        assert_eq!(under[2].1[0], 100.0, "10 to the power of the model's own output");
        assert!(under[2].1[1].is_nan(), "a missing prediction stays missing");
        assert_eq!(under[0].1[0], 2.0, "the model's own output is kept as it came");

        let plain = with_back_transform(outs.clone(), "");
        assert_eq!(plain.len(), 2, "no transform, no second curve");
        assert_eq!(out_name_for("PERM", &plain[0].0, ""), "PERM");
        assert_eq!(plain[0].1[0], 2.0);

        // The transform is the model's own record, never the caller's.
        assert_eq!(model_target_transform("{\"target_transform\":\"log10\"}"), "log10");
        assert_eq!(model_target_transform("{\"target_transform\":\"none\"}"), "");
        assert_eq!(model_target_transform("{\"r2_train\":0.9}"), "");

        // And the saved-model path is where it was missing: it must go through the same two
        // functions as the fit, and must not name an output by gluing the suffix to the base.
        let src = include_str!("ml.rs");
        let body = &src[src.find("pub fn apply_ml_model(").expect("apply_ml_model")..src.find("pub(crate) fn exec_ml(").expect("the end of apply_ml_model")];
        assert!(body.contains("with_back_transform(outs, &transform)"), "the saved model converts back");
        assert!(body.contains("out_name_for(&base, s, &transform)"), "the saved model names as the fit names");
        let glued = ["format!(\"", "{base}", "{s}", "\")"].concat();
        assert!(!body.contains(&glued), "an output named by its suffix alone is the fault this pins");
        assert!(body.contains("model_target_transform(&info.metrics_json)"), "the transform is read from the model");
    }

    /// **A predicted class is declared a class, with no dimension, by every ML write; a quantity
    /// written under the same name is declared not to be one.**
    ///
    /// Counted on a field study: 576 classification runs and 96 clustering runs, and not one
    /// `curve_class` row from any of them. So a re-frame averaged predicted class codes, a
    /// smoothing was not refused, and - because a class run declared no unit either - the plot's
    /// read refused the predicted class and its probability as quantities it could not name.
    #[test]
    fn a_predicted_class_is_declared_a_class_with_no_dimension_and_a_quantity_under_its_name_is_not() {
        assert_eq!(class_task_unit("classification", "").as_deref(), Some("-"));
        assert_eq!(class_task_unit("classification", "_PROB").as_deref(), Some("-"));
        assert_eq!(class_task_unit("clustering", "").as_deref(), Some("-"));
        assert_eq!(class_task_unit("regression", ""), None, "a quantity takes its target's unit, not this one");
        assert_eq!(class_task_unit("reduction", "1"), None, "a component score is not stated here");

        let conn = duckdb::Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let id = uuid::Uuid::new_v4();
        crate::db::insert_well(&conn, id, "CLASS-1", None, None, Some(0.0)).unwrap();
        let w = id.to_string();
        let name = |s: &str| s.to_string();
        declare_written(
            &conn, &w, "ml:classification:rf",
            &[name("FACIES_ML")], &[name("FACIES_ML_PROB")],
            &[(name("FACIES_ML"), name("-")), (name("FACIES_ML_PROB"), name("-"))],
        )
        .unwrap();
        let classes = crate::db::class_curves_for_well(&conn, &w).unwrap();
        assert!(classes.contains("FACIES_ML"), "the predicted class is a class");
        assert!(!classes.contains("FACIES_ML_PROB"), "the score beside it is a quantity and averages honestly");
        assert_eq!(crate::db::curve_unit_for(&conn, &w, "FACIES_ML").as_deref(), Some("-"));
        assert_eq!(crate::db::curve_unit_for(&conn, &w, "FACIES_ML_PROB").as_deref(), Some("-"));

        // The other side: the name is written again, by a regression.
        declare_written(&conn, &w, "ml:regression:rf", &[], &[name("FACIES_ML")], &[(name("FACIES_ML"), name("v/v"))]).unwrap();
        assert!(
            !crate::db::class_curves_for_well(&conn, &w).unwrap().contains("FACIES_ML"),
            "a quantity written under the name is no longer taken for a class"
        );
        assert_eq!(crate::db::curve_unit_for(&conn, &w, "FACIES_ML").as_deref(), Some("v/v"));

        // Every ML write says what it wrote: the fit, the fit in coverage segments, the saved model.
        let production = crate::core_ancestry_tests::production_rust(include_str!("ml.rs"));
        assert_eq!(production.matches("declare_written(&conn, ").count(), 3, "three write paths, three declarations");
    }

    /// The blind record is what a saved model shows on its row and what every curve it writes
    /// carries. For a classifier it holds the constant answer's score beside the accuracy; for a
    /// regression, and where the runner stated none, it holds nothing more than it did.
    #[test]
    fn a_classifiers_blind_record_carries_the_constant_answer_and_a_regression_carries_none() {
        let metrics = serde_json::json!({ "accuracy_blind": 0.9706, "accuracy_trivial_blind": 0.9757 });
        let rec = with_constant_answer(&metrics, true, serde_json::json!({ "performed": true, "value": 0.9706 }));
        assert_eq!(rec["constant_answer"].as_f64(), Some(0.9757));
        let reg = with_constant_answer(&metrics, false, serde_json::json!({ "performed": true }));
        assert!(reg.get("constant_answer").is_none(), "a regression has no constant answer to state");
        let none = with_constant_answer(&serde_json::json!({ "accuracy_blind": 0.9 }), true, serde_json::json!({ "performed": true }));
        assert!(none.get("constant_answer").is_none(), "nothing is invented where the runner stated none");
    }

    /// End to end, with the real runner: a model fitted on log10 of its target and a classifier,
    /// each saved and applied to a well the fit never wrote. Needs scikit-learn and joblib.
    #[test]
    #[ignore]
    fn a_saved_model_writes_in_an_unseen_well_what_its_fit_would_have_written() {
        let (dbm, cored, blind) = two_well_db();
        if !ml_can_run() {
            eprintln!("skipping: no Python with the ML packages");
            return;
        }
        let n = 40usize;
        let depths: Vec<f32> = (0..n).map(|i| 1000.0 + i as f32).collect();
        let gr: Vec<f32> = (0..n).map(|i| 20.0 + i as f32).collect();
        {
            let conn = dbm.lock().unwrap();
            let perm: Vec<f32> = gr.iter().map(|g| 10f32.powf(0.02 * g)).collect();
            crate::equations::write_computed_curve(&conn, &cored, &depths, "PERM_CORE", &perm).unwrap();
            crate::db::declare_curve_units(&conn, &cored, &[("PERM_CORE".to_string(), "mD".to_string())]).unwrap();
            let lith: Vec<f32> = gr.iter().map(|g| if *g > 40.0 { 1.0 } else { 0.0 }).collect();
            crate::equations::write_computed_curve(&conn, &cored, &depths, "LITH_CORE", &lith).unwrap();
        }
        let apply_to_blind = |model_id: String, out: &str| {
            apply_ml_model(
                &dbm,
                &MlApplyRequest {
                    input_set: None,
                    output_set: None,
                    custody: crate::workflow::test_run_custody(),
                    model_id,
                    apply_well_ids: vec![blind.clone()],
                    output_curve: out.into(),
                    mask_curve: None,
                    interval: DepthWindow::default(),
                },
                None,
            )
        };

        // A. The log target.
        let mut req = mk_req("regression", &["GR", "RHOB"], Some("PERM_CORE"), &[cored.clone()], &[cored.clone()]);
        req.output_curve = "PERM_ML".into();
        req.target_transform = Some("log10".into());
        req.save_model_as = Some("PERM_FROM_CORE".into());
        let fit = run_ml(&dbm, &req, None);
        assert!(fit.error.is_none(), "fit failed: {:?}", fit.error);
        let applied = apply_to_blind(fit.model_id.clone().expect("the model was kept"), "PERM_ML");
        assert!(applied.error.is_none(), "apply failed: {:?}", applied.error);
        assert_eq!(applied.outputs, fit.outputs, "the saved model writes the curves its fit wrote, by name");
        assert_eq!(applied.outputs, ["PERM_ML_LOG10", "PERM_ML"]);
        {
            let conn = dbm.lock().unwrap();
            let (_, cols) = crate::equations::fetch_curve_frame(&conn, &blind, &["PERM_ML".into(), "PERM_ML_LOG10".into()]).unwrap();
            for i in 0..n {
                let want = 0.02 * gr[i];
                assert!((cols["PERM_ML_LOG10"][i] - want).abs() < 1e-3, "row {i}: log {}", cols["PERM_ML_LOG10"][i]);
                let back = 10f32.powf(want);
                assert!((cols["PERM_ML"][i] - back).abs() < 1e-2 * back, "row {i}: {} want {back}", cols["PERM_ML"][i]);
            }
            assert_eq!(crate::db::curve_unit_for(&conn, &blind, "PERM_ML").as_deref(), Some("mD"));
            assert_eq!(crate::db::curve_unit_for(&conn, &blind, "PERM_ML_LOG10").as_deref(), Some("log10(mD)"));
        }

        // B. The classifier.
        let mut req = mk_req("classification", &["GR", "RHOB"], Some("LITH_CORE"), &[cored.clone()], &[cored.clone()]);
        req.algorithm = "gnb".into();
        req.output_curve = "LITH_ML".into();
        req.save_model_as = Some("LITH_FROM_CORE".into());
        let fit = run_ml(&dbm, &req, None);
        assert!(fit.error.is_none(), "fit failed: {:?}", fit.error);
        let applied = apply_to_blind(fit.model_id.clone().expect("the model was kept"), "LITH_ML");
        assert!(applied.error.is_none(), "apply failed: {:?}", applied.error);
        assert_eq!(applied.outputs, ["LITH_ML", "LITH_ML_PROB"]);
        let conn = dbm.lock().unwrap();
        for well in [&cored, &blind] {
            let classes = crate::db::class_curves_for_well(&conn, well).unwrap();
            assert!(classes.contains("LITH_ML") && !classes.contains("LITH_ML_PROB"), "declared in {well}: {classes:?}");
            assert_eq!(crate::db::curve_unit_for(&conn, well, "LITH_ML").as_deref(), Some("-"));
            assert_eq!(crate::db::curve_unit_for(&conn, well, "LITH_ML_PROB").as_deref(), Some("-"));
        }
        // The two wells carry the same logs, so the saved model's answer in the unseen well is the
        // fit's own answer in the cored one, depth for depth.
        let names: Vec<String> = vec!["LITH_ML".into(), "LITH_ML_PROB".into()];
        let (_, a) = crate::equations::fetch_curve_frame(&conn, &cored, &names).unwrap();
        let (_, b) = crate::equations::fetch_curve_frame(&conn, &blind, &names).unwrap();
        for nme in &names {
            for i in 0..n {
                assert_eq!(a[nme][i].to_bits(), b[nme][i].to_bits(), "{nme} row {i}");
            }
        }
    }

    /// **End to end, the whole round-2/round-3 workflow in one run: bound the fit to an interval,
    /// fit a model per available-input pattern, write at a stated resolution, save the artifact, and
    /// propagate it to an unseen well over a DIFFERENT interval.**
    ///
    /// Each of those has its own unit test. This one exists because they interact, and the
    /// interactions are where the silent failures live: an interval applied to the fit but not to
    /// the write, a coverage segment that ignores the interval, a block that spans the interval
    /// edge, a distribution that inherits the fit's window instead of taking its own. Every one of
    /// those produces a full, plausible curve.
    ///
    /// Needs sklearn + joblib, so it is `#[ignore]`d and the green gate can never depend on it.
    #[test]
    #[ignore]
    fn the_whole_ml_workflow_holds_together_from_bounded_fit_to_distribution() {
        use crate::db;
        use duckdb::Connection;
        use uuid::Uuid;
        if !ml_can_run() {
            eprintln!("skipping: no Python with the ML packages");
            return;
        }

        let conn = Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let n = 240usize;
        // RES_DEEP stops half way down, so the deep half can only be predicted without it - the
        // coverage case. Depths run 1000..1239 so the interval below cuts a real boundary.
        let mk = |name: &str, with_target: bool| -> String {
            let id = Uuid::new_v4();
            db::insert_well(&conn, id, name, None, None, Some(0.0)).unwrap();
            let depths: Vec<f32> = (0..n).map(|i| 1000.0 + i as f32).collect();
            let gr: Vec<f32> = (0..n).map(|i| 20.0 + (i % 53) as f32).collect();
            let rhob: Vec<f32> = (0..n).map(|i| 2.0 + (i % 7) as f32 * 0.05).collect();
            let rt: Vec<f32> = (0..n)
                .map(|i| if i >= n / 2 { f32::NAN } else { 5.0 + (i % 11) as f32 })
                .collect();
            db::insert_standard_curves_as_opened_project(
                &conn, id, depths.clone(), gr.clone(), rt.clone(), vec![f32::NAN; n],
                rhob.clone(), vec![f32::NAN; n], vec![f32::NAN; n],
            )
            .unwrap();
            if with_target {
                let t: Vec<f32> = (0..n).map(|i| 0.4 - 0.002 * gr[i] + 0.05 * rhob[i]).collect();
                crate::equations::write_computed_curve(&conn, &id.to_string(), &depths, "PHIT_CORE", &t).unwrap();
            }
            id.to_string()
        };
        let cored = mk("SANDI-E2E-1", true);
        let blind = mk("SANDI-E2E-2", false);
        let dbm = std::sync::Mutex::new(conn);

        // --- 1. Bounded, segmented, blocked fit -------------------------------
        const TOP: f64 = 1020.0;
        const BASE: f64 = 1200.0;
        let mut req = mk_req(
            "regression",
            &["GR", "RHOB", "RES_DEEP"],
            Some("PHIT_CORE"),
            &[cored.clone()],
            &[cored.clone()],
        );
        req.output_curve = "PHIT_ML".into();
        req.save_model_as = Some("PHIT_E2E".into());
        req.coverage_segments = true;
        req.output_step = Some(4.0);
        req.interval = DepthWindow { top: Some(TOP), base: Some(BASE) };
        let fit = run_ml(&dbm, &req, None);
        assert!(fit.error.is_none(), "fit failed: {:?}", fit.error);
        assert!(fit.wells[0].error.is_none(), "{:?}", fit.wells[0].error);

        // Two segments: one where RES_DEEP exists, one where it does not. Neither averaged.
        let segs = fit.metrics.get("coverage_segments").and_then(|v| v.as_array()).expect("segments reported");
        let fitted: Vec<&serde_json::Value> =
            segs.iter().filter(|s| s.get("skipped").is_some_and(|x| x.is_null())).collect();
        assert_eq!(fitted.len(), 2, "one model with RES_DEEP, one without: {segs:#?}");
        let widths: Vec<usize> =
            fitted.iter().map(|s| s["features"].as_array().unwrap().len()).collect();
        assert!(widths.contains(&3) && widths.contains(&2), "expected a 3-curve and a 2-curve model, got {widths:?}");

        // --- 2. The interval bounded the WRITE, not only the fit ---------------
        {
            let conn = dbm.lock().unwrap();
            let (depth, cols) =
                crate::equations::fetch_curve_frame(&conn, &cored, &["PHIT_ML".into()]).unwrap();
            let pred = cols.get("PHIT_ML").unwrap();
            let mut inside = 0usize;
            for i in 0..depth.len() {
                let d = depth[i] as f64;
                if d < TOP || d >= BASE {
                    assert!(
                        !pred[i].is_finite(),
                        "depth {d} is outside {TOP}..{BASE} and must be MISSING, got {}",
                        pred[i]
                    );
                } else if pred[i].is_finite() {
                    inside += 1;
                }
            }
            assert!(inside > 100, "the interval should carry most of its depths, got {inside}");

            // --- 3. The block held one value across each 4 m interval ----------
            // Anchored on an absolute grid, so blocks are [1020,1024), [1024,1028)... Neighbours
            // inside one block must be identical; a block boundary is where a change is allowed.
            let mut same_within = 0usize;
            for i in 1..depth.len() {
                if !pred[i].is_finite() || !pred[i - 1].is_finite() {
                    continue;
                }
                let (a, b) = ((depth[i - 1] as f64 / 4.0).floor(), (depth[i] as f64 / 4.0).floor());
                if a == b {
                    assert!(
                        (pred[i] - pred[i - 1]).abs() < 1e-6,
                        "depths {} and {} are in one 4 m block and must hold one value",
                        depth[i - 1], depth[i]
                    );
                    same_within += 1;
                }
            }
            assert!(same_within > 50, "the run should have produced many within-block pairs, got {same_within}");
        }

        // --- 4. The artifacts, and what they carry -----------------------------
        let models = {
            let conn = dbm.lock().unwrap();
            db::list_ml_models(&conn).unwrap()
        };
        assert_eq!(
            models.len(),
            2,
            "one saved model per fitted segment: {:?}",
            models.iter().map(|m| m.name.clone()).collect::<Vec<_>>()
        );
        let three = models
            .iter()
            .find(|m| m.feature_curves.len() == 3)
            .expect("the three-curve segment kept a model");
        assert!(three.name.contains("3CURVE"), "a saved model names the curves it needs: {}", three.name);

        // --- 5. Distribute to an unseen well, over its OWN interval ------------
        // Deliberately a different window: the apply path must NOT inherit the fit's.
        const DTOP: f64 = 1100.0;
        let applied = apply_ml_model(
            &dbm,
            &MlApplyRequest {
                input_set: None,
                output_set: None,
                custody: crate::workflow::test_run_custody(),
                model_id: three.model_id.clone(),
                apply_well_ids: vec![blind.clone()],
                output_curve: "PHIT_DIST".into(),
                mask_curve: None,
                interval: DepthWindow { top: Some(DTOP), base: None },
            },
            None,
        );
        assert!(applied.error.is_none(), "distribution failed: {:?}", applied.error);
        assert!(applied.wells[0].error.is_none(), "{:?}", applied.wells[0].error);

        let conn = dbm.lock().unwrap();
        let (depth, cols) = crate::equations::fetch_curve_frame(
            &conn,
            &blind,
            &["GR".into(), "RHOB".into(), "PHIT_DIST".into()],
        )
        .unwrap();
        let gr = cols.get("GR").unwrap();
        let rhob = cols.get("RHOB").unwrap();
        let pred = cols.get("PHIT_DIST").unwrap();
        let mut checked = 0usize;
        for i in 0..depth.len() {
            let d = depth[i] as f64;
            if d < DTOP {
                assert!(!pred[i].is_finite(), "depth {d} is above the distribution top and must be MISSING");
                continue;
            }
            // The three-curve model needs RES_DEEP, which this well lacks below the halfway point,
            // so a missing prediction there is correct - the model was never fed, not misapplied.
            if !pred[i].is_finite() {
                continue;
            }
            let want = 0.4 - 0.002 * gr[i] + 0.05 * rhob[i];
            assert!(
                (pred[i] - want).abs() < 5e-3,
                "row {i} at {d}: distributed {} want {want}",
                pred[i]
            );
            checked += 1;
        }
        // Exactly 20, and the number is the whole point of the case. The distribution starts at
        // 1100; RES_DEEP, which this model needs, runs out after 1119. So the three-curve model can
        // answer 1100..1119 and nothing else — bounded above by the interval the user chose and
        // below by the curve the model requires. A looser floor here would pass just as happily if
        // the interval were being ignored and the whole well came back predicted.
        assert_eq!(
            checked, 20,
            "the distribution is bounded above by its own interval (1100) and below by where \
             RES_DEEP stops (1119), so it must answer exactly those 20 depths"
        );
    }

    /// The ordering contract. A model fitted on [GR, RHOB] fed a matrix ordered [RHOB, GR] would
    /// produce confident nonsense that nothing downstream can catch, so the artifact carries its
    /// own feature list and REFUSES. This drives the runner directly, because the Rust side makes
    /// the mistake impossible by construction — which is exactly why the runner must still check.
    #[test]
    #[ignore]
    fn a_model_refuses_a_matrix_whose_columns_are_in_the_wrong_order() {
        use std::io::Write as _;
        let (dbm, cored, _blind) = two_well_db();
        if !ml_can_run() {
            eprintln!("skipping: no Python with the ML packages");
            return;
        }
        let mut req = mk_req("regression", &["GR", "RHOB"], Some("PHIT_CORE"), &[cored.clone()], &[cored.clone()]);
        req.output_curve = "PHIT_ML".into();
        req.save_model_as = Some("ORDER_GUARD".into());
        let fit = run_ml(&dbm, &req, None);
        let model_id = fit.model_id.clone().expect("model saved");
        let (_, blob) = {
            let conn = dbm.lock().unwrap();
            crate::db::get_ml_model(&conn, &model_id).unwrap()
        };

        let python = find_python().unwrap();
        let x: Vec<f32> = vec![30.0, 2.1, 40.0, 2.2];
        let header = serde_json::json!({
            "d": 2, "n_apply": 2, "model_len": blob.len(), "features": ["RHOB", "GR"],
        });
        let script = ScriptFile::new("apply-test", &ml_apply_runner()).unwrap();
        let mut cmd = Command::new(&python);
        cmd.arg(script.path()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        hide_console(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        {
            let stdin = child.stdin.as_mut().unwrap();
            stdin.write_all(header.to_string().as_bytes()).unwrap();
            stdin.write_all(b"\n").unwrap();
            stdin.write_all(&blob).unwrap();
            stdin.write_all(bytemuck::cast_slice(&x)).unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(!out.status.success(), "a reordered matrix must be refused, not predicted");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("fitted on"), "the refusal names the fitted order: {err}");
    }

    /// **SB-MLA-008 — the same run twice is the same curves, byte for byte, for every algorithm.**
    ///
    /// The dossier's finding is that no incumbent offers this: an unseeded k-means at K = 15 over a
    /// pooled five-well set returns different cluster ids every time, so a facies track in a
    /// delivered report cannot be reproduced. Every algorithm here goes through `P(p, "seed", …)`,
    /// which means a seed is always on the record even when nobody typed one — but that is the
    /// mechanism, not the evidence. This is the evidence, and it is measured rather than asserted.
    ///
    /// **Compared on the BITS, not the values.** A tolerance would hide exactly the drift this
    /// exists to catch, and `f32::NAN != f32::NAN` under `==` — a run that turned a cluster into
    /// noise on the second pass would slip through a value comparison as "both NaN, both fine".
    /// `to_bits` makes a missing sample compare equal to a missing sample and unequal to anything
    /// else, which is the byte-identity the requirement asks for.
    ///
    /// The metrics are compared too, because the requirement says "every reported metric" — a
    /// silhouette or an explained-variance vector that moved is the same instability arriving by a
    /// different door, and it is the number that ends up in a report's methodology table.
    ///
    /// `autoencoder` is excluded because it refuses (PyTorch is not wired up), and `dbscan` because
    /// its parameters are data-scaled — the fixture's spread would return a single cluster and prove
    /// nothing about determinism.
    ///
    /// **What this test proves depends on what is installed, and that is the point rather than a
    /// weakness.** `gbdt` fits `XGBRegressor` where `xgboost` is present and scikit-learn's
    /// `HistGradientBoosting` where it is not, so the case that passes here is whichever estimator
    /// this machine actually runs — on the reference machine, with no `xgboost`, that is the
    /// substitute. A test asserting determinism for an estimator that was never executed would be
    /// the kind of guarantee SB-MLA-008's escape clause exists to prevent. `determinism_note` says
    /// the same thing to the user before the run. Needs sklearn.
    #[test]
    #[ignore]
    fn the_same_run_twice_produces_byte_identical_curves_for_every_algorithm() {
        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        // Four separable blobs in two dimensions, with a target that is a genuine function of both:
        // enough structure for clustering to find groups and for a regressor to have something to
        // learn, and small enough that sixteen fits run in seconds.
        let n = 200usize;
        let d = 2usize;
        let mut x: Vec<f32> = Vec::with_capacity(n * d);
        let mut y_reg: Vec<f32> = Vec::with_capacity(n);
        let mut y_cls: Vec<f32> = Vec::with_capacity(n);
        for i in 0..n {
            let blob = i % 4;
            let t = (i / 4) as f32;
            let a = blob as f32 * 30.0 + (t * 0.37).sin() * 4.0;
            let b = blob as f32 * 0.4 + (t * 0.71).cos() * 0.05;
            x.push(a);
            x.push(b);
            y_reg.push(0.4 - 0.002 * a + 0.05 * b);
            y_cls.push(blob as f32);
        }

        let cases: &[(&str, &str, Option<&[f32]>)] = &[
            ("regression", "linear", Some(&[])),
            ("regression", "rf", Some(&[])),
            ("regression", "gbdt", Some(&[])),
            ("regression", "svr", Some(&[])),
            ("regression", "ann", Some(&[])),
            ("classification", "rf", Some(&[])),
            ("classification", "knn", Some(&[])),
            ("classification", "svm", Some(&[])),
            ("classification", "gnb", Some(&[])),
            ("classification", "logreg", Some(&[])),
            ("clustering", "kmeans", None),
            ("clustering", "gmm", None),
            ("clustering", "hier", None),
            ("reduction", "pca", None),
            ("reduction", "tsne", None),
        ];

        for (task, algo, supervised) in cases {
            let target: Option<&[f32]> = supervised.map(|_| {
                if *task == "classification" { &y_cls[..] } else { &y_reg[..] }
            });
            let params = serde_json::Map::new();
            let once = exec_ml(&py, task, algo, &params, d, &x, target, &x, n)
                .unwrap_or_else(|e| panic!("{task}/{algo} failed: {e}"));
            let twice = exec_ml(&py, task, algo, &params, d, &x, target, &x, n)
                .unwrap_or_else(|e| panic!("{task}/{algo} failed on the second run: {e}"));

            assert_eq!(
                once.1.len(),
                twice.1.len(),
                "{task}/{algo}: the two runs produced different numbers of curves",
            );
            for ((s1, v1), (s2, v2)) in once.1.iter().zip(twice.1.iter()) {
                assert_eq!(s1, s2, "{task}/{algo}: the curve suffixes came back in a different order");
                assert_eq!(v1.len(), v2.len(), "{task}/{algo}{s1}: different sample counts");
                let differing = v1
                    .iter()
                    .zip(v2.iter())
                    .enumerate()
                    .find(|(_, (a, b))| a.to_bits() != b.to_bits());
                assert!(
                    differing.is_none(),
                    "{task}/{algo}{s1}: sample {} is {:?} then {:?} - not byte-identical",
                    differing.unwrap().0,
                    differing.unwrap().1 .0,
                    differing.unwrap().1 .1,
                );
            }

            // "every reported metric", minus the two that describe the RUN rather than the answer:
            // the effective-parameter record and the runtime both legitimately restate themselves,
            // and neither is a number anybody would notice moving.
            let strip = |m: &serde_json::Value| {
                let mut m = m.clone();
                if let Some(o) = m.as_object_mut() {
                    o.remove("runtime");
                }
                m
            };
            assert_eq!(
                strip(&once.0),
                strip(&twice.0),
                "{task}/{algo}: the metrics moved between two identical runs",
            );
        }
    }

    /// MASK excludes flagged rows from the FIT: a training well whose one flagged row carries a wild
    /// outlier target must not bend the regression — the masked fit recovers the clean line.
    #[test]
    fn run_ml_mask_excludes_training_outlier() {
        let Some(_py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        use crate::db;
        use duckdb::Connection;
        use std::sync::Mutex;
        use uuid::Uuid;

        let conn = Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let n = 13usize;
        let depths: Vec<f32> = (0..n).map(|i| 1000.0 + i as f32).collect();
        let gr: Vec<f32> = (0..n).map(|i| 10.0 + i as f32).collect();
        let mut rhob: Vec<f32> = gr.iter().map(|g| 2.0 * g + 1.0).collect();
        rhob[n - 1] = 9999.0; // wild outlier target on the last row
        let mut mask = vec![0.0f32; n];
        mask[n - 1] = 1.0; // flag exactly that row

        let train = Uuid::new_v4();
        db::insert_well(&conn, train, "TR-M", None, None, Some(0.0)).unwrap();
        db::insert_standard_curves_as_opened_project(
            &conn, train, depths.clone(), gr.clone(),
            vec![f32::NAN; n], vec![f32::NAN; n], rhob, vec![f32::NAN; n], vec![f32::NAN; n],
        )
        .unwrap();
        crate::equations::write_computed_curve(&conn, &train.to_string(), &depths, "MASK", &mask).unwrap();
        let apply = Uuid::new_v4();
        db::insert_well(&conn, apply, "AP-M", None, None, Some(0.0)).unwrap();
        db::insert_standard_curves_as_opened_project(
            &conn, apply, depths.clone(), gr,
            vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n],
        )
        .unwrap();

        let (tr, ap) = (train.to_string(), apply.to_string());
        let db = Mutex::new(conn);
        let mut req = mk_req("regression", &["GR"], Some("RHOB"), &[tr], &[ap]);
        req.mask_curve = Some("MASK".into());
        let r = run_ml(&db, &req, None);
        assert!(r.error.is_none(), "masked regression should run: {:?}", r.error);
        let r2 = r.metrics.get("r2_train").and_then(|v| v.as_f64()).unwrap_or(0.0);
        assert!(r2 > 0.999, "outlier masked out of the fit → clean line; r2_train = {r2}");
    }

    /// A training well whose target curve is absent (a wrong mnemonic, or an older well) must be
    /// REPORTED as contributing zero samples, not silently pooled away — the pure core of the
    /// honesty fix, exercised without python. `fetch_curve_frame` hands back an all-NaN column
    /// for the missing target, so the well reads as "no usable samples", and the run must not
    /// present a 2-well selection as if both trained the model.
    #[test]
    fn assemble_training_flags_wells_with_no_target() {
        use crate::db;
        use duckdb::Connection;
        use uuid::Uuid;

        let conn = Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let n = 20usize;
        let depths: Vec<f32> = (0..n).map(|i| 1000.0 + i as f32).collect();
        let gr: Vec<f32> = (0..n).map(|i| 10.0 + i as f32).collect();
        let rhob: Vec<f32> = gr.iter().map(|g| 2.0 * g + 1.0).collect();

        // GOOD: has both GR (feature) and RHOB (target).
        let good = Uuid::new_v4();
        db::insert_well(&conn, good, "GOOD", None, None, Some(0.0)).unwrap();
        db::insert_standard_curves_as_opened_project(
            &conn, good, depths.clone(), gr.clone(),
            vec![f32::NAN; n], vec![f32::NAN; n], rhob, vec![f32::NAN; n], vec![f32::NAN; n],
        )
        .unwrap();

        // BAD: has GR but NO RHOB (target all-NaN) — the wrong-target-mnemonic case.
        let bad = Uuid::new_v4();
        db::insert_well(&conn, bad, "BAD", None, None, Some(0.0)).unwrap();
        db::insert_standard_curves_as_opened_project(
            &conn, bad, depths.clone(), gr,
            vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n], vec![f32::NAN; n],
        )
        .unwrap();

        let features = vec!["GR".to_string()];
        let ids = vec![good.to_string(), bad.to_string()];
        let (_x, y, groups, empty, roster) =
            assemble_training(&conn, &ids, &features, "RHOB", None, None, DepthWindow::default());
        assert_eq!(groups.len(), y.len(), "every training row carries the well it came from");

        assert_eq!(y.len(), n, "the well with the target contributes all its rows");
        assert_eq!(
            empty,
            vec![bad.to_string()],
            "the target-less well is flagged empty, not silently dropped"
        );
        // SB-MLA-004. The empty well's rows were lost to a MISSING TARGET, not to a mask — and the
        // record says which, because the two call for opposite fixes.
        let bad_rec = roster.iter().find(|r| r.well_id == bad.to_string()).unwrap();
        assert_eq!(bad_rec.rows, 0);
        assert_eq!(bad_rec.masked, 0, "no mask was given, so nothing may be attributed to one");
        assert_eq!(bad_rec.incomplete, n, "the rows are accounted for, not merely absent");
    }

    /// Masking that empties a whole training well must be reported truthfully: the leaderboard
    /// shows the POST-mask contributing-well count and warns that blind-well CV fell back to
    /// random KFold — not the pre-mask request count, which hid the collapse.
    #[test]
    fn run_ml_eval_mask_collapse_is_reported() {
        let Some(_py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        use crate::db;
        use duckdb::Connection;
        use std::sync::Mutex;
        use uuid::Uuid;

        let conn = Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let n = 40usize;
        let depths: Vec<f32> = (0..n).map(|i| 1000.0 + i as f32).collect();
        let gr: Vec<f32> = (0..n).map(|i| 10.0 + (i % 20) as f32).collect();
        let rhob: Vec<f32> = gr.iter().map(|g| 2.0 * g + 1.0).collect();

        // Well A: 40 good rows, mask all 0. Well B: 40 rows, mask ALL 1 (fully excluded).
        let a = Uuid::new_v4();
        db::insert_well(&conn, a, "EV-A", None, None, Some(0.0)).unwrap();
        db::insert_standard_curves_as_opened_project(&conn, a, depths.clone(), gr.clone(), vec![f32::NAN; n], vec![f32::NAN; n], rhob.clone(), vec![f32::NAN; n], vec![f32::NAN; n]).unwrap();
        crate::equations::write_computed_curve(&conn, &a.to_string(), &depths, "MASK", &vec![0.0f32; n]).unwrap();
        let b = Uuid::new_v4();
        db::insert_well(&conn, b, "EV-B", None, None, Some(0.0)).unwrap();
        db::insert_standard_curves_as_opened_project(&conn, b, depths.clone(), gr.clone(), vec![f32::NAN; n], vec![f32::NAN; n], rhob, vec![f32::NAN; n], vec![f32::NAN; n]).unwrap();
        crate::equations::write_computed_curve(&conn, &b.to_string(), &depths, "MASK", &vec![1.0f32; n]).unwrap();

        let (ida, idb) = (a.to_string(), b.to_string());
        let db = Mutex::new(conn);
        let req = MlEvalRequest {
            input_set: None,
            task: "regression".into(),
            feature_curves: vec!["GR".into()],
            target_curve: "RHOB".into(),
            train_well_ids: vec![ida, idb],
            algorithms: vec!["linear".into()],
            params: Default::default(),
            params_for: None,
            subsets: vec![],
            enumerate_subsets: false,
            standardize: false,
            seed: Some(42),
            folds: Some(5),
            mask_curve: Some("MASK".into()),
            target_transform: None,
        };
        let r = run_ml_eval(&db, &req);
        assert!(r.error.is_none(), "eval should run: {:?}", r.error);
        // Only well A contributed after masking → the truthful count is 1, not the requested 2.
        assert_eq!(r.n_groups, 1, "post-mask contributing wells (was reporting the pre-mask 2)");
        assert!(r.cv.to_lowercase().contains("random"), "cv should reflect the KFold fallback: {}", r.cv);
        assert!(
            r.note.as_deref().unwrap_or("").contains("masking"),
            "a masking-collapse note is expected, got {:?}",
            r.note,
        );
    }

    #[test]
    fn classification_knn_labels_blobs_confidently() {
        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        // Two tight 2-D blobs labelled 0 / 1; apply points near each centre must get the
        // right label with probability ~1 and a "_PROB" output alongside the class.
        let mut x_train = Vec::new();
        let mut y_train = Vec::new();
        for i in 0..40 {
            let j = (i % 8) as f32 * 0.01;
            x_train.extend_from_slice(&[j, j]);
            y_train.push(0.0);
            x_train.extend_from_slice(&[10.0 + j, 10.0 + j]);
            y_train.push(1.0);
        }
        let x_apply = vec![0.02f32, 0.03, 10.05, 10.02];
        let (_, outs) = exec_ml(
            &py, "classification", "knn", &params(&[("n_neighbors", serde_json::json!(5))]),
            2, &x_train, Some(&y_train), &x_apply, 2,
        )
        .expect("classification run failed");
        assert_eq!(outs.len(), 2);
        assert_eq!(outs[1].0, "_PROB");
        assert_eq!(outs[0].1[0], 0.0);
        assert_eq!(outs[0].1[1], 1.0);
        assert!(outs[1].1[0] > 0.99 && outs[1].1[1] > 0.99);
    }

    #[test]
    fn clustering_kmeans_orders_by_first_feature() {
        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        // Blob A (low feature-0) interleaved with blob B (high) — cluster ids must come
        // back 0 for the LOW-mean blob regardless of k-means' internal label order.
        let mut x_apply = Vec::new();
        for i in 0..50 {
            let j = (i % 10) as f32 * 0.02;
            x_apply.extend_from_slice(&[50.0 + j, 1.0 + j]); // high blob first on purpose
            x_apply.extend_from_slice(&[1.0 + j, 50.0 + j]);
        }
        let (metrics, outs) = exec_ml(
            &py, "clustering", "kmeans", &params(&[("k", serde_json::json!(2))]),
            2, &[], None, &x_apply, 100,
        )
        .expect("clustering run failed");
        let labels = &outs[0].1;
        for s in 0..100 {
            let expected = if s % 2 == 0 { 1.0 } else { 0.0 }; // even rows = high blob = class 1
            assert_eq!(labels[s], expected, "sample {s}");
        }
        let sizes = &metrics["cluster_sizes"];
        assert_eq!(sizes["0"].as_i64(), Some(50));
        assert_eq!(sizes["1"].as_i64(), Some(50));
    }

    #[test]
    fn pca_returns_numbered_components() {
        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        // 3 features, the third a copy of the first: 2 components must carry ~all variance.
        let mut x_apply = Vec::new();
        for i in 0..200 {
            let a = (i as f32 * 0.37).sin();
            let b = (i as f32 * 0.11).cos();
            x_apply.extend_from_slice(&[a, b, a]);
        }
        let (metrics, outs) = exec_ml(
            &py, "reduction", "pca", &params(&[("n_components", serde_json::json!(2))]),
            3, &[], None, &x_apply, 200,
        )
        .expect("pca run failed");
        assert_eq!(outs.len(), 2);
        assert_eq!(outs[0].0, "1");
        assert_eq!(outs[1].0, "2");
        let ev = metrics["explained_variance_pct"].as_array().unwrap();
        let total: f64 = ev.iter().map(|v| v.as_f64().unwrap()).sum();
        assert!(total > 99.0, "explained variance = {total}%");
    }

    /// HDBSCAN is here for the one thing the other clustering methods cannot do: find a thin unit
    /// beside a thick one without being told how many units there are.
    ///
    /// k-means splits the thick group to balance its counts; DBSCAN needs a single `eps` that suits
    /// both densities at once, and no value does. So the fixture is deliberately lopsided — a large
    /// loose group and a small tight one — and the test asserts the small one survives as its own
    /// cluster rather than being absorbed or written off as noise.
    ///
    /// The second half is the part that would go wrong silently: HDBSCAN's `_PROB` is a membership
    /// STRENGTH within one cluster, and GMM's is a posterior ACROSS components. They are read off a
    /// track identically and mean different things, so the run must declare which it produced.
    #[test]
    fn hdbscan_keeps_a_thin_unit_beside_a_thick_one_and_says_its_prob_is_not_a_posterior() {
        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        // 300 samples spread wide, then 40 packed tight a long way off — a thick sand and a thin
        // coal. Deterministic, so the assertions below mean the same thing on every machine.
        let mut x: Vec<f32> = Vec::new();
        for i in 0..300 {
            x.push((i % 60) as f32 * 0.20 - 6.0);
        }
        for i in 0..40 {
            x.push(40.0 + (i % 4) as f32 * 0.02);
        }
        let n = x.len();

        let (metrics, outs) = exec_ml(
            &py,
            "clustering",
            "hdbscan",
            &params(&[("min_cluster_size", serde_json::json!(15))]),
            1,
            &x,
            None,
            &x,
            n,
        )
        .expect("hdbscan run failed");

        let chosen = metrics["chosen_k"].as_u64().unwrap_or(0);
        assert!(
            chosen >= 2,
            "the thin group must survive as its own cluster, not be absorbed: {metrics}",
        );
        assert!(
            metrics.get("k_ignored").and_then(|v| v.as_str()).is_some_and(|s| s.contains("chooses its own")),
            "a K the user typed must be said to be unused, not left looking honoured: {metrics}",
        );

        // The thin group's samples must not all be rejected — being outnumbered 300 to 40 is exactly
        // the case where a density method can write a real unit off as noise.
        let labels = &outs.iter().find(|(s, _)| s.is_empty()).expect("a label curve").1;
        let thin: Vec<f32> = labels[300..].to_vec();
        let assigned = thin.iter().filter(|v| v.is_finite() && **v >= 0.0).count();
        assert!(
            assigned >= 30,
            "{assigned} of 40 thin-unit samples were assigned; the rest were rejected as noise",
        );
        // ...and they are ONE cluster, distinct from the thick group's.
        let thin_id = thin.iter().find(|v| v.is_finite() && **v >= 0.0).copied().unwrap();
        assert!(
            labels[..300].iter().filter(|v| v.is_finite()).all(|v| *v != thin_id),
            "the thin unit shares a cluster id with the thick one",
        );

        // SB-MLA-030: a strength is not a posterior, and the run has to say so.
        assert!(
            outs.iter().any(|(s, _)| s == "_PROB"),
            "membership strength is what distinguishes a unit's core from its edge, and is carried",
        );
        let def = metrics["prob_definition"].as_str().unwrap_or("");
        assert!(
            def.contains("STRENGTH") && def.contains("NOT a posterior"),
            "HDBSCAN's _PROB must not be described as GMM's posterior: {def}",
        );
        assert_eq!(
            metrics["prob_normalisation"].as_str(),
            Some("none - it is a per-sample strength, not a distribution"),
        );
        // Both density methods reject samples, so both must report how many.
        assert!(metrics.get("n_rejected").is_some(), "the reject count is owed: {metrics}");
        assert!(metrics.get("noise_pct").is_some());
    }

    /// A run that FINISHED without covering every well leaves sets that read exactly like a
    /// complete run over a smaller selection — same set name, same module string.
    ///
    /// Cancellation was already marked (`SB-MLA-017`). This is the other route to partial coverage,
    /// and the one that looks normal: twelve wells with no usable samples is a data finding, the run
    /// succeeds, and the only place it is said is a result panel that is closed by the time anybody
    /// reads the curve.
    ///
    /// Pinned from both sides. A run that covered every well must stamp NOTHING, or the mark stops
    /// meaning anything; and the two marks must stay distinguishable, because "cancelled" and "some
    /// wells had no data" call for opposite responses — re-run it, versus go and look at the wells.
    #[test]
    fn a_run_that_finished_without_covering_every_well_says_so_and_a_complete_one_stays_silent() {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        let wid = uuid::Uuid::new_v4();
        crate::db::insert_well(&conn, wid, "SANDI-1", None, None, Some(0.0)).unwrap();
        let well = wid.to_string();
        let spec = crate::ancestry::LogSetSpec {
            set_name: "ML".into(),
            module: "ml:regression:rf".into(),
            params_json: serde_json::json!({ "algorithm": "rf" }).to_string(),
            inputs_json: "[]".into(),
        };
        let mk = || crate::ancestry::create_log_set(&conn, &well, &spec).unwrap().0;
        let read = |id: &str| -> serde_json::Value {
            let s: Option<String> = conn
                .query_row("SELECT params_json FROM log_sets WHERE set_id = ?1", duckdb::params![id], |r| r.get(0))
                .unwrap();
            serde_json::from_str(&s.unwrap_or_default()).unwrap_or(serde_json::json!({}))
        };

        // 68 of 80 wells: marked, and the ORIGINAL params survive the stamp.
        let partial = mk();
        assert_eq!(mark_incomplete_sets(&conn, &[partial.clone()], "partial", 68, 80, "n".into()), 1);
        let rec = read(&partial);
        assert_eq!(rec["partial"]["wells_written"].as_u64(), Some(68));
        assert_eq!(rec["partial"]["wells_in_scope"].as_u64(), Some(80));
        assert_eq!(rec["algorithm"], "rf", "the stamp must not throw away the run's own parameters");
        assert!(rec.get("cancelled").is_none(), "a finished run is not a cancelled one");

        // A cancelled run keeps its own distinct key — the two reasons are not interchangeable.
        let cancelled = mk();
        assert_eq!(mark_cancelled_sets(&conn, &[cancelled.clone()], 68, 80), 1);
        let rec = read(&cancelled);
        assert!(rec["cancelled"]["note"].as_str().is_some_and(|s| s.contains("cancelled")));
        assert!(rec.get("partial").is_none(), "a cancelled run is not a merely-incomplete one");

        // The other side: a set from a run that covered everything carries neither mark. Nothing
        // stamps it, so this asserts the CALLER's guard is what it is — see run_ml, where the mark
        // is only reached when written_sets.len() < apply.len().
        let complete = mk();
        let rec = read(&complete);
        assert!(
            rec.get("partial").is_none() && rec.get("cancelled").is_none(),
            "an unmarked set must stay unmarked, or the mark means nothing: {rec}",
        );
    }

    /// A transform is declared by NAME and resolved to the feature ORDER, and both ways of getting
    /// it wrong are refused rather than completed.
    ///
    /// Silently dropping an unrecognised transform to `none` would fit the model on a different
    /// column from the one asked for, and every number it produced would be in range and plausible.
    /// Silently skipping a transform whose curve is not in the run is the same failure arriving by
    /// the other route — it usually means the feature list was edited and the transform list was
    /// not, so the model quietly loses the log the user set.
    #[test]
    fn a_feature_transform_is_placed_by_name_and_refused_rather_than_dropped() {
        let feats = vec!["GR".to_string(), "RT".to_string(), "NPHI".to_string()];
        let tf = |c: &str, t: &str| CurveTransform { curve: c.into(), transform: t.into() };

        // Supplied out of order, and resolved to the FEATURE order rather than the supplied one.
        let ok = resolve_feature_transforms(&[tf("NPHI", "sqrt"), tf("RT", "LOG10")], &feats).unwrap();
        assert_eq!(ok, vec!["none", "log10", "sqrt"], "placed by name, and case-folded");

        // Nothing declared is every column untouched — not an error, and not a guess.
        assert_eq!(resolve_feature_transforms(&[], &feats).unwrap(), vec!["none", "none", "none"]);

        let unknown = resolve_feature_transforms(&[tf("RT", "logistic")], &feats).unwrap_err();
        assert!(
            unknown.contains("logistic") && unknown.contains("log10"),
            "an unknown transform is named, with the ones that exist: {unknown}",
        );

        let absent = resolve_feature_transforms(&[tf("PEF", "log10")], &feats).unwrap_err();
        assert!(
            absent.contains("PEF"),
            "a transform for a curve this run does not use is named, not skipped: {absent}",
        );
    }

    /// The transform has to travel INSIDE the artifact, exactly as the feature order does.
    ///
    /// A model fitted on log10(RT) and fed raw RT returns numbers that are in range, confident and
    /// wrong — the scaler absorbs none of it, and nothing downstream can catch it. So the apply
    /// runner takes the transform from the MODEL, and refuses a caller that states a different one.
    ///
    /// Pinned on the runner source rather than on a fitted artifact, because the alternative needs
    /// scikit-learn and would make the guard's own test skippable on a machine without it — the one
    /// contract that must never be optional.
    #[test]
    fn the_apply_runner_takes_the_transform_from_the_model_and_refuses_a_different_one() {
        let src = ML_APPLY_RUNNER;
        assert!(
            src.contains(r#"tf = list(bundle.get("transforms") or [])"#),
            "the transform is read from the artifact",
        );
        let refusal = src.find("refusing to apply it under").expect("a refusal by name");
        let read = src.find(r#"bundle.get("transforms")"#).expect("the read");
        assert!(read < refusal, "it is read from the model BEFORE the caller is checked against it");
        // ...and it is APPLIED, not merely compared. A guard that checked and then predicted on the
        // untransformed matrix would pass every assertion above and be the bug itself.
        let applied = src.find("for j, kind in enumerate(tf):").expect("the transform is applied");
        let scaled = src.find("As = scaler.transform(A)").expect("the scaler");
        assert!(
            refusal < applied && applied < scaled,
            "order must be: refuse a mismatch, apply the model's own transform, then standardise",
        );
        // The training runner must bake it in, or there is nothing for the above to read.
        assert!(
            ml_runner().contains(r#""transforms": list(TRANSFORMS)"#),
            "the fitted artifact carries the transform it was fitted under",
        );
    }

    /// A named input set is one of two stores, and the note says which it was. A delivery (an
    /// imported set) is SAID to have been read as one - on its own depths, its own curves - and is
    /// never reported as "read from the current store", which is what the note used to say of
    /// every well while the run in fact read the delivery. A well with neither kind of set is
    /// named, because its rows did come from the current values.
    ///
    /// Pinned from both sides: all wells on the delivery, one well with nothing, and no note at
    /// all when every well carries the log set.
    #[test]
    fn an_input_set_that_is_a_delivery_is_said_to_be_read_as_one_and_a_well_with_neither_is_named() {
        let delivery = ml_set_note("FPROOH", &[], 3, 3).expect("a delivery is worth saying");
        assert!(delivery.contains("IMPORTED set") && delivery.contains("own depths"), "{delivery}");
        assert!(!delivery.contains("CURRENT store"), "a delivery was not read from the current store: {delivery}");
        assert!(!delivery.contains("do not need choosing"), "the choice changes what is read: {delivery}");

        let patchy = ml_set_note("FINAL", &["W2"], 3, 0).expect("a well with neither is named");
        assert!(patchy.contains("FINAL") && patchy.contains("W2") && patchy.contains("CURRENT store"), "{patchy}");
        assert!(!patchy.contains("IMPORTED set"), "no well read a delivery here: {patchy}");

        let mixed = ml_set_note("FPROOH", &["W3"], 3, 2).unwrap();
        assert!(mixed.contains("2 of 3") && mixed.contains("W3"), "{mixed}");
        assert_eq!(ml_set_note("FINAL", &[], 3, 0), None, "every well has the log set: nothing to say");
    }

    /// A support-vector fit is the one phase of a portfolio run that can sit for an hour with no
    /// progress and no working Cancel, because scikit-learn's own `max_iter` default is `-1`.
    ///
    /// Pinned from both sides, because either alone would pass while the feature was broken. The
    /// bound has to be FINITE — a runner that quietly went back to `-1` would still fit, still score
    /// and still look right, and the only symptom is a window that stops responding. And the DIALOG
    /// has to show the same number, because the user is told what the fit is bounded at before they
    /// press Run; a default that disagreed with the runner's would make that reading a fiction.
    #[test]
    fn a_support_vector_fit_is_bounded_by_default_and_both_sides_agree() {
        assert!(
            SVM_DEFAULT_MAX_ITER > 0,
            "the support-vector bound went back to unlimited ({SVM_DEFAULT_MAX_ITER}), which is the \
             uncancellable hour-long fit this exists to end",
        );

        // Both algorithms take the shared constant. A literal here would be a second copy of the
        // number, free to drift from the one the dialog reads.
        let src = include_str!("ml.rs");
        for algo in ["SVR(", "SVC("] {
            let at = src.find(algo).unwrap_or_else(|| panic!("{algo} vanished from the runner"));
            let tail = &src[at..(at + 400).min(src.len())];
            assert!(
                tail.contains("max_iter=int(P(p, \"max_iter\", SVM_DEFAULT_MAX_ITER))"),
                "{algo} must take the shared bound, not a number of its own: {tail}",
            );
        }
        assert!(
            ml_runner().contains(&format!("SVM_DEFAULT_MAX_ITER = {SVM_DEFAULT_MAX_ITER}")),
            "the constant has to reach the generated Python, or the runner cannot name it",
        );

        // The dialog's default is what the user sees before the run, so it is part of the contract.
        let ts = include_str!("../../src/ui/mlDialog.ts");
        let shown = ts.matches("num(\"max_iter\", \"max iterations (-1 = no limit)\", ").count();
        assert_eq!(shown, 2, "the two support-vector entries should carry this field");
        assert_eq!(
            ts.matches(&format!(
                "num(\"max_iter\", \"max iterations (-1 = no limit)\", {SVM_DEFAULT_MAX_ITER})"
            ))
            .count(),
            2,
            "the dialog shows a different bound from the one the fit will use",
        );

        // The row cap is the same kind of contract: a finite default the runner names and the
        // dialog shows. Zero would mean every row, which on a field table is the fit that never ends.
        assert!(SVM_DEFAULT_MAX_ROWS > 0, "the row cap went back to every row ({SVM_DEFAULT_MAX_ROWS})");
        assert!(
            ml_runner().contains(&format!("SVM_DEFAULT_MAX_ROWS = {SVM_DEFAULT_MAX_ROWS}")),
            "the row cap has to reach the generated Python",
        );
        assert_eq!(
            ts.matches(&format!(
                "num(\"max_rows\", \"rows fitted at most (0 = every row)\", {SVM_DEFAULT_MAX_ROWS})"
            ))
            .count(),
            2,
            "the dialog shows a different row cap from the one the fit will use",
        );
    }

    /// A support-vector fit on a large table reads a drawn share of it, says so, and fits a
    /// standardised target.
    ///
    /// Pinned from both sides. The cap: a table over it is fitted on the stated share and the result
    /// says how many rows; with the cap lifted nothing is said, so a note printed unconditionally
    /// fails. The target: C and epsilon are amounts of the target, so an unscaled fit of a target in
    /// the millions with C = 10 cannot leave its mean - the same rock in another unit must score the
    /// same, and it does only when the target is standardised for the fit.
    #[test]
    fn a_support_vector_fit_reads_a_drawn_share_of_a_large_table_and_its_target_is_scaled() {
        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        let n = 1500usize;
        let x: Vec<f32> = (0..n).map(|i| i as f32 * 6.0 / n as f32).collect();
        let y: Vec<f32> = x.iter().map(|v| v.sin()).collect();
        let run = |p: &[(&str, serde_json::Value)], y: &[f32]| {
            exec_ml(&py, "regression", "svr", &params(p), 1, &x, Some(y), &x, n).expect("svr run failed")
        };

        let (capped, outs) = run(&[("max_rows", serde_json::json!(300))], &y);
        let note = capped.get("note").and_then(|v| v.as_str()).unwrap_or("");
        assert!(note.contains("fitted on 300 of 1500 rows"), "a capped fit must say what it read: {capped}");
        assert_eq!(outs[0].1.len(), n, "every applied row still gets a prediction");
        assert!(capped["r2_train"].as_f64().unwrap() > 0.9, "a fifth of a smooth curve is enough to fit it: {capped}");
        // The capped fit is what cross-validation and the comparison score too: a wrapper they
        // cannot fit would leave the score out (its error is caught) and nobody would be told.
        assert!(capped.get("cv_error").is_none() && capped["r2_cv"].as_f64().unwrap() > 0.9, "cross-validation fits the capped model: {capped}");
        let groups: Vec<f32> = (0..n).map(|i| (i % 3) as f32).collect();
        let cmp = exec_ml_eval(&py, "regression", 1, n, &x, &y, &groups, &[("svr".to_string(), vec![0usize])], true, 42, 3, &params(&[("max_rows", serde_json::json!(300))]), Some("svr"))
            .expect("comparison run failed");
        let row = &cmp.rows[0];
        assert!(row.error.is_none() && row.score.unwrap() > 0.9, "the comparison fits the capped model: {:?} {:?}", row.error, row.score);
        assert_eq!(row.importances.len(), 1, "and measures its input's importance through the cap");

        let (whole, _) = run(&[("max_rows", serde_json::json!(0))], &y);
        assert!(
            !whole.get("note").and_then(|v| v.as_str()).unwrap_or("").contains("fitted on"),
            "with the cap lifted every row is read and nothing is said: {whole}",
        );
        let (default, _) = run(&[], &y);
        assert!(default.get("note").is_none(), "a table under the default cap is fitted whole: {default}");

        // The same curve as a quantity in the millions. Unscaled, C = 10 holds the fit at the mean.
        let big: Vec<f32> = y.iter().map(|v| 1.0e6 * v + 3.0e6).collect();
        let (scaled, _) = run(&[], &big);
        let (a, b) = (default["r2_train"].as_f64().unwrap(), scaled["r2_train"].as_f64().unwrap());
        assert!(a > 0.9 && (a - b).abs() < 0.01, "one rock in two units must score the same: {a} against {b}");
        assert!(default.get("not_converged").is_none(), "the default bound lets a small fit finish: {default}");
    }

    /// A capped classifier draws its share from EACH class, and a rare class keeps at least five rows.
    ///
    /// Pinned from both sides by the row count the result states. Eight rows of one class in three
    /// thousand, at a tenth: a plain draw of the table reads 300 rows and may hold none of the
    /// eight; the draw by class reads 299 of the common class and five of the rare one. And the
    /// model must then answer the rare class where it sits, which a draw without it never does.
    #[test]
    fn a_capped_classifier_keeps_a_rare_class_in_its_drawn_share() {
        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        let n = 3000usize;
        // The rare class is the last eight rows, far from the rest on the one input.
        let x: Vec<f32> = (0..n).map(|i| if i >= n - 8 { 50.0 + i as f32 * 0.001 } else { i as f32 * 0.001 }).collect();
        let y: Vec<f32> = (0..n).map(|i| if i >= n - 8 { 1.0 } else { 0.0 }).collect();
        let (m, outs) = exec_ml(&py, "classification", "svm", &params(&[("max_rows", serde_json::json!(300))]), 1, &x, Some(&y), &x, n)
            .expect("svm run failed");
        let note = m.get("note").and_then(|v| v.as_str()).unwrap_or("");
        assert!(note.contains("fitted on 304 of 3000 rows"), "299 of the common class and five of the rare one: {m}");
        let answered = outs[0].1[n - 8..].iter().filter(|v| **v == 1.0).count();
        assert_eq!(answered, 8, "the rare class is answered where it sits: {:?}", &outs[0].1[n - 8..]);
    }

    /// A classifier's target must hold two classes on the rows the run can use, or it is refused.
    ///
    /// Pinned from both sides. With one class three estimators used to fit, answer it everywhere
    /// and score 100 %, and two failed under scikit-learn's own words: the refusal has to come
    /// first, in one wording, for the run and for the comparison. And a target with two classes
    /// must still fit, or a refusal that fired on every classification would pass the first half.
    #[test]
    fn a_classification_whose_target_holds_one_class_is_refused_by_name() {
        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        let n = 200usize;
        let x: Vec<f32> = (0..n).map(|i| i as f32 * 0.1).collect();
        let one: Vec<f32> = vec![0.0; n];
        let two: Vec<f32> = (0..n).map(|i| if i < n / 2 { 0.0 } else { 1.0 }).collect();
        for algo in ["gnb", "rf", "logreg"] {
            let refused = exec_ml(&py, "classification", algo, &Default::default(), 1, &x, Some(&one), &x, n)
                .expect_err("one class is not a classification");
            assert!(refused.contains("holds one class (0)") && refused.contains("Input curves"), "{algo}: {refused}");
            let (m, _) = exec_ml(&py, "classification", algo, &Default::default(), 1, &x, Some(&two), &x, n)
                .unwrap_or_else(|e| panic!("{algo} must still fit two classes: {e}"));
            assert!(m["accuracy_train"].as_f64().unwrap() > 0.9, "{algo}: {m}");
        }
        let groups: Vec<f32> = (0..n).map(|i| (i % 3) as f32).collect();
        let cmp = exec_ml_eval(&py, "classification", 1, n, &x, &one, &groups, &[("gnb".to_string(), vec![0usize])], true, 42, 3, &Default::default(), None);
        assert!(cmp.err().is_some_and(|e| e.contains("holds one class (0)")), "the comparison refuses it in the same words");

        // A continuous log is not a class curve: cut down to whole numbers a density becomes two
        // classes, which fits and means nothing. The two-class target above is the other side.
        let density: Vec<f32> = (0..n).map(|i| 1.9 + 0.004 * i as f32).collect();
        let refused = exec_ml(&py, "classification", "rf", &Default::default(), 1, &x, Some(&density), &x, n)
            .expect_err("a density is not a class curve");
        assert!(refused.contains("not a class curve") && refused.contains("Predicting to Continuous"), "{refused}");
        let cmp = exec_ml_eval(&py, "classification", 1, n, &x, &density, &groups, &[("gnb".to_string(), vec![0usize])], true, 42, 3, &Default::default(), None);
        assert!(cmp.err().is_some_and(|e| e.contains("not a class curve")), "the comparison refuses it too");
    }

    /// A class target's few values between two classes are left out and counted; a target that is
    /// mostly such values is left whole, for the runner to refuse as a continuous log.
    ///
    /// Pinned from both sides. Cutting a ragged edge down to its whole part put it in the lower
    /// class without a word; refusing a flag for 283 ragged depths in 462,853 refused a curve
    /// nobody thinks of as damaged. And dropping the fractional rows of a density would leave its
    /// few whole values to be fitted as classes, which is the silent run the refusal exists for.
    #[test]
    fn a_class_targets_few_fractional_rows_are_left_out_and_a_continuous_log_is_left_whole() {
        // Ten rows, two inputs each; rows 3 and 7 carry a value between two classes.
        let mut x: Vec<f32> = (0..20).map(|i| i as f32).collect();
        let mut y: Vec<f32> = vec![0.0, 1.0, 0.0, 0.3334, 1.0, 0.0, 1.0, 0.6667, 0.0, 1.0];
        let mut g: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0];
        assert_eq!(drop_fractional_class_rows(2, &mut x, &mut y, &mut g), 2);
        assert_eq!(y, vec![0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0], "only whole classes are left");
        assert_eq!(g, vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0], "each row keeps its well");
        assert_eq!(x, vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 16.0, 17.0, 18.0, 19.0], "and its own inputs");
        assert!(fractional_class_rows_note(2).starts_with("2 training sample(s) of the target are not whole numbers and were left out"));

        // A density: every value but one is fractional. Nothing is dropped.
        let mut xd: Vec<f32> = (0..6).map(|i| i as f32).collect();
        let mut yd: Vec<f32> = vec![2.31, 2.0, 2.45, 2.52, 1.95, 2.61];
        let mut gd: Vec<f32> = vec![0.0; 6];
        assert_eq!(drop_fractional_class_rows(1, &mut xd, &mut yd, &mut gd), 0, "a continuous log is left whole");
        assert_eq!(yd.len(), 6);
        // And a clean class curve loses nothing.
        let mut yc: Vec<f32> = vec![0.0, 1.0, 2.0];
        assert_eq!(drop_fractional_class_rows(1, &mut vec![0.0, 1.0, 2.0], &mut yc, &mut vec![0.0; 3]), 0);

        // The drop is asked where every classification assembles its rows: the run, the run fitted
        // in coverage segments, and the comparison.
        let src = include_str!("ml.rs");
        // (Each needle is also in this test once, which is the one more in each count.)
        assert_eq!(src.matches("drop_fractional_class_rows(d, &mut x_train, &mut y_train, &mut groups)").count(), 3, "the run and the comparison");
        assert_eq!(src.matches("drop_fractional_class_rows(sd, &mut x_train, &mut y_train, &mut groups)").count(), 2, "the coverage segments");
    }

    /// A classifier's accuracy is stated beside the score of answering the commonest class at every
    /// depth, and with how many depths of each class it found.
    ///
    /// Pinned from both sides. On a target that is 95 % one class the constant answer scores 0.95,
    /// and that number has to be the share of the commonest class on the rows scored - not the
    /// model's own accuracy, which a runner that copied one into the other would also pass as
    /// "stated". So the model here must beat it, and the rare class must be counted as found.
    #[test]
    fn a_classifiers_accuracy_is_stated_beside_the_constant_answer_and_what_each_class_found() {
        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        let n = 400usize;
        let x: Vec<f32> = (0..n).map(|i| i as f32 * 0.01).collect();
        let y: Vec<f32> = (0..n).map(|i| if i >= n - 20 { 1.0 } else { 0.0 }).collect();
        let (m, _) = exec_ml(&py, "classification", "rf", &Default::default(), 1, &x, Some(&y), &x, n).expect("rf run failed");
        assert_eq!(m["commonest_class"], serde_json::json!(0));
        let trivial = m["accuracy_trivial_train"].as_f64().unwrap();
        assert!((trivial - 0.95).abs() < 1e-9, "380 of 400 rows are class 0: {m}");
        assert!(m["accuracy_train"].as_f64().unwrap() > trivial, "a separable rare class is found, so the model beats the constant: {m}");
        assert_eq!(m["found_train"]["1"], serde_json::json!([20, 20]), "all twenty depths of the rare class: {m}");
        assert_eq!(m["found_train"]["0"], serde_json::json!([380, 380]));
    }

    /// A run that returns a whole-run error leaves its job FAILED, and a run that does not is left
    /// to its wells. Without the second half a helper that failed every job would pass.
    #[test]
    fn an_ml_run_that_returns_an_error_leaves_its_job_failed_and_a_clean_one_does_not() {
        let result = |error: Option<&str>| MlResult {
            outputs: vec![],
            metrics: serde_json::Value::Null,
            wells: vec![],
            notes: vec![],
            model_id: None,
            model_name: None,
            split: None,
            blind_plot: None,
            error: error.map(str::to_string),
        };
        let reg = crate::jobs::new_registry();
        let job = |label: &str| {
            let h = crate::jobs::register(&reg, uuid::Uuid::new_v4(), "Machine learning", label, vec![("w1".into(), "W1".into())], std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), true);
            h.running(1);
            h
        };
        let (bad, good) = (job("refused"), job("ran"));
        job_result(result(Some("the target holds one class")), &bad);
        job_result(result(None), &good);
        good.complete();
        bad.complete();
        let views = crate::jobs::list(&reg);
        let phase = |label: &str| views.iter().find(|v| v.label == label).map(|v| format!("{:?}", v.phase)).unwrap();
        assert_eq!(phase("refused"), "Failed", "the later completion must not overwrite the failure");
        assert_eq!(phase("ran"), "Completed");
        assert_eq!(views.iter().find(|v| v.label == "refused").unwrap().error.as_deref(), Some("the target holds one class"));
    }

    /// A fit that gave up and answers worse than the mean is not written; every other fit is.
    ///
    /// Pinned from both sides, because each half alone is a wrong rule. Refusing every fit that did
    /// not converge throws away a usable model that was one epoch short. Refusing every fit that
    /// scores badly hides a finished model the user is owed a look at. And the rule has to be asked
    /// BEFORE the model is saved and before a well is written, or it is a note beside a curve.
    #[test]
    fn a_fit_that_did_not_converge_and_answers_worse_than_the_mean_writes_nothing() {
        let j = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
        let gave_up_bad = j(r#"{"not_converged": "stopped", "r2_train": -5.8, "r2_cv": -1.2, "r2_blind": -4.86}"#);
        let why = unconverged_write_refusal("regression", &gave_up_bad).expect("worse than the mean and not converged");
        assert!(why.starts_with("not written") && why.contains("the blind rows") && why.contains("-4.86"), "{why}");
        assert!(why.contains("max iterations") && why.contains("Standardize inputs"), "a refusal names the fix: {why}");

        let gave_up_usable = j(r#"{"not_converged": "stopped", "r2_train": 0.9, "r2_blind": 0.35}"#);
        assert_eq!(unconverged_write_refusal("regression", &gave_up_usable), None, "short of its limit but usable: it writes");
        let finished_bad = j(r#"{"r2_train": 0.1, "r2_blind": -0.4}"#);
        assert_eq!(unconverged_write_refusal("regression", &finished_bad), None, "a finished model is the user's to read");

        // The most honest score the run has decides: blind, else cross-validation, else fitted rows.
        let no_blind = j(r#"{"not_converged": "stopped", "r2_train": 0.2, "r2_cv": -0.3}"#);
        assert!(unconverged_write_refusal("regression", &no_blind).unwrap().contains("cross-validation"));
        let fitted_only = j(r#"{"not_converged": "stopped", "r2_train": 0.2}"#);
        assert_eq!(unconverged_write_refusal("regression", &fitted_only), None);

        // A classifier's trivial answer is the commonest class.
        let clf = |acc: f64| j(&format!(r#"{{"not_converged": "stopped", "accuracy_train": 0.9, "accuracy_blind": {acc}, "class_counts": {{"0": 700, "1": 300}}}}"#));
        assert!(unconverged_write_refusal("classification", &clf(0.55)).unwrap().contains("70 %"));
        assert_eq!(unconverged_write_refusal("classification", &clf(0.75)), None);
        assert_eq!(unconverged_write_refusal("clustering", &gave_up_bad), None, "a clustering has no score to be worse than");

        // Asked before the model is saved and before any well is written.
        // Each needle is in the file twice: once where run_ml does it and once here, so a needle
        // that only this test still holds is a failure and not a pass.
        let src = include_str!("ml.rs");
        let once_in_run_ml = |needle: &str| {
            assert_eq!(src.matches(needle).count(), 2, "run_ml no longer holds: {needle}");
            src.find(needle).unwrap()
        };
        let asked = once_in_run_ml("let refused = unconverged_write_refusal(&req.task, &metrics);");
        let guarded_save = once_in_run_ml("save_name.as_ref().filter(|_| refused.is_none())");
        let guarded_well = once_in_run_ml("rows_predicted: 0, error: Some(why.clone())");
        assert!(asked < guarded_save && guarded_save < guarded_well, "asked first, then the save, then each well");
    }

    /// An optimiser that gave up looks exactly like a model that merely did badly — on real data an
    /// MLP that hit `max_iter` returned −50 R² and sat in the leaderboard as an ordinary losing
    /// candidate. scikit-learn says so through `ConvergenceWarning`, and the runner used to discard
    /// it: warnings go to stderr, and only the LAST stderr line is read, as the error.
    ///
    /// Pinned from both sides. A run capped at one iteration must SAY it did not converge; the same
    /// algorithm given room to finish must stay silent — without that half, a runner that reported
    /// "did not converge" unconditionally would pass, and the flag would mean nothing.
    #[test]
    fn a_fit_that_ran_out_of_iterations_says_so_instead_of_reporting_a_bad_score() {
        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        // Deliberately the EASIEST target an MLP has: linear, and small enough in range that the
        // loss reaches the solver's own tolerance rather than merely trending toward it. A harder
        // fixture makes the second half of this test measure the fixture instead of the flag.
        let n = 240usize;
        let x: Vec<f32> = (0..n).map(|i| i as f32 * 0.05).collect();
        let y: Vec<f32> = x.iter().map(|v| 0.05 * v).collect();

        let run = |iters: i64| {
            let (metrics, _outs) = exec_ml(
                &py,
                "regression",
                "ann",
                &params(&[("max_iter", serde_json::json!(iters)), ("hidden", serde_json::json!("32,16"))]),
                1,
                &x,
                Some(&y),
                &x,
                n,
            )
            .expect("ann run failed");
            metrics
        };

        let starved = run(1);
        let note = starved.get("not_converged").and_then(|v| v.as_str());
        assert!(
            note.is_some_and(|s| !s.trim().is_empty()),
            "a fit stopped at one iteration must report that it did not converge, not only a poor \
             score: {starved}",
        );

        let finished = run(20000);
        assert!(
            finished.get("not_converged").is_none(),
            "a fit given room to finish must stay silent, or the flag says nothing: {finished}",
        );
    }

    /// A propagated curve is quoted in exactly the wells that have no measured target to check it
    /// against, so the three curves beside it ARE the check.
    ///
    /// Pinned from both sides, because either half alone passes while the feature is broken. With
    /// ONE neighbour the band must COLLAPSE — the single nearest rock's measured value IS the
    /// prediction, so `_MIN`, `_MAX` and the prediction are the same number. That is the sharpest
    /// available statement that the band is the neighbours' own measured values and not a fitted
    /// interval: a runner emitting prediction ± sigma, or a spread taken from anywhere else, cannot
    /// reproduce it. And over rock that genuinely varies the band must have WIDTH, or a runner that
    /// wrote MIN = MAX = prediction unconditionally would pass the first half and say nothing.
    ///
    /// `_DIST` is pinned separately and it is the one this product never had: a sample far outside
    /// the fitted range must report a far LARGER distance than one inside it, or the curve cannot do
    /// the only job it exists for — telling the reader the prediction there is an extrapolation.
    #[test]
    fn a_knn_band_is_the_neighbours_own_values_and_its_distance_warns_off_the_fitted_range() {
        // The runner writes these three suffixes as Python string literals, while the naming and
        // unit rules on this side match on constants. Same-string agreement is the whole basis for
        // the band being nameable: a runner emitting "_LO" would produce three curves that
        // `out_name_for` and `unit_for_output` have never heard of, and they would be written with
        // no unit and no transform-aware name, silently. Checked before the interpreter guard below
        // so this half runs on every machine, python or not.
        let rt = ml_runner();
        for s in [BAND_MIN_SUFFIX, BAND_MAX_SUFFIX, BAND_DIST_SUFFIX] {
            assert!(
                rt.contains(&format!("(\"{s}\",")),
                "the runner must emit the {s} output under exactly that name",
            );
        }

        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };

        let n = 200usize;
        let x: Vec<f32> = (0..n).map(|i| i as f32 / n as f32).collect();
        // Alternating offset so ADJACENT samples carry genuinely different measured values. Without
        // it a zero-width band would be the honest answer and the width half of this test would be
        // measuring the fixture rather than the runner.
        let y: Vec<f32> =
            (0..n).map(|i| x[i] * 2.0 + if i % 2 == 0 { 0.5 } else { -0.5 }).collect();
        // Three points well inside the fitted range, then one a long way outside it.
        let ax: Vec<f32> = vec![0.25, 0.50, 0.75, 5.0];
        let m = ax.len();

        let run = |k: i64| {
            exec_ml(
                &py,
                "regression",
                "knn",
                &params(&[("k_neighbors", serde_json::json!(k))]),
                1,
                &x,
                Some(&y),
                &ax,
                m,
            )
            .expect("knn run failed")
        };
        let pick = |outs: &[(String, Vec<f32>)], s: &str| -> Vec<f32> {
            outs.iter()
                .find(|(sf, _)| sf == s)
                .unwrap_or_else(|| panic!("the run wrote no '{s}' output"))
                .1
                .clone()
        };

        let (_, one) = run(1);
        let (p1, lo1, hi1) =
            (pick(&one, ""), pick(&one, BAND_MIN_SUFFIX), pick(&one, BAND_MAX_SUFFIX));
        for i in 0..m {
            assert!(
                (p1[i] - lo1[i]).abs() < 1e-5 && (p1[i] - hi1[i]).abs() < 1e-5,
                "with one neighbour the band is that neighbour's own value, so it must collapse \
                 onto the prediction — got {} in [{}, {}] at sample {i}",
                p1[i], lo1[i], hi1[i],
            );
        }

        let (met, many) = run(8);
        let (p8, lo8, hi8, d8) = (
            pick(&many, ""),
            pick(&many, BAND_MIN_SUFFIX),
            pick(&many, BAND_MAX_SUFFIX),
            pick(&many, BAND_DIST_SUFFIX),
        );
        for i in 0..m {
            assert!(
                lo8[i] <= p8[i] + 1e-5 && p8[i] <= hi8[i] + 1e-5,
                "the prediction is a blend of the neighbours, so it cannot fall outside their own \
                 range — got {} in [{}, {}] at sample {i}",
                p8[i], lo8[i], hi8[i],
            );
        }
        assert!(
            (0..3).all(|i| hi8[i] - lo8[i] > 0.5),
            "over rock whose neighbours genuinely disagree the band must have width, or MIN = MAX = \
             prediction would pass the collapse test above and mean nothing: {lo8:?} {hi8:?}",
        );

        assert!(
            d8[3] > d8[0] * 5.0,
            "a sample far off the fitted range must report a far larger neighbour distance than one \
             inside it, or the curve cannot say where a prediction is extrapolating: {d8:?}",
        );
        assert!(
            met.get("knn_dist_train_p90").is_some(),
            "the distance curve needs the fitted rock's own distance as a scale to be read \
             against, or a reader has no way to tell 0.8 from far: {met}",
        );
    }

    /// The cluster table is what the merge decision is made from, and both halves of a cell have to
    /// be right or it cannot support one.
    ///
    /// **Own units, pinned by the value.** The run standardises before clustering, so the mean is
    /// sitting in a standardised matrix at the moment it would be easiest to report — and a table of
    /// z-scores reads as perfectly reasonable numbers. It just cannot be checked against a cutoff, a
    /// chartbook or another well, which is every use it has. A cluster centred on 20 API must report
    /// about 20, not about −1.
    ///
    /// **The range is real spread, pinned from both sides.** A tight cluster must report a narrow
    /// P10–P90 and a smeared one a wide one. Without the first half a runner emitting a constant
    /// passes; without the second, one emitting zero width passes. The distinction is the whole
    /// point: two clusters with the same mean and no overlap are two rocks, two with the same mean
    /// and overlapping ranges are one rock split in half, and a column of means makes them identical.
    #[test]
    fn a_cluster_table_reports_each_cluster_in_its_own_units_and_its_real_spread() {
        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };

        // Two groups far enough apart that the partition is not in question — this test is about
        // what gets REPORTED about them, not about whether k-means can find them. The first group
        // is deliberately tight and the second deliberately smeared, on the same curve.
        let mut x: Vec<f32> = Vec::new();
        for i in 0..150 {
            x.push(19.5 + (i % 3) as f32 * 0.5);
            x.push(2.20 + (i % 5) as f32 * 0.01);
        }
        for i in 0..150 {
            x.push(100.0 + (i % 41) as f32);
            x.push(2.60 + (i % 5) as f32 * 0.01);
        }
        let names = vec!["GR".to_string(), "RHOB".to_string()];

        let run = exec_ml_full(
            &py,
            "clustering",
            "kmeans",
            &params(&[("k", serde_json::json!(2))]),
            2,
            &x,
            None,
            &x,
            300,
            &names,
            &[],
            None,
            None,
            &[],
            &NormBasis::Data,
        )
        .expect("clustering ran");

        let stats = run
            .metrics
            .get("cluster_stats")
            .and_then(|v| v.as_array())
            .expect("a clustering run must report its cluster table");
        assert_eq!(stats.len(), 2, "two separated groups, two clusters: {stats:?}");
        // The curves in the run's order ride beside the table: a row's own keys are alphabetical,
        // so they cannot say which curve the ids are numbered by.
        assert_eq!(run.metrics["cluster_curves"], serde_json::json!(["GR", "RHOB"]), "the run's curve order");

        let gr = |i: usize, key: &str| {
            stats[i]["curves"]["GR"][key]
                .as_f64()
                .unwrap_or_else(|| panic!("cluster {i} reports no GR {key}: {stats:?}"))
        };

        // Ids are ordered by ascending first-feature mean, so cluster 0 is the tight low-GR group.
        assert!(
            (gr(0, "mean") - 20.0).abs() < 2.0,
            "the table must be in the CURVE'S OWN units - a standardised mean would be near -1 here \
             and could not be read against a cutoff or another well: got {}",
            gr(0, "mean"),
        );

        let tight = gr(0, "p90") - gr(0, "p10");
        let smeared = gr(1, "p90") - gr(1, "p10");
        assert!(
            tight < 2.0,
            "a tight cluster must report a narrow range, or the range says nothing: {tight}",
        );
        assert!(
            smeared > 20.0,
            "a smeared cluster must report a wide one, or a runner writing zero width would pass \
             the half above and the table could not tell two rocks from one split in half: {smeared}",
        );

        let total: i64 = stats.iter().map(|s| s["n"].as_i64().unwrap_or(0)).sum();
        assert_eq!(total, 300, "every clustered sample belongs to exactly one row: {stats:?}");
    }

    /// There are 2^n − 1 curve combinations and a cap is unavoidable, so the contract is not that
    /// everything is scored — it is WHICH ones a cap gives up.
    ///
    /// Largest-first means the full set and every drop-one set are scored before anything else, and
    /// those are exactly the runs the per-curve comparison needs: each curve both included and
    /// excluded at least once. A bit-order enumeration would keep an arbitrary scatter and leave
    /// some curve never scored against a run lacking it, with nothing in the table showing which.
    #[test]
    fn a_capped_curve_sweep_drops_the_smallest_combinations_and_keeps_every_drop_one_set() {
        let all = subsets_largest_first(4, usize::MAX);
        assert_eq!(all.len(), 15, "every non-empty subset of four, once: {all:?}");
        let mut seen = std::collections::HashSet::new();
        assert!(all.iter().all(|s| seen.insert(s.clone())), "no combination twice: {all:?}");
        assert!(
            all.windows(2).all(|w| w[0].len() >= w[1].len()),
            "largest first, or a cap drops the wrong ones: {all:?}",
        );

        let capped = subsets_largest_first(4, 5);
        assert_eq!(capped.len(), 5, "a cap is a cap: {capped:?}");
        assert_eq!(capped[0], vec![0, 1, 2, 3], "the full set is scored first: {capped:?}");
        for drop in 0..4 {
            let want: Vec<usize> = (0..4).filter(|&i| i != drop).collect();
            assert!(
                capped.contains(&want),
                "the run without curve {drop} must survive a cap, or that curve's value cannot be \
                 measured at all: {capped:?}",
            );
        }
    }

    /// The question is what a curve is WORTH, and the two ways of getting it wrong are opposite.
    ///
    /// A curve the best model would score identically without is worth ZERO, however prominent it
    /// looks in the winning combination — that is the whole reason this is measured across re-fits
    /// rather than read off permutation importance, which would credit a curve for work a stand-in
    /// would have done. And a curve that was never dropped has NO measured value, which must not be
    /// reported as zero: "we asked and it added nothing" and "we never asked" are opposite findings
    /// and would send a logging decision in opposite directions.
    #[test]
    fn a_curve_that_changes_nothing_is_worth_zero_and_one_never_dropped_is_worth_unknown() {
        let row = |feats: &[&str], score: f64| MlEvalRow {
            algorithm: "rf".into(),
            features: feats.iter().map(|s| s.to_string()).collect(),
            score: Some(score),
            score_std: None,
            score_pooled: None,
            n_score_folds: 5,
            n_unconverged: 0,
            converge_note: String::new(),
            metrics: serde_json::Value::Null,
            importances: vec![],
            importances_std: vec![],
            n_imp_folds: 0,
            confusion: None,
            labels: None,
            blind_pred: vec![],
            error: None,
        };

        // GR carries the model; DT rides along and changes nothing; RHOB is in every scored
        // combination, so nothing here can say what it is worth.
        let feats = vec!["GR".to_string(), "DT".to_string(), "RHOB".to_string()];
        let rows =
            vec![row(&["GR", "DT", "RHOB"], 0.81), row(&["GR", "RHOB"], 0.81), row(&["DT", "RHOB"], 0.32)];

        let v = curve_values(&rows, &feats);
        let get = |c: &str| v.iter().find(|x| x.curve == c).expect("every input curve is reported");

        assert!(
            (get("GR").gain.expect("GR was both kept and dropped") - 0.49).abs() < 1e-9,
            "GR is the difference between 0.81 and 0.32: {:?}",
            get("GR"),
        );
        assert!(get("GR").in_best, "every top-scoring combination uses GR: {:?}", get("GR"));
        assert!(
            get("DT").gain.expect("DT was both kept and dropped").abs() < 1e-9,
            "DT is in the winning combination and buys nothing - that is the finding: {:?}",
            get("DT"),
        );
        assert!(
            get("RHOB").best_without.is_none() && get("RHOB").gain.is_none(),
            "a curve never dropped has an UNKNOWN value, never zero: {:?}",
            get("RHOB"),
        );

        assert_eq!(v[0].curve, "GR", "most valuable first: {v:?}");
        assert_eq!(
            v.last().expect("three curves").curve,
            "RHOB",
            "an unmeasured curve sorts last rather than among the worthless ones: {v:?}",
        );
    }

    /// Two sides of a split can agree exactly on mean and standard deviation and still be different
    /// rock. The balance table reported only those two, so a draw like this one passed as
    /// representative while its tails, its mode and its asymmetry all disagreed — and the blind
    /// score computed on it is then a statement about a population the model was never fitted to.
    ///
    /// The fixture is built so the old table CANNOT flag it: the blind side is standardised onto the
    /// fit side's own mean and standard deviation, so `mean_shift_sd` is ~0 by construction and the
    /// only evidence left is the shape.
    ///
    /// Pinned from both sides. The divergent half alone would pass on an implementation that
    /// returned noise for every shape field, so the second half feeds the two sides the SAME
    /// distribution and requires the shape fields to agree.
    #[test]
    fn a_balance_table_names_a_draw_that_matches_in_the_centre_and_diverges_in_the_tail() {
        let half = 200usize;
        // Fit: a symmetric triangular distribution (the sum of two uniforms), so it has a genuine
        // central mode and zero skew.
        let fit: Vec<f32> = (0..half)
            .map(|i| ((i % 20) as f32 / 19.0 - 0.5) + ((i / 20) as f32 / 9.0 - 0.5))
            .collect();
        let fmean = fit.iter().sum::<f32>() / half as f32;
        let fsd = (fit.iter().map(|v| (v - fmean).powi(2)).sum::<f32>() / half as f32).sqrt();
        // Blind: strongly right-skewed, then standardised ONTO the fit side's mean and sd.
        let raw: Vec<f32> = (0..half).map(|j| (j as f32 / (half - 1) as f32).powi(5)).collect();
        let rmean = raw.iter().sum::<f32>() / half as f32;
        let rsd = (raw.iter().map(|v| (v - rmean).powi(2)).sum::<f32>() / half as f32).sqrt();
        let blind: Vec<f32> = raw.iter().map(|v| (v - rmean) / rsd * fsd + fmean).collect();

        let build = |a: &[f32], b: &[f32]| {
            let vals: Vec<f32> = a.iter().chain(b.iter()).copied().collect();
            let mask: Vec<f32> = (0..vals.len()).map(|i| if i < a.len() { 0.0 } else { 1.0 }).collect();
            let table =
                balance_table(&["GR".to_string()], 1, &vals, Some(&vals), &mask);
            assert_eq!(table.len(), 2, "one row per feature plus the target");
            table
        };

        let table = build(&fit, &blind);
        let row = &table[0];
        assert_eq!(row["name"], "GR", "the curve is NAMED, not called x0");
        assert_eq!(table[1]["name"], "(target)", "the target is compared, not only the inputs");

        // The two statistics the table used to carry agree — this draw looks clean.
        let (fm, bm) = (row["fit_mean"].as_f64().unwrap(), row["blind_mean"].as_f64().unwrap());
        let (fs, bs) = (row["fit_sd"].as_f64().unwrap(), row["blind_sd"].as_f64().unwrap());
        assert!((fm - bm).abs() < 1e-4, "fixture: means must match ({fm} vs {bm})");
        assert!((fs - bs).abs() < 1e-4, "fixture: sds must match ({fs} vs {bs})");
        assert!(
            row["mean_shift_sd"].as_f64().unwrap().abs() < 1e-3,
            "the old table would have called this representative",
        );

        // ...and the shape says otherwise, in three independent ways.
        let g = |side: &str, k: &str| row[side][k].as_f64().unwrap();
        assert!(
            g("blind", "skew") - g("fit", "skew") > 1.0,
            "skew must separate them: fit {:.3}, blind {:.3}",
            g("fit", "skew"),
            g("blind", "skew"),
        );
        assert!(
            (g("fit", "p90") - g("blind", "p90")).abs() > 0.3 * fs,
            "P90 must separate them: fit {:.4}, blind {:.4}",
            g("fit", "p90"),
            g("blind", "p90"),
        );
        assert!(
            g("blind", "mode") < g("fit", "mode"),
            "a right-skewed side has its mode BELOW a symmetric one of the same mean: fit {:.4}, blind {:.4}",
            g("fit", "mode"),
            g("blind", "mode"),
        );
        for side in ["fit", "blind"] {
            assert_eq!(row[side]["n"].as_u64(), Some(half as u64));
            for k in ["mean", "sd", "p10", "p50", "p90", "mode", "skew"] {
                assert!(row[side][k].as_f64().is_some_and(f64::is_finite), "{side}.{k} is not a number");
            }
        }

        // The other side of the pin: the same distribution on both sides must AGREE on every shape
        // field. Without this, an implementation returning noise would satisfy everything above.
        let same = build(&fit, &fit);
        let s = &same[0];
        for k in ["mean", "sd", "p10", "p50", "p90", "mode", "skew"] {
            let (a, b) = (s["fit"][k].as_f64().unwrap(), s["blind"][k].as_f64().unwrap());
            assert!((a - b).abs() < 1e-6, "identical sides must agree on {k}: {a} vs {b}");
        }
    }

    /// The leaderboard used to print the POOLED out-of-fold score with the PER-FOLD spread beside
    /// it, so "0.327 ± 0.094" described a typical well that actually scored 0.216 — found on a real
    /// five-well delivery and reproduced exactly in sklearn.
    ///
    /// Pinned on a fixture built to make the two diverge on purpose: three wells whose x (and so
    /// whose y) are offset far apart, with a within-well wiggle that x cannot predict. Globally the
    /// offsets are most of the variance and the model captures them, so pooled R² is near 1. Within
    /// any one held-out well the offset is a constant and only the wiggle is left, so the fold score
    /// is poor. That is the same geometry as a real field — wells differ in level — which is why the
    /// gap is not an artefact of the fixture.
    ///
    /// Pinned from BOTH sides: the low assertion alone would pass on a score that had become NaN,
    /// zero or None, and the high assertion alone would pass on the old conflated number.
    #[test]
    fn a_leaderboard_ranks_on_the_per_well_mean_and_keeps_the_pooled_score_under_its_own_name() {
        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        let mut x = Vec::new();
        let mut y = Vec::new();
        let mut g = Vec::new();
        for well in 0..3 {
            for i in 0..40 {
                // Wells sit 10 apart; x moves only 0..1 inside a well.
                let xv = 10.0 * well as f32 + i as f32 * 0.025;
                // Amplitude 1 against a within-well x range of 1: inside a well the wiggle
                // dominates and is uncorrelated with x, so there is nothing for a fold to score.
                let wiggle = if i % 2 == 0 { 1.0 } else { -1.0 };
                x.push(xv);
                y.push(xv + wiggle);
                g.push(well as f32);
            }
        }
        let combos = vec![("linear".to_string(), vec![0usize])];
        let out = exec_ml_eval(
            &py, "regression", 1, y.len(), &x, &y, &g, &combos, false, 42, 3, &Default::default(), None,
        )
        .expect("eval run failed");
        let row = out.rows.first().expect("one row");
        assert!(row.error.is_none(), "row errored: {:?}", row.error);

        let mean_of_folds = row.score.expect("a per-fold mean");
        let pooled = row.score_pooled.expect("a pooled score under its own name");
        assert_eq!(row.n_score_folds, 3, "the mean is over one score per well");

        // The headline is the per-well mean, and on this fixture that is POOR — which is the
        // honest answer to "what will the next well score".
        assert!(
            mean_of_folds < 0.5,
            "score must be the mean of the per-well folds, which is poor here; got {mean_of_folds}"
        );
        // ...and it is a real number, not a hole. Without this the assertion above passes on NaN.
        assert!(
            mean_of_folds.is_finite() && mean_of_folds > -5.0,
            "score is not a number: {mean_of_folds}"
        );
        // The pooled figure still ships, still flatters, and is now named as itself.
        assert!(pooled > 0.9, "pooled out-of-fold R2 should be high here; got {pooled}");
        assert!(
            pooled - mean_of_folds > 0.4,
            "the two estimators must stay distinct - pooled {pooled}, mean of folds {mean_of_folds}"
        );
        // The spread describes the number in front of it. It is the spread of the fold scores, so
        // it cannot be larger than the gap it used to be printed across.
        let sd = row.score_std.expect("a spread");
        assert!(sd.is_finite(), "spread is not a number: {sd}");
    }

    #[test]
    fn eval_leaderboard_blind_well_cv_ranks_linear_top() {
        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        // 3 wells (groups), single feature, exact y = 2x + 1. Under blind-well GroupKFold the
        // linear model must generalize (R^2 ~ 1) to the held-out well; compare linear vs rf.
        let mut x = Vec::new();
        let mut y = Vec::new();
        let mut g = Vec::new();
        for well in 0..3 {
            for i in 0..40 {
                let xv = (well * 40 + i) as f32 * 0.5;
                x.push(xv);
                y.push(2.0 * xv + 1.0);
                g.push(well as f32);
            }
        }
        let combos = vec![("linear".to_string(), vec![0usize]), ("rf".to_string(), vec![0usize])];
        let out = exec_ml_eval(&py, "regression", 1, y.len(), &x, &y, &g, &combos, false, 42, 3, &Default::default(), None)
            .expect("eval run failed");
        assert_eq!(out.cv, "blind-well GroupKFold");
        assert_eq!(out.n_groups, 3);
        let lin = out.rows.iter().find(|r| r.algorithm == "linear").expect("linear row");
        assert!(lin.error.is_none(), "linear errored: {:?}", lin.error);
        assert!(lin.score.unwrap() > 0.999, "linear blind-well R2 = {:?}", lin.score);
        assert_eq!(lin.importances.len(), 1);

        // The crossplot's alignment contract. `blind_actual[i]` and `blind_pred[i]` must be the same
        // ROW, and `blind_group[i]` must be that row's well — a misalignment produces a scatter that
        // looks entirely plausible and describes nothing, which nothing downstream could catch.
        //
        // Pinned on an EXACT relationship, so alignment and correctness are separable: y = 2x + 1
        // means a correctly aligned linear prediction lands on its own actual to within rounding,
        // while any shuffle of one array against the other scatters immediately. The runner rounds
        // to six decimals for the wire, so the tolerance is about that and nothing else.
        assert_eq!(
            lin.blind_pred.len(),
            out.blind_actual.len(),
            "one prediction per sampled row, or the two arrays cannot be indexed together",
        );
        assert_eq!(out.blind_group.len(), out.blind_actual.len(), "one well per sampled row");
        assert_eq!(out.blind_total, y.len(), "the total is the population, not the sample");
        assert!(out.blind_sampled > 0 && out.blind_sampled <= out.blind_total);
        let mut checked = 0;
        for (i, (a, p)) in out.blind_actual.iter().zip(lin.blind_pred.iter()).enumerate() {
            let (Some(a), Some(p)) = (a, p) else { continue };
            assert!(
                (a - p).abs() < 1e-3,
                "row {i}: actual {a} against prediction {p} - the two arrays are not the same rows",
            );
            assert!(out.blind_group[i] < 3, "row {i} names well {} of 3", out.blind_group[i]);
            checked += 1;
        }
        assert!(checked > 10, "only {checked} rows carried both an actual and a prediction");
    }

    #[test]
    fn eval_leaderboard_classification_returns_confusion() {
        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        // 3 wells, two separable 2-D blobs per well labelled 0/1. Blind-well accuracy ~1 and a
        // 2x2 confusion matrix must come back with the class labels.
        let mut x = Vec::new();
        let mut y = Vec::new();
        let mut g = Vec::new();
        for well in 0..3 {
            for i in 0..30 {
                let j = (i % 6) as f32 * 0.01;
                x.extend_from_slice(&[j, j]);
                y.push(0.0);
                g.push(well as f32);
                x.extend_from_slice(&[10.0 + j, 10.0 + j]);
                y.push(1.0);
                g.push(well as f32);
            }
        }
        let combos = vec![("knn".to_string(), vec![0usize, 1usize])];
        let out = exec_ml_eval(&py, "classification", 2, y.len(), &x, &y, &g, &combos, true, 42, 3, &Default::default(), None)
            .expect("eval run failed");
        let row = &out.rows[0];
        assert!(row.error.is_none(), "knn errored: {:?}", row.error);
        assert!(row.score.unwrap() > 0.99, "blind-well accuracy = {:?}", row.score);
        let conf = row.confusion.as_ref().expect("confusion matrix");
        assert_eq!(conf.len(), 2);
        assert_eq!(row.labels.as_ref().unwrap(), &vec![0i64, 1]);
    }

    /// SB-MLA-028 / SB-MLA-T29. The spec asks for a direct structural assertion — that no transform
    /// is fitted on data outside the fold's training partition — and deliberately does not assert a
    /// magnitude, because the size of the leak is fixture-dependent while the pipeline order is not.
    ///
    /// Pinned from BOTH sides on purpose. Asserting only "a scaler is fitted per fold" would pass on
    /// an implementation that ALSO standardized globally and then re-standardized inside the fold;
    /// asserting only "nothing is fitted before the split" would pass on one that never standardized
    /// at all. The two halves together admit one arrangement.
    #[test]
    fn no_transform_is_fitted_outside_the_folds_training_rows() {
        let src = ml_eval_runner();
        let src = src.as_str();

        // Side one: nothing is fitted before the split, and the split sees the RAW matrix.
        assert!(
            !src.contains("fit_transform"),
            "a fit_transform survives in the leaderboard runner; a transform fitted over the whole \
             matrix has seen the held-out well"
        );
        assert!(
            src.contains("splitter.split(X, y, groups)") && src.contains("splitter.split(X, y)"),
            "the splitter must partition the raw matrix - splitting a pre-transformed one is the \
             leak with an extra step"
        );

        // Side two: the scaler that does exist is fitted on the fold's TRAINING rows, and does so
        // after the folds are known.
        let fit = src.find("StandardScaler().fit(X[tr])").expect(
            "the per-fold scaler must be fitted on the fold's training rows, X[tr], and nothing else",
        );
        let split = src.find("splitter.split(").expect("splitter");
        assert!(
            fit > split,
            "the scaler is fitted at byte {fit}, before the folds exist at byte {split}"
        );

        // And the importance is measured on the held-out rows, by the fold's own model - not on a
        // second model refitted over everything, which is what this file did until 2026-08-07.
        assert!(
            src.contains("permutation_importance(m, Xte, yt[te]"),
            "permutation importance must be measured on the held-out partition, so it answers the \
             same question the blind score does"
        );
    }

    /// SB-MLA-026 / SB-MLA-T27. The requirement asks for a test asserting that the evaluation and
    /// training paths construct identical estimators for every supported algorithm. The strongest
    /// form of that assertion is that there is only one construction to compare: both runners are
    /// composed from `ML_BUILD_MODEL`, so an estimator cannot be declared in one and not the other.
    ///
    /// Pinned from both sides. "Both embed the fragment" alone would pass on a runner that embedded
    /// it and then shadowed it with a local constructor — which is exactly the shape the defect had,
    /// two independent declarations — so the second half asserts no estimator is constructed outside
    /// the fragment at all.
    #[test]
    fn the_leaderboard_builds_the_same_estimators_the_run_will_fit() {
        // Every estimator this product can fit. A new algorithm added to one runner and not the
        // other is the defect this test exists to prevent, so the list is spelled out.
        const ESTIMATORS: &[&str] = &[
            "RandomForestRegressor(",
            "XGBRegressor(",
            "HistGradientBoostingRegressor(",
            "SVR(",
            "MLPRegressor(",
            "LinearRegression(",
            "PolynomialFeatures(",
            "SVC(",
            "KNeighborsClassifier(",
            "RandomForestClassifier(",
            "GaussianNB(",
            "LogisticRegression(",
        ];

        for name in ESTIMATORS {
            assert!(
                ML_BUILD_MODEL.contains(name),
                "{name} is not in the shared estimator definitions"
            );
            // Side one: neither runner body declares its own.
            assert!(
                !ML_RUNNER_BODY.contains(name),
                "the training runner constructs {name} itself instead of calling build_model - that \
                 is the second declaration the leaderboard used to drift from"
            );
            assert!(
                !ML_EVAL_RUNNER_BODY.contains(name),
                "the leaderboard runner constructs {name} itself instead of calling build_model"
            );
        }

        // Side two: both composed runners actually carry the shared definitions and call them.
        for (who, src) in [("training", ml_runner()), ("leaderboard", ml_eval_runner())] {
            assert!(src.contains(ML_BUILD_MODEL), "the {who} runner does not embed build_model");
        }
        // The CALLS, in each runner's own body. Asked of the composed source, this was answered
        // by the `def build_model(task, algo, p, seed)` line of the embedded definitions, so it
        // passed whether or not either runner called it. Each call also hands over the rows the
        // fit will read, which is what the support-vector row cap is worked out from.
        assert!(
            ML_RUNNER_BODY.matches("build_model(task, algo, p, seed, int(np.sum(fit_rows))").count() == 2,
            "the training runner must build its regression and its classification model from the run's own parameter map"
        );
        assert!(
            ML_EVAL_RUNNER_BODY.contains("build_model(task, algo, p if algo == params_for else {}, seed, n)"),
            "the leaderboard runner never calls build_model with the run's own parameter map"
        );

        // And the leaderboard reads a parameter map at all — without it every candidate is ranked
        // at its defaults however the run is configured.
        assert!(
            ML_EVAL_RUNNER_BODY.contains("p = header.get(\"params\")"),
            "the leaderboard runner ignores the hyperparameters the run will use"
        );
    }

    /// The behavioural half of SB-MLA-T27. `degree` is the divergence with the largest consequence:
    /// the leaderboard used to rank a cubic fit as a straight line, so a user comparing `linear`
    /// against anything else was reading the wrong row entirely.
    #[test]
    fn a_polynomial_degree_is_ranked_as_a_polynomial_not_as_a_line() {
        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        // y = x^2 over three wells. A straight line cannot fit it; a cubic-capable pipeline can.
        // Same data, same algorithm id, one parameter apart.
        let mut x = Vec::new();
        let mut y = Vec::new();
        let mut g = Vec::new();
        for well in 0..3 {
            for i in 0..40 {
                let xv = (well * 40 + i) as f32 * 0.05;
                x.push(xv);
                y.push(xv * xv);
                g.push(well as f32);
            }
        }
        let combos = vec![("linear".to_string(), vec![0usize])];
        let run = |params: serde_json::Map<String, serde_json::Value>| {
            // Scoped to "linear", the way the dialog scopes the settings it is showing.
            exec_ml_eval(
                &py, "regression", 1, y.len(), &x, &y, &g, &combos, false, 42, 3, &params,
                Some("linear"),
            )
            .expect("eval run failed")
        };

        let straight = run(Default::default());
        let mut cubic_params = serde_json::Map::new();
        cubic_params.insert("degree".into(), serde_json::json!(3));
        let cubic = run(cubic_params);

        let s = straight.rows[0].score.expect("straight score");
        let c = cubic.rows[0].score.expect("cubic score");
        assert!(
            c > s,
            "degree=3 scored {c} against a straight line's {s} - the leaderboard is still ranking \
             the same estimator for both, so the parameter never reached it"
        );
    }

    /// The other half of SB-MLA-T29, and the one that needs the optional package. A fixture where
    /// one well sits far from the other two is the case the leak flatters: pooled centring drags the
    /// outlier toward the middle before the model is asked to be blind to it.
    #[test]
    fn a_shifted_well_is_standardized_by_the_wells_that_trained_on_it() {
        let Some(py) = python_with_sklearn() else {
            eprintln!("skipping: no python+sklearn on this machine");
            return;
        };
        // Three wells on one line, y = 2x + 1, but well 2's feature range is a thousand-fold away.
        // The relationship is identical, so a correctly-standardized blind fold still recovers it;
        // what changes is which rows supplied the centring.
        let mut x = Vec::new();
        let mut y = Vec::new();
        let mut g = Vec::new();
        for well in 0..3 {
            let scale = if well == 2 { 1000.0f32 } else { 1.0 };
            for i in 0..40 {
                let xv = (i as f32 * 0.5 + 1.0) * scale;
                x.push(xv);
                y.push(2.0 * xv + 1.0);
                g.push(well as f32);
            }
        }
        let combos = vec![("linear".to_string(), vec![0usize])];
        let out = exec_ml_eval(&py, "regression", 1, y.len(), &x, &y, &g, &combos, true, 42, 3, &Default::default(), None)
            .expect("eval run failed");
        assert_eq!(out.cv, "blind-well GroupKFold");
        let row = &out.rows[0];
        assert!(row.error.is_none(), "linear errored: {:?}", row.error);

        // Every fold contributed an importance, which is only possible if importance is measured
        // per fold. A single refit over everything could contribute exactly one.
        assert_eq!(
            row.n_imp_folds, out.n_splits,
            "importance came from {} folds but the score came from {}",
            row.n_imp_folds, out.n_splits
        );
        assert_eq!(row.importances.len(), 1);
        assert_eq!(row.importances_std.len(), 1);
        assert!(
            row.importances[0].is_finite() && row.importances_std[0].is_finite(),
            "importance {:?} +/- {:?}",
            row.importances[0],
            row.importances_std[0]
        );
    }
}
