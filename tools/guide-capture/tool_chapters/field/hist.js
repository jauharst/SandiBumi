// tool_histogram: GR on the well WELL with the cumulative overlay, the box strip and P5 / P50 / P95.
// A plot opens in the window that is active. The Inspector's window on the right is made the
// landing place: open the Inspector, bring it to the front, open the plot, close the Inspector.
for (const t of tabs()) if (!/^(Wells|Tops|Processing|Performance)$/.test(t) && !/ — .*Layout$/.test(t)) { closeTab(t); await sleep(250); }
for (const g of [...document.querySelectorAll('.dv-groupview')].filter((x) => x.querySelectorAll('.dv-tab').length === 0)) { const c = [...g.querySelectorAll('[title]')].find((b) => (b.title || '').startsWith('Close this window')); if (c) c.click(); await sleep(400); }
const w = [...document.querySelectorAll('.tree-well')].find((x) => x.textContent.includes(WELL + ' (')); if (!w.classList.contains('tree-selected')) { w.click(); await sleep(1200); }
if (!tabEl('Inspector')) { ribbonTab('Data'); [...document.querySelectorAll('#ribbon-panel-data button')].find((x) => x.textContent.trim() === 'Curve Catalog').click(); await sleep(2500); }
{ const chosen = [...document.querySelectorAll('.top-node')].find((n) => n.classList.contains('top-selected')); if (chosen) { chosen.click(); await sleep(600); } }
ribbonTab('Plot');
setVal(document.querySelector('#layout-select'), 'Standard Layout'); await sleep(900);
const sc = document.querySelector('.lv-scale'); sc.value = '2000'; sc.dispatchEvent(new Event('change', { bubbles: true }));
front('Processing'); front('Inspector'); await sleep(300);
document.querySelector('#histogram-btn').click(); await sleep(3000);
closeTab('Inspector'); await sleep(600);
const root = paneOf('Histogram');
setVal(root.querySelector('select'), 'GR'); await sleep(1200);
[...root.querySelectorAll('button')].find((b) => /Properties/.test(b.textContent)).click();
await sleep(900);
const d = document.querySelector('.modal-dialog');
const tick = (text, on) => { const l = [...d.querySelectorAll('label')].find((x) => x.textContent.trim().startsWith(text)); if (!l) return 'no ' + text; const cb = l.querySelector('input[type=checkbox]') || (l.htmlFor && document.getElementById(l.htmlFor)) || l.parentElement.querySelector('input[type=checkbox]'); if (!cb) return 'no box ' + text; if (cb.checked !== on) cb.click(); return 'ok'; };
const did = { cum: tick('Cumulative', true), box: tick('Box plot', true) };
did.labels = [...d.querySelectorAll('label')].map((l) => l.textContent.trim().slice(0, 40));
{ const l = [...d.querySelectorAll('label')].find((x) => /^(X range|Range|Axis range)/.test(x.textContent.trim())); const f = l && ((l.htmlFor && document.getElementById(l.htmlFor)) || l.querySelector('input')); const ins = f ? [...f.parentElement.querySelectorAll('input')] : []; did.range = ins.length; if (ins.length >= 2) { setVal(ins[0], String(XMIN)); setVal(ins[1], String(XMAX)); } }
await sleep(300);
byText('.modal-dialog button', 'Apply').click();
await sleep(1200);
const chips = [...root.querySelectorAll('.stat-chip')];
for (const name of ['P5', 'P50', 'P95']) { const c = chips.find((x) => x.textContent.trim().startsWith(name + ' ') || x.textContent.trim() === name); if (c && !/active/.test(c.className)) c.click(); await sleep(200); }
await sleep(800);
const groups = [...document.querySelectorAll('.dv-groupview')].map((x) => [...x.querySelectorAll('.dv-tab')].map((t) => t.textContent.trim()).join(' + ') + ' @' + Math.round(x.getBoundingClientRect().left) + ',' + Math.round(x.getBoundingClientRect().width));
return { did, groups, chips: [...root.querySelectorAll('.stat-chip')].filter((c) => /active/.test(c.className)).map((c) => c.textContent.trim()) };
