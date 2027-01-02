//! Formation codes: one number per formation name for the whole project.
//!
//! A model that predicts a log from depth and other logs uses depth for two things at once: how
//! compacted the rock is, and which formation a sample lies in. The second reading fails in a well
//! on an uplifted block, where a formation sits far shallower than in the wells the model was
//! fitted on. Measured on one field study, telling the model the formation directly took the
//! blind error of a density prediction from 0.066 to 0.060 g/cc, and a well whose deep formation
//! lies 1,700 ft shallow from 0.071 to 0.058.
//!
//! The `formation_code` module writes that as an ordinary CLASS curve, so a prediction takes it as
//! an input like any other curve, the log view draws it as blocks and a crossplot colours by it.
//! This file holds what makes the number mean the same thing in every well.

use crate::db;
use crate::modules::{log_in, log_out, opt, ModuleContext, ModuleOutputs, ModuleSpec};
use duckdb::Connection;
use std::collections::HashMap;

/// The module that writes the curve.
pub(crate) const MODULE: &str = "formation_code";
/// Name of the per-sample code array the runner hands that module (see `workflow.rs`). Prefixed
/// like `__ZONE_INDEX` so it cannot collide with a manifest parameter.
pub(crate) const CODE_ARG: &str = "__FORMATION_CODE";
/// Where the project's order is kept, in the `documents` table.
const DOC_TYPE: &str = "formation_order";
const DOC_NAME: &str = "codes";

/// The form a formation name is compared in: "Upper TAF", "upper taf " and "UPPER TAF" are one.
pub(crate) fn norm(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ").to_uppercase()
}

/// Formation names in one order for the project, shallow to deep, from each well's own sequence.
///
/// **A formation comes before another when it is the shallower of the two in most of the wells
/// that hold both.** Depth itself is not compared between wells: an average depth puts the deep
/// formation of an uplifted well among the shallow ones, which is the very error the code exists
/// to remove. Two names no well holds together have no such evidence, and only those are placed
/// by their average depth. Where the wells disagree in a circle (A over B, B over C, C over A),
/// the name with the least standing over it is taken next, so an order always comes out.
///
/// `wells` is one list per well of (top depth, name), in any order.
pub(crate) fn precedence_order(wells: &[Vec<(f64, String)>]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut depth_sum: Vec<f64> = Vec::new();
    let mut depth_n: Vec<f64> = Vec::new();
    let mut seqs: Vec<Vec<usize>> = Vec::new();
    for well in wells {
        let mut sorted: Vec<(f64, String)> = well.iter().map(|(d, n)| (*d, norm(n))).filter(|(_, n)| !n.is_empty()).collect();
        sorted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let mut seq = Vec::with_capacity(sorted.len());
        for (d, n) in sorted {
            let i = *at.entry(n.clone()).or_insert_with(|| {
                names.push(n.clone());
                depth_sum.push(0.0);
                depth_n.push(0.0);
                names.len() - 1
            });
            depth_sum[i] += d;
            depth_n[i] += 1.0;
            seq.push(i);
        }
        seqs.push(seq);
    }
    let k = names.len();
    // above[a][b]: the wells in which a lies shallower than b.
    let mut above = vec![vec![0i64; k]; k];
    for seq in &seqs {
        for (i, &a) in seq.iter().enumerate() {
            for &b in &seq[i + 1..] {
                if a != b {
                    above[a][b] += 1;
                }
            }
        }
    }
    let mean = |i: usize| depth_sum[i] / depth_n[i].max(1.0);
    let mut left: Vec<usize> = (0..k).collect();
    let mut order = Vec::with_capacity(k);
    while !left.is_empty() {
        // Names no remaining name lies mostly above.
        let mut free: Vec<usize> =
            left.iter().copied().filter(|&a| !left.iter().any(|&b| b != a && above[b][a] > above[a][b])).collect();
        if free.is_empty() {
            let weight = |a: usize| left.iter().filter(|&&b| b != a).map(|&b| above[b][a] - above[a][b]).sum::<i64>();
            let least = left.iter().copied().min_by(|&a, &b| weight(a).cmp(&weight(b)).then_with(|| names[a].cmp(&names[b]))).unwrap();
            free.push(least);
        }
        let pick = free
            .into_iter()
            .min_by(|&a, &b| mean(a).partial_cmp(&mean(b)).unwrap_or(std::cmp::Ordering::Equal).then_with(|| names[a].cmp(&names[b])))
            .unwrap();
        left.retain(|&x| x != pick);
        order.push(names[pick].clone());
    }
    order
}

