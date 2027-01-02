// tool_equation_editor on the field wells: the GR_INDEX equation, saved, run on the selected
// well, then on all wells, reading the imported log set INPUT_SET. Run after open.js has opened the Inspector.
const root = paneOf('Inspector');
{ const t = [...root.querySelectorAll('button, [role=tab]')].find((e) => e.textContent.trim() === 'Equation Editor'); if (t) t.click(); await sleep(900); }
const set = (id, v) => setVal(root.querySelector('#' + id), v);
set('eq-name', 'GR_INDEX'); set('eq-description', "Linear gamma-ray index from the well's own extremes");
set('eq-inputs', 'GR'); set('eq-output', 'IGR'); set('eq-units', 'V/V');
if (root.querySelector('#eq-language').value !== 'python') setVal(root.querySelector('#eq-language'), 'Python');
await sleep(1500); // changing the language rebuilds the script editor
const cm = root.querySelector('.cm-content');
cm.focus();
document.execCommand('selectAll', false, null);
document.execCommand('insertText', false, 'igr = np.clip((gr - np.nanmin(gr)) / (np.nanmax(gr) - np.nanmin(gr)), 0, 1)');
await sleep(400);
const result = () => [...root.querySelectorAll('[class*=result], [class*=status], .eq-output-line')].map((e) => e.textContent.trim()).filter(Boolean).join(' | ').slice(0, 260);
const custody = async () => {
  const d = document.querySelector('.modal-dialog'); if (!d) return 'no dialog: ' + result();
  const ctl = (text) => { const l = [...d.querySelectorAll('label')].find((x) => x.textContent.trim().startsWith(text)); return l ? ((l.htmlFor && document.getElementById(l.htmlFor)) || l.querySelector('input, textarea, select') || l.parentElement.querySelector('input, textarea, select')) : null; };
  if (ctl('Session operator')) setVal(ctl('Session operator'), 'guide');
  if (ctl('Run source')) setVal(ctl('Run source'), "Guide example: gamma-ray index from the well's own extremes");
  await sleep(300);
  const go = byText('.modal-dialog button', 'Run equation'); if (!go) return 'no run button: ' + d.innerText.slice(0, 200);
  go.click();
  let t = ''; for (let i = 0; i < 80; i++) { await sleep(500); t = result(); if (/succeeded|fail|Error/i.test(t)) break; }
  return t;
};
// The input log set is named, as in every chapter on the field wells: the equation then reads
// that set's own copy of GR and writes on that set's depths.
const setSel = [...root.querySelectorAll('select')].find((x) => [...x.options].some((o) => /current values/i.test(o.textContent)));
const seen = { lang: root.querySelector('#eq-language').value, script: cm.innerText.trim(), sets: [...(setSel?.options || [])].map((o) => o.textContent.trim()).slice(0, 8) };
seen.inputSet = setSel ? setVal(setSel, INPUT_SET) : 'no picker';
await sleep(300);
byText('button', 'Save', root).click(); await sleep(2000); seen.save = status();
const all = root.querySelector('#eq-all-wells'); if (all && all.checked) all.click();
byText('button', 'Run', root).click(); await sleep(1500);
seen.one = await custody();
if (all && !all.checked) all.click();
await sleep(300);
byText('button', 'Run', root).click(); await sleep(1500);
seen.all = await custody();
await sleep(1500);
front('Processing');
seen.status = status();
return seen;
