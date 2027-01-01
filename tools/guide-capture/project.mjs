// Builds the guide's example project in the sandbox: the three SANDI wells, the tops the chapters
// quote, the field's core file and SANDI-01's own RCAL delivery, and the neutron log's matrix
// basis as the example LAS states it. Each step is skipped where its data is already there.
// usage: GUIDE_SANDBOX=<folder> SB_CDP_PORT=<port> node project.mjs
import path from "node:path";
import { connect, EXAMPLES, sandboxOnly } from "./cdp.mjs";
const sb = await connect();
await sandboxOnly(sb);
const ex = (name) => path.join(EXAMPLES, name);

// 1. the three wells
if ((await sb.sql("select count(*) n from wells"))[0].n === "0") {
  const r = await sb.inv("import_las_files", {
    paths: ["SANDI-01", "SANDI-02", "SANDI-03"].map((w) => ex(`${w}.las`)), setName: "RAW", attach: true, fileDepthUnit: null, channelNulls: null, nullRules: null,
    nonMonotonicIndex: null, duplicateDepthPolicy: null, msPerFtMeanings: null, undeclaredDrhoUnit: null,
    confirmedWellNames: null, samplingStyle: "CONTINUOUS_REGULAR", samplingStyleVerifyTolerance: { value: 0.001, unit: "M" },
    undeclaredSentinelDecision: null,
  });
  console.log("wells imported:", r.length);
}
const wells = await sb.sql("select well_id, well_name from wells order by well_name");

// 2. the tops the chapters quote (first-hour, tops and zones chapters). The other two wells carry
//    the depths the tops chapter's autocorrelation proposed.
const TOPS = { "SANDI-01": [1512.0, 1528.0, 1544.0], "SANDI-02": [1522.0, 1537.9, 1554.0], "SANDI-03": [1507.0, 1522.9, 1539.1] };
const NAMES = ["MENTARI", "LESTARI", "PURNAMA"];
for (const w of wells) {
  for (const t of await sb.inv("list_tops", { wellId: w.well_id })) if (!NAMES.includes(t.top_name ?? t.name)) await sb.inv("delete_top", { wellId: w.well_id, topName: t.top_name ?? t.name });
  for (let i = 0; i < 3; i++) await sb.inv("upsert_top", { wellId: w.well_id, topName: NAMES[i], depth: TOPS[w.well_name][i], color: null });
}

// 3. core: the field's file first, then SANDI-01's own delivery, which becomes that well's active
//    set. The chapters' plug counts (15 on SANDI-01, 35 in all) are this state.
if ((await sb.sql("select count(*) n from core_data"))[0].n === "0") {
  const w1 = wells.find((w) => w.well_name === "SANDI-01").well_id;
  for (const [file, fallback] of [["core_rcal_multiwell.csv", null], ["core_rcal_SANDI-01.csv", w1]]) {
    const p = await sb.inv("probe_core_table", { path: ex(file) });
    const mapping = { well: p.well, depth: p.depth, cpor: p.cpor, cperm: p.cperm, cgd: p.cgd, csw: p.csw, extras: [] };
    const r = await sb.inv("import_core_table", { path: ex(file), mapping, depthUnit: p.depth_unit_guess, fallbackWellId: fallback, extrasDataset: null, setName: null, depthDatum: "MD" });
    console.log(file, "plugs:", r.rows_imported);
  }
}

// 4. the neutron log's matrix basis, as the example LAS states it in its curve description
for (const r of await sb.sql("select m.curve_id, w.well_name from curve_meta m join wells w using (well_id) where upper(m.mnemonic) = 'NPHI' and m.neutron_basis is null")) {
  await sb.inv("set_curve_neutron_basis", { curveId: r.curve_id, basis: "LIMESTONE", source: "LAS curve description: Neutron porosity (limestone)" });
  console.log("neutron basis declared:", r.well_name);
}
console.log(JSON.stringify(await sb.sql("select (select count(*) from wells) wells, (select count(*) from tops) tops, (select count(*) from core_data) plugs, (select count(*) from curve_meta where neutron_basis is not null) basis")));
sb.close();