/// Every well's zones as (top depth, name), one list per well.
fn project_zones(conn: &Connection) -> Result<Vec<Vec<(f64, String)>>, String> {
    let mut stmt = conn
        .prepare("SELECT cast(well_id AS VARCHAR), zone_name, cast(top_depth AS DOUBLE) FROM zones ORDER BY 1, 3")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, f64>(2)?)))
        .map_err(|e| e.to_string())?
        .collect::<duckdb::Result<Vec<_>>>()
        .map_err(|e| e.to_string())?;
    let mut wells: Vec<Vec<(f64, String)>> = Vec::new();
    let mut last = String::new();
    for (well, name, top) in rows {
        if wells.is_empty() || well != last {
            wells.push(Vec::new());
            last = well;
        }
        wells.last_mut().unwrap().push((top, name));
    }
    Ok(wells)
}

/// The project's stored order: the code of a formation is its place in this list. Empty when no
/// run has made one yet.
pub(crate) fn stored_order(conn: &Connection) -> Result<Vec<String>, String> {
    let docs = db::list_documents(conn, DOC_TYPE).map_err(|e| e.to_string())?;
    let Some(doc) = docs.into_iter().find(|d| d.name == DOC_NAME) else {
        return Ok(Vec::new());
    };
    let v: serde_json::Value = serde_json::from_str(&doc.json).map_err(|e| format!("the stored formation order cannot be read: {e}"))?;
    Ok(v.get("names")
        .and_then(|n| n.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default())
}

/// What a formation curve is declared as once the order has been rebuilt under it: still a class
/// curve, and its numbers may be the old order's until Formation Code runs on its well again.
const BEFORE_REBUILD: &str = "formation_code:before-rebuild";

/// Makes the stored order hold every formation the project's zones name, and returns it with the
/// names this call added.
///
/// **A code, once given, does not change.** The order is worked out from every well's zones the
/// first time, and stored. After that a name the list lacks is ADDED AT THE END, whatever depth it
/// lies at: working the order out again would move codes, and a curve written last month in another
/// well, or a model fitted on it, would then mean something else with nothing to say so. Names
/// added together are placed among themselves by the same rule. `rebuild` is the user's own
/// decision to start again from the zones as they are now; every FORMATION curve and every model
/// that read one has to be made again after it, and the module says so.
///
/// Writes only when something changed, and is called once per run under the write lock, never from
/// the per-well read.
pub(crate) fn ensure_order(conn: &Connection, rebuild: bool) -> Result<(Vec<String>, Vec<String>), String> {
    let wells = project_zones(conn)?;
    let current = precedence_order(&wells);
    let before = stored_order(conn)?;
    let mut order = if rebuild { Vec::new() } else { before.clone() };
    let added: Vec<String> = current.into_iter().filter(|n| !order.contains(n)).collect();
    if !added.is_empty() || (rebuild && order.is_empty()) {
        order.extend(added.iter().cloned());
        let json = serde_json::json!({ "version": 1, "names": order }).to_string();
        db::save_document(conn, DOC_TYPE, DOC_NAME, &json).map_err(|e| e.to_string())?;
    }
    // A rebuild that moved a code leaves every curve written so far holding the old numbers.
    // They are marked here, where the codes change, and a well's next run declares its curve
    // afresh - so the mark needs no clock and covers a curve a workflow wrote as well as one a
    // single run wrote. A rebuild that only added names at the end moved nothing and marks none.
    if rebuild && !order.starts_with(&before) {
        conn.execute("UPDATE curve_class SET source = ?1 WHERE source = ?2", duckdb::params![BEFORE_REBUILD, MODULE]).map_err(|e| e.to_string())?;
    }
    Ok((order, added))
}

/// The code of each depth: the place in `order` of the zone the depth lies in.
///
/// A depth in no zone (above the first top, below the last base) has NO code, and so does a depth
/// in a zone whose name the order lacks: "no formation known" is not formation 0.
pub(crate) fn codes_for(order: &[String], zones: &[db::ZoneEntry], depth: &[f32]) -> Vec<f64> {
    let code: Vec<Option<f64>> = zones.iter().map(|z| order.iter().position(|n| *n == norm(&z.zone_name)).map(|i| i as f64)).collect();
    depth
        .iter()
        .map(|d| {
            zones
                .iter()
                .zip(&code)
                .find(|(z, _)| *d >= z.top_depth && *d < z.bottom_depth)
                .and_then(|(_, c)| *c)
                .unwrap_or(f64::NAN)
        })
        .collect()
}

/// The names of a class curve's numbers, for a curve that has any.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ClassLabels {
    /// `labels[i]` is the name of class `i`.
    pub labels: Vec<String>,
    /// The order was rebuilt after the curve was written, so its numbers may not be the ones
    /// these names go with. The names are still given; the reader says so.
    pub stale: bool,
}

