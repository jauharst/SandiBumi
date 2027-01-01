// tool_histogram: GR on SANDI-01 with the cumulative overlay, the box strip and P5 / P50 / P95.
// A plot opens in the window that is active. The Inspector's window on the right is made the
// landing place: open the Inspector, bring it to the front, open the plot, close the Inspector.
for (const t of ['Histogram', 'Field Map', 'Vega', 'Crossplot']) { closeTab(t); await sleep(300); }
for (const g of [...document.querySelectorAll('.dv-groupview')].filter((x) => x.querySelectorAll('.dv-tab').length === 0)) { const c = [...g.querySelectorAll('[title]')].find((b) => (b.title || '').startsWith('Close this window')); if (c) c.click(); await sleep(400); }
const w = [...document.querySelectorAll('.tree-well')].find((x) => x.textContent.includes('SANDI-01')); if (!w.classList.contains('tree-selected')) { w.click(); await sleep(1200); }
if (!tabEl('Inspector')) { ribbonTab('Data'); [...document.querySelectorAll('#ribbon-panel-data button')].find((x) => x.textContent.trim() === 'Curve Catalog').click(); await sleep(2500); }
ribbonTab('Plot');
setVal(document.querySelector('#layout-select'), 'Standard Layout'); await sleep(900);
const sc = document.querySelector('.lv-scale'); sc.value = '500'; sc.dispatchEvent(new Event('change', { bubbles: true }));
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
await sleep(300);
byText('.modal-dialog button', 'Apply').click();
await sleep(1200);
const chips = [...root.querySelectorAll('.stat-chip')];
for (const name of ['P5', 'P50', 'P95']) { const c = chips.find((x) => x.textContent.trim().startsWith(name + ' ') || x.textContent.trim() === name); if (c && !/active/.test(c.className)) c.click(); await sleep(200); }
await sleep(800);
const groups = [...document.querySelectorAll('.dv-groupview')].map((x) => [...x.querySelectorAll('.dv-tab')].map((t) => t.textContent.trim()).join(' + ') + ' @' + Math.round(x.getBoundingClientRect().left) + ',' + Math.round(x.getBoundingClientRect().width));
return { did, groups, chips: [...root.querySelectorAll('.stat-chip')].filter((c) => /active/.test(c.className)).map((c) => c.textContent.trim()) };
