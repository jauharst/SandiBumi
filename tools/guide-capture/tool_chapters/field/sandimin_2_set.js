// tool_sandimin, step 2: the saved parameter set of well A's Upper TAF, input set LQC, the zone,
// and the two run options. Step 3 types the output set and runs.
const root = paneOf('SandiMin'); if (!root) return 'no pane';
const selBy = (label) => [...root.querySelectorAll('select')].find((s) => ((s.closest('label')?.textContent || s.previousElementSibling?.textContent || '').trim()).startsWith(label));
const did = {};
did.set = setVal(selBy('Parameter set'), 'A - Upper TAF'); await sleep(1200);
did.input = setVal(selBy('Input log set'), 'LQC'); await sleep(600);
did.zone = setVal(selBy('Zone'), 'Upper TAF'); await sleep(600);
for (const name of ['Reconstruction QC', 'Normalised volumes']) { const c = [...root.querySelectorAll('input[type=checkbox]')].find((x) => (x.closest('label')?.textContent || '').trim().startsWith(name)); did[name] = c ? (c.checked ? 'was on' : (c.click(), 'ticked')) : 'no box'; }
const outs = [...root.querySelectorAll('input')].filter((i) => i.type !== 'checkbox' && /output/i.test((i.closest('label')?.textContent || i.previousElementSibling?.textContent || i.parentElement?.textContent || '').slice(0, 60)));
did.outs = outs.map((i) => (i.closest('label')?.textContent || i.parentElement?.textContent || '').trim().slice(0, 30) + '=' + i.value);
const pill = [...root.querySelectorAll('.seg-opt, button')].find((b) => b.textContent.trim() === 'Selection'); if (pill) pill.click(); await sleep(400);
did.labels = [...root.querySelectorAll('.sm-run-grid label, .sm-run-grid .field-label')].map((l) => l.textContent.trim().slice(0, 40));
return did;
