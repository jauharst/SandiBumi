// tool_field_map: the three example wells located from well_locations.csv.
closeTab('Vega'); await sleep(500);
const EX = EXAMPLES;
const has = (await inv('run_query', { sql: "select count(*) from wells where x is not null or easting is not null", limit: 5 }).catch((e) => ({ rows: [[String(e)]] }))).rows[0][0];
let imp = null;
try { imp = await inv('import_well_locations', { defaultWellId: null, defaultZone: null, path: EX + 'well_locations.csv' }); } catch (e) { imp = String(e); }
front('SANDI-01'); ribbonTab('Petrophysics');
if (!tabEl('Field Map')) { document.querySelector('#map-btn').click(); await sleep(3500); }
const root = paneOf('Field Map');
const fit = byText('button', 'Fit', root); if (fit) fit.click();
await sleep(1200);
return { has, imp: JSON.stringify(imp).replace(/[A-Z]:\\\\[^"]*/g, '<path>').slice(0, 400), text: root.innerText.slice(0, 300), tabs: tabs(), status: status() };
