// tool_crossplot: NPHI-RHOB coloured by GR, matrix points and parameter pickers on.
for (const t of tabs()) if (!/^(Wells|Tops|Processing|Performance)$/.test(t) && !/ — .*Layout$/.test(t)) { closeTab(t); await sleep(250); }
front(WELL + ' —'); ribbonTab('Plot');
if (!tabEl('Crossplot')) { document.querySelector('#crossplot-btn').click(); await sleep(3500); }
const root = paneOf('Crossplot');
const sels = [...root.querySelectorAll('select')];
const info = sels.map((s) => (s.previousElementSibling?.textContent || s.closest('label')?.textContent || '').trim().slice(0, 12) + '=' + s.value);
const lab = (text) => { const l = [...root.querySelectorAll('label, .field-label, span')].find((e) => e.textContent.trim() === text); return l ? (l.querySelector('select') || l.parentElement.querySelector('select') || l.nextElementSibling) : null; };
const did = {};
for (const [k, v] of [['X', 'NPHI'], ['Y', 'RHOB'], ['Color', 'GR']]) { const el = lab(k); did[k] = el && el.tagName === 'SELECT' ? setVal(el, v) : 'no select'; await sleep(900); }
[...root.querySelectorAll('button')].find((b) => /Properties/.test(b.textContent)).click();
await sleep(900);
const d = document.querySelector('.modal-dialog');
const labels = [...d.querySelectorAll('label')].map((l) => l.textContent.trim().slice(0, 60));
const row = (text) => [...d.querySelectorAll('label')].find((x) => x.textContent.trim().startsWith(text));
const ctl = (text) => { const l = row(text); if (!l) return []; const own = [...l.querySelectorAll('input, select')]; if (own.length) return own; const f = l.htmlFor && document.getElementById(l.htmlFor); if (f) { const sibs = [...f.parentElement.querySelectorAll('input, select')]; return sibs.length ? sibs : [f]; } return [...l.parentElement.querySelectorAll('input, select')]; };
const xr = ctl('X range'), yr = ctl('Y range');
did.xr = xr.length; did.yr = yr.length;
if (xr.length >= 2) { setVal(xr[0], '0'); setVal(xr[1], '0.45'); }
if (yr.length >= 2) { setVal(yr[0], '1.95'); setVal(yr[1], '2.95'); }
for (const t of ['Matrix points', 'Show parameter pickers']) { const c = ctl(t).find((e) => e.type === 'checkbox'); did[t] = c ? (c.checked ? 'was on' : (c.click(), 'ticked')) : 'no box'; }
await sleep(400);
return { info, did, labels, tabs: tabs() };