/// The formation names of a curve written by Formation Code; `None` for every other curve.
///
/// **A formation curve is known by what wrote it, not by its name.** The run declares each class
/// curve it writes with the module that made it (`curve_class.source`), under the name actually
/// written, so a prefixed or renamed FORMATION is still one, and a curve somebody else happened
/// to call FORMATION is not. A facies curve, a flag and a predicted class have no names here: a
/// number labelled with the wrong list is worse than a number.
///
/// Each name is spelled as the zones most often spell it. The order is kept in one compared form
/// ("UPPER TAF"), which is not how anyone wrote the top.
///
/// `stale` is the one way these names can be wrong for a curve: the order was rebuilt under it
/// (`ensure_order` marks it) and Formation Code has not run on its well since.
pub(crate) fn class_labels(conn: &Connection, well_id: &str, curve_name: &str) -> Result<Option<ClassLabels>, String> {
    let source: Option<String> = conn
        .prepare("SELECT source FROM curve_class WHERE well_id = ?1 AND upper(curve_name) = upper(?2)")
        .and_then(|mut stmt| stmt.query_map(duckdb::params![well_id, curve_name.trim()], |r| r.get::<_, Option<String>>(0))?.next().transpose())
        .map_err(|e| e.to_string())?
        .flatten();
    let stale = match source.as_deref() {
        Some(MODULE) => false,
        Some(BEFORE_REBUILD) => true,
        _ => return Ok(None),
    };
    let order = stored_order(conn)?;
    if order.is_empty() {
        return Ok(None);
    }
    let mut spelled: HashMap<String, String> = HashMap::new();
    {
        let mut stmt = conn
            .prepare("SELECT zone_name FROM zones GROUP BY zone_name ORDER BY count(*) DESC, zone_name")
            .map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?;
        for name in rows {
            let name = name.map_err(|e| e.to_string())?;
            spelled.entry(norm(&name)).or_insert_with(|| name.trim().to_string());
        }
    }
    Ok(Some(ClassLabels { labels: order.iter().map(|n| spelled.get(n).cloned().unwrap_or_else(|| n.clone())).collect(), stale }))
}

