// tool_ml on the field wells: a regression of TARGET on INPUTS, read from the log set INPUT_SET,
// with BLIND per cent of the data held back as whole wells (seed SEED), written as OUT into the
// log set GUIDE. Run after open.js has opened Machine Learning.
const root = paneOf('Machine Learning');
const lab = (e) => (e.closest('label')?.textContent || e.previousElementSibling?.textContent || (e.id && document.querySelector('label[for="' + e.id + '"]')?.textContent) || '').trim().replace(/\s+/g, ' ');
const sels = () => [...root.querySelectorAll('select')];
const sel = (start, nth = 0) => sels().filter((s) => lab(s).startsWith(start))[nth];
const inp = (start, nth = 0) => [...root.querySelectorAll('input:not([type=checkbox])')].filter((x) => lab(x).startsWith(start))[nth];
const section = async (name) => { byText('.ml-sections button', name, root).click(); await sleep(500); };
const pick = (s, name) => { const o = [...s.options].find((x) => x.value === name || x.textContent.trim().split(/\s/)[0] === name); if (!o) return 'no option ' + name; s.value = o.value; s.dispatchEvent(new Event('change', { bubbles: true })); return 'ok'; };
const did = {};
await section('Input');
did.set = pick(sel('Input log set'), INPUT_SET); await sleep(1200);
// as many input slots as INPUTS, each set by name
for (let i = 0; i < 12 && root.querySelectorAll('.ml-slot').length > INPUTS.length; i++) { [...root.querySelectorAll('.ml-slot .ml-slot-del')].pop().click(); await sleep(200); }
for (let i = 0; i < 12 && root.querySelectorAll('.ml-slot').length < INPUTS.length; i++) { byText('button', '+ input log', root).click(); await sleep(200); }
did.inputs = [];
for (let i = 0; i < INPUTS.length; i++) { did.inputs.push(pick(root.querySelectorAll('.ml-slot select')[i], INPUTS[i])); await sleep(250); }
byText('.seg-opt, button', 'All', root).click(); await sleep(300);
await section('Model');
const algo = sels().find((s) => [...s.options].some((o) => /Random Forest/.test(o.textContent)));
did.algo = pick(algo, ALGO); await sleep(600);
did.target = pick(sel('Target curve'), TARGET); await sleep(400);
const hold = [...root.querySelectorAll('input[type=checkbox]')].find((c) => /Hold wells back/.test(c.closest('label')?.textContent || c.parentElement.textContent));
if (hold && !hold.checked) { hold.click(); await sleep(400); }
did.blindPct = setVal(inp('% of samples held blind'), String(BLIND));
byText('.seg-opt, button', 'Whole wells', root).click(); await sleep(200);
did.seed = setVal(inp('seed'), String(SEED)); await sleep(400);
did.split = root.querySelector('.ml-split-echo')?.innerText.replace(/\s+/g, ' ').slice(0, 300);
did.outSet = setVal(inp('Output log set'), 'GUIDE');
did.out = setVal(inp('Output curve'), OUT);
await sleep(300);
byText('button', 'Run Model', root).click();
// the custody dialog opens after the run's own checks, which can take several seconds
let d = null;
for (let i = 0; i < 120 && !d; i++) { await sleep(500); d = document.querySelector('#modal-root .modal-dialog'); }
if (d) {
  const ctl = (text) => { const l = [...d.querySelectorAll('label')].find((x) => x.textContent.trim().startsWith(text)); return l ? ((l.htmlFor && document.getElementById(l.htmlFor)) || l.querySelector('input, textarea, select') || l.parentElement.querySelector('input, textarea, select')) : null; };
  if (ctl('Session operator')) setVal(ctl('Session operator'), 'guide');
  if (ctl('Run source')) setVal(ctl('Run source'), SOURCE);
  await sleep(300);
  const go = [...d.querySelectorAll('button')].find((b) => /^Run/.test(b.textContent.trim()));
  did.custody = go ? go.textContent.trim() : d.innerText.slice(0, 200);
  if (go) go.click();
}
let txt = '';
for (let i = 0; i < 900; i++) { await sleep(1000); await 0; const r = root.querySelector('.ml-section:not([hidden]) , .ml-section-host'); txt = root.innerText; if (/R²|R2|Failed|refus|not written|cannot/i.test(txt) && !/Running|Fitting/i.test(txt.slice(-400)) && !document.querySelector('#modal-root .modal-dialog')) { if (i > 3) break; } }
await sleep(2500);
await section('Results');
did.results = root.innerText.split('\n').map((x) => x.trim()).filter((x) => x.length > 3 && x.length < 420 && /R²|RMSE|blind|held|fitted|agree|travel|opinion|varies|smooth|rows|samples|well\(s\)|Failed|refus|mean error|bias/i.test(x)).slice(0, 40);
did.status = status();
return did;
