// First hour, picture 2: the Import LAS curve-set dialog on the empty project, sampling declared.
const EX = EXAMPLES;
const paths = ['SANDI-01', 'SANDI-02', 'SANDI-03'].map((w) => EX + w + '.las');
const ipc = await import('/src/ipc.ts');
const probes = await ipc.probeLasWellIdentities(paths);
const dlg = await import('/src/ui/importSetDialog.ts');
window.__fhChoice = undefined;
dlg.openImportSetDialog(paths, probes).then((c) => { window.__fhChoice = c; });
await sleep(1200);
ribbonTab('Data');
front('Processing');
const d = document.querySelector('.modal-dialog');
const ss = d.querySelectorAll('select');
const r1 = setVal(ss[0], 'Continuous regular'); await sleep(300);
const r2 = setVal(d.querySelector('input[type=number]'), '0.001');
const r3 = setVal(d.querySelectorAll('select')[1], 'metres');
await sleep(400);
if (document.activeElement) document.activeElement.blur();
return { r1, r2, r3, tabs: tabs(), status: status() };