pub(crate) fn formation_code_spec() -> ModuleSpec {
    ModuleSpec {
        name: MODULE.into(),
        title: "Formation Code".into(),
        category: "Prep".into(),
        doc: "Writes FORMATION, a class curve: at each depth, the number of the formation the depth \
              lies in, taken from the well's zones. The numbers follow one order for the whole \
              project, shallow to deep, so a formation has the same number in every well whatever \
              depth it lies at there. The order is read from the wells' own sequences: a formation \
              comes before another when it is the shallower of the two in most of the wells that \
              hold both. \
              Use it as an input curve of a prediction, so the model is told which formation a \
              sample is in and does not have to guess it from depth; as a class track in the log \
              view; or to colour a crossplot. \
              A number, once given, stays: a formation that appears later is added after the last \
              one. Choose REBUILD to order every formation again from the zones as they are now, \
              then run this on every well again and refit any model that read FORMATION, because \
              the numbers may have moved. \
              A depth in no zone gets no value. Build zones first (Zones pane, From Tops)."
            .into(),
        args: vec![
            opt("OPT_ORDER", "Formation order (KEEP the stored numbers, or REBUILD them from the zones)", "KEEP", &["KEEP", "REBUILD"]),
            log_in("REF", "A curve of the log set to write on", "", "GR", true),
            log_out("FORMATION", "Formation number (one order for the project, shallow to deep)", ""),
        ],
    }
}

