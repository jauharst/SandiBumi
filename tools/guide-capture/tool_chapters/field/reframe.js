// tool_reframe on the field wells: a STEP resample of GR, RHOB and NPHI of the delivered set
// LQC on every well, checked (and, with COMMIT true, written to the log set REFRAMED).
// Run after open.js has opened Reframe.
const root = paneOf('Reframe');
const lab = (e) => (e.closest('label')?.textContent || e.previousElementSibling?.textContent || (e.id && document.querySelector('label[for="' + e.id + '"]')?.textContent) || '').trim().replace(/\s+/g, ' ');
const sel = (label, nth = 0) => [...root.querySelectorAll('select')].filter((s) => lab(s).startsWith(label))[nth];
const inp = (label) => [...root.querySelectorAll('input:not([type=checkbox])')].find((i) => lab(i).startsWith(label));
const did = {};
byText('.seg-opt, button', 'All', root).click(); await sleep(400);
did.from = setVal(sel('Resample from'), 'delivery'); if (did.from !== 'ok') did.from = setVal(sel('Resample from'), 'A delivery set');
await sleep(900);
did.set = setVal(sel('Set'), 'LQC'); await sleep(600);
did.onto = setVal(sel('Onto'), 'step'); await sleep(400);
did.step = setVal(inp('Sampling'), String(STEP));
did.name = setVal(inp('Selection name'), 'PRIMARY INPUTS');
did.members = setVal(inp('Selected members'), 'GR, RHOB, NPHI');
await sleep(300);
byText('button', 'Save selection', root).click(); await sleep(1500);
const cs = sel('Curve selection'); did.pick = cs ? setVal(cs, 'PRIMARY INPUTS') : 'no select'; await sleep(600);
byText('button', 'Check sampling', root).click();
let verdict = '';
for (let i = 0; i < 120; i++) { await sleep(1000); verdict = root.innerText; if (/Nothing has been written|refus|cannot|Pick a named/i.test(verdict)) break; }
await sleep(800);
const out = { did, options: [...(sel('Resample from')?.options || [])].map((o) => o.value), verdict: root.innerText.split('\n').map((x) => x.trim()).filter((x) => /→|->|rows|Nothing has been written|refus|step|ft\b/i.test(x) && x.length < 240).slice(-16) };
if (typeof COMMIT !== 'undefined' && COMMIT) {
  byText('button', 'Reframe', root).click(); await sleep(1500);
  const d = document.querySelector('.modal-dialog');
  if (d) { const ctl = (text) => { const l = [...d.querySelectorAll('label')].find((x) => x.textContent.trim().startsWith(text)); return l ? ((l.htmlFor && document.getElementById(l.htmlFor)) || l.querySelector('input, textarea, select') || l.parentElement.querySelector('input, textarea, select')) : null; };
    if (ctl('Session operator')) setVal(ctl('Session operator'), 'guide'); if (ctl('Run source')) setVal(ctl('Run source'), 'Guide example: the delivered GR, RHOB and NPHI on a 2 ft frame');
    await sleep(300); const go = [...d.querySelectorAll('button')].find((b) => /reframe|run|write|continue/i.test(b.textContent) && !/cancel/i.test(b.textContent)); out.custody = go ? go.textContent.trim() : d.innerText.slice(0, 200); if (go) go.click(); }
  let t = ''; for (let i = 0; i < 240; i++) { await sleep(1000); t = root.innerText; if (/well\(s\) written|failed|refus/i.test(t)) break; }
  out.result = (t.match(/[^\n]*well\(s\) written[^\n]*/) || t.match(/[^\n]*(failed|refus)[^\n]*/) || [''])[0].slice(0, 300);
}
return out;
