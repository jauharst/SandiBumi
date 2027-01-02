// First hour: press Import in the dialog, run the import the ribbon would run, then the tops file.
const EX = EXAMPLES;
const paths = ['SANDI-01', 'SANDI-02', 'SANDI-03'].map((w) => EX + w + '.las');
byText('.modal-dialog button', 'Import').click();
for (let i = 0; i < 20 && window.__fhChoice === undefined; i++) await sleep(200);
const choice = window.__fhChoice;
if (!choice) return { err: 'no choice from the dialog' };
const ipc = await import('/src/ipc.ts');
const res = await ipc.importLasFiles(paths, choice);
const tops = await ipc.importTopsCsv(null, EX + 'tops_multiwell.csv');
return { choice, las: res.map((r) => ({ well: r.well_name, rows: r.rows ?? r.n_rows, warnings: (r.warnings || []).length, firstWarnings: (r.warnings || []).slice(0, 6) })), tops };