/// The module: the runner's per-sample codes, written as the class curve. The work is in the
/// runner because a module has no database handle (`workflow.rs`, beside the zone ordinal).
pub(crate) fn formation_code(ctx: &ModuleContext) -> Result<ModuleOutputs, String> {
    let out: Vec<f32> = (0..ctx.n)
        .map(|i| {
            let v = ctx.p(CODE_ARG, i);
            if v.is_finite() {
                v as f32
            } else {
                f32::NAN
            }
        })
        .collect();
    if out.iter().all(|v| !v.is_finite()) {
        return Err("no depth of this well lies in a zone, so there is no formation to write - a formation is a zone, and this well has none over its logs. Build its zones from its tops (Zones pane, From Tops) and run Formation Code again".into());
    }
    Ok(HashMap::from([("FORMATION".to_string(), out)]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn well(tops: &[(f64, &str)]) -> Vec<(f64, String)> {
        tops.iter().map(|(d, n)| (*d, n.to_string())).collect()
    }

    /// The order comes from each well's own sequence, so a formation keeps its place in a well
    /// where it lies far shallower than anywhere else.
    ///
    /// Pinned from both sides. The uplifted well holds its deepest formation at 50 and 80, above
    /// every depth of the shallow formation in the other wells: ordered by average depth, which is
    /// the obvious shorter rule, the deep formation would come FIRST. And two names no well holds
    /// together have no sequence to read, so there average depth is what places them.
    #[test]
    fn a_formation_is_ordered_by_the_wells_own_sequences_and_not_by_its_depth() {
        let wells = vec![
            well(&[(1000.0, "Shallow"), (2000.0, "Middle"), (3000.0, "Deep")]),
            well(&[(1100.0, "shallow "), (2100.0, "Middle"), (3100.0, "DEEP")]),
            // The uplifted well: no shallow formation at all, the other two near surface.
            well(&[(50.0, "Middle"), (80.0, "Deep")]),
        ];
        assert_eq!(precedence_order(&wells), vec!["SHALLOW", "MIDDLE", "DEEP"], "names are one whatever their case and spacing");
        // One more uplifted well, and by AVERAGE depth the middle formation now lies above the
        // shallow one (1042.5 against 1050). The wells' own sequences still say otherwise.
        let with_more_uplift = [wells.clone(), vec![well(&[(20.0, "Middle"), (40.0, "Deep")])]].concat();
        let mean_middle = (2000.0_f64 + 2100.0 + 50.0 + 20.0) / 4.0;
        let mean_shallow = (1000.0_f64 + 1100.0) / 2.0;
        assert!(mean_middle < mean_shallow, "the fixture must be one that average depth gets wrong");
        assert_eq!(precedence_order(&with_more_uplift), vec!["SHALLOW", "MIDDLE", "DEEP"], "the order does not move with uplift");

        // Never seen together: only then does depth decide.
        let apart = vec![well(&[(500.0, "A"), (900.0, "C")]), well(&[(700.0, "B")])];
        assert_eq!(precedence_order(&apart), vec!["A", "B", "C"]);
        // A circle of disagreement still gives an order, and the same one each time.
        let circle = vec![well(&[(1.0, "A"), (2.0, "B")]), well(&[(1.0, "B"), (2.0, "C")]), well(&[(1.0, "C"), (2.0, "A")])];
        assert_eq!(precedence_order(&circle).len(), 3);
        assert_eq!(precedence_order(&circle), precedence_order(&circle));
    }

    fn project(zones: &[(&str, &str, f32, f32)]) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        for (well, name, top, base) in zones {
            conn.execute(
                "INSERT INTO zones (well_id, zone_name, top_depth, bottom_depth, depth_datum) VALUES (?1, ?2, ?3, ?4, 'MD')",
                duckdb::params![well, name, top, base],
            )
            .unwrap();
        }
        conn
    }

    const W1: &str = "00000000-0000-0000-0000-000000000001";
    const W2: &str = "00000000-0000-0000-0000-000000000002";

    /// A code, once given, does not change; a rebuild is the only thing that moves one.
    ///
    /// Pinned from both sides. A new well brings a formation that lies BETWEEN two the list
    /// already holds. Worked out afresh it would take the middle code and push the deeper one up by
    /// one, which silently re-labels every curve already written; so it is added at the end. And
    /// the rebuild must really put it in the middle, or "keep" and "rebuild" would be one thing.
    #[test]
    fn a_formation_code_once_given_does_not_change_until_the_order_is_rebuilt() {
        let conn = project(&[(W1, "Sand", 100.0, 200.0), (W1, "Basement", 200.0, 300.0)]);
        let (order, added) = ensure_order(&conn, false).unwrap();
        assert_eq!(order, vec!["SAND", "BASEMENT"]);
        assert_eq!(added, order, "the first run orders every name");
        assert_eq!(ensure_order(&conn, false).unwrap().1, Vec::<String>::new(), "nothing new, nothing added");

        for (name, top, base) in [("Sand", 500.0, 600.0), ("Shale", 600.0, 700.0), ("Basement", 700.0, 800.0)] {
            conn.execute("INSERT INTO zones (well_id, zone_name, top_depth, bottom_depth, depth_datum) VALUES (?1, ?2, ?3, ?4, 'MD')", duckdb::params![W2, name, top, base]).unwrap();
        }
        let (kept, added) = ensure_order(&conn, false).unwrap();
        assert_eq!(kept, vec!["SAND", "BASEMENT", "SHALE"], "Basement keeps code 1; the new name goes last");
        assert_eq!(added, vec!["SHALE"]);
        assert_eq!(stored_order(&conn).unwrap(), kept, "and that is what the project keeps");

        let (rebuilt, _) = ensure_order(&conn, true).unwrap();
        assert_eq!(rebuilt, vec!["SAND", "SHALE", "BASEMENT"], "a rebuild reads the sequence again");
        assert_eq!(stored_order(&conn).unwrap(), rebuilt);
    }

    /// A formation curve's numbers are named, a renamed copy of it too, and no other class curve is.
    ///
    /// Pinned from both sides. The names go to a curve by what wrote it: FACIES is a class curve
    /// as well and must get none, or a facies 1 would be read as the second formation. And the
    /// names must say when they may not fit: after a rebuild that moved a code, a curve no run
    /// has rewritten still holds the old numbers, and is marked until a run declares it again.
    #[test]
    fn a_formation_curve_is_named_by_what_wrote_it_and_says_when_the_order_was_rebuilt_since() {
        let conn = project(&[(W1, "Upper Sand", 100.0, 200.0), (W1, "Basement", 200.0, 300.0), (W2, "UPPER SAND", 50.0, 90.0), (W2, "Upper  sand ", 90.0, 95.0), ("00000000-0000-0000-0000-000000000003", "Upper Sand", 10.0, 20.0)]);
        ensure_order(&conn, false).unwrap();
        db::declare_class_curves(&conn, W1, &["FORMATION".to_string(), "T_FORMATION".to_string()], MODULE).unwrap();
        db::declare_class_curves(&conn, W1, &["FACIES".to_string()], "electrofacies").unwrap();

        let named = class_labels(&conn, W1, "formation").unwrap().expect("a curve Formation Code wrote");
        assert_eq!(named.labels, vec!["Upper Sand", "Basement"], "spelled as the zones most often spell it (two of four), in the order of the numbers");
        assert!(!named.stale);
        assert_eq!(class_labels(&conn, W1, "T_FORMATION").unwrap().map(|l| l.labels), Some(named.labels.clone()), "a prefixed copy is still a formation curve");
        assert_eq!(class_labels(&conn, W1, "FACIES").unwrap(), None, "another class curve has no formation names");
        assert_eq!(class_labels(&conn, W2, "FORMATION").unwrap(), None, "a curve no run declared on this well");

        // A rebuild that moves no code marks nothing; one that moves a code marks every formation
        // curve written so far, and only those; a well's next run declares its curve afresh.
        ensure_order(&conn, true).unwrap();
        assert!(!class_labels(&conn, W1, "FORMATION").unwrap().unwrap().stale, "rebuilt to the same order: every number means what it did");
        conn.execute("UPDATE zones SET top_depth = 400.0, bottom_depth = 500.0 WHERE zone_name ILIKE 'upper%sand%'", []).unwrap();
        let (rebuilt, _) = ensure_order(&conn, true).unwrap();
        assert_eq!(rebuilt, vec!["BASEMENT", "UPPER SAND"], "the fixture's order really moved");
        let old = class_labels(&conn, W1, "FORMATION").unwrap().unwrap();
        assert!(old.stale, "rebuilt under the curve: its numbers are the old order's");
        assert_eq!(old.labels, vec!["Basement", "Upper Sand"], "the names are the new order's, which is why the mark is needed");
        assert_eq!(class_labels(&conn, W1, "FACIES").unwrap(), None, "a rebuild touches no other class curve");
        assert!(db::class_curves_for_well(&conn, W1).unwrap().contains("FORMATION"), "a marked curve is still a class curve");
        db::declare_class_curves(&conn, W1, &["FORMATION".to_string()], MODULE).unwrap();
        assert!(!class_labels(&conn, W1, "FORMATION").unwrap().unwrap().stale, "run again after the rebuild");
        assert!(class_labels(&conn, W1, "T_FORMATION").unwrap().unwrap().stale, "the copy that run did not write stays marked");
    }

    /// A depth in no zone, or in a zone the order does not hold, has no code: never code 0.
    #[test]
    fn a_depth_in_no_formation_has_no_code_and_is_never_the_first_formation() {
        let conn = project(&[(W1, "Sand", 100.0, 200.0), (W1, "Basement", 200.0, 300.0), (W1, "Unlisted", 300.0, 400.0)]);
        let zones = db::list_zones(&conn, W1).unwrap();
        let order = vec!["SAND".to_string(), "BASEMENT".to_string()];
        let codes = codes_for(&order, &zones, &[50.0, 100.0, 199.9, 200.0, 299.0, 350.0, 450.0]);
        assert!(codes[0].is_nan(), "above the first top");
        assert_eq!(&codes[1..5], &[0.0, 0.0, 1.0, 1.0], "a top belongs to the zone it starts");
        assert!(codes[5].is_nan(), "a zone the order does not hold");
        assert!(codes[6].is_nan(), "below the last base");
    }
}
