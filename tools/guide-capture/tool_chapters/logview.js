// tool_log_view: the Standard layout of SANDI-01 at the depth scale SCALE, starting at TOP (null = top of well).
for (const t of ['Histogram', 'Field Map', 'Vega', 'Crossplot', 'Inspector', 'Composite Log']) { closeTab(t); await sleep(250); }
for (const g of [...document.querySelectorAll('.dv-groupview')].filter((x) => x.querySelectorAll('.dv-tab').length === 0)) { const c = [...g.querySelectorAll('[title]')].find((b) => (b.title || '').startsWith('Close this window')); if (c) c.click(); await sleep(400); }
const w = [...document.querySelectorAll('.tree-well')].find((x) => x.textContent.includes('SANDI-01')); if (!w.classList.contains('tree-selected')) { w.click(); await sleep(1200); }
ribbonTab('Plot');
setVal(document.querySelector('#layout-select'), 'Standard Layout'); await sleep(900);
front('Processing'); front('SANDI-01');
const reset = [...document.querySelectorAll('.logview-tools button')].find((b) => (b.title || '').startsWith('Reset view')); if (reset) reset.click();
await sleep(400);
const sc = document.querySelector('.lv-scale'); sc.value = String(SCALE); sc.dispatchEvent(new Event('change', { bubbles: true }));
await sleep(500);
if (TOP !== null) { const g = sc.closest('.dv-groupview'); const dy = (TOP - 1499.5) * (3779.53 / SCALE); for (const c of g.querySelectorAll('canvas')) c.dispatchEvent(new WheelEvent('wheel', { deltaY: dy, bubbles: true, cancelable: true })); }
await sleep(900);
return { status: status(), tabs: tabs() };
