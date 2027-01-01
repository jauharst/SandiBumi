// First hour, picture 6: the GR histogram of SANDI-01 with P5 / P50 / P95 marked.
closeTab('Histogram'); await sleep(500);
// clear the selected top by selecting the well afresh
const wells = [...document.querySelectorAll('.tree-well')];
wells.find((x) => x.textContent.includes('SANDI-02')).click(); await sleep(900);
[...document.querySelectorAll('.tree-well')].find((x) => x.textContent.includes('SANDI-01')).click(); await sleep(1200);
const sc = document.querySelector('.lv-scale'); sc.value = '500'; sc.dispatchEvent(new Event('change', { bubbles: true }));
front('Processing'); front('Inspector');
await sleep(300);
ribbonTab('Plot');
document.querySelector('#histogram-btn').click(); await sleep(3000);
const root = paneOf('Histogram');
const chips = [...root.querySelectorAll('.stat-chip')];
for (const name of ['P5', 'P50', 'P95']) { const c = chips.find((x) => x.textContent.trim().startsWith(name + ' ') || x.textContent.trim() === name); if (c && !/active/.test(c.className)) c.click(); await sleep(200); }
await sleep(800);
return { tabs: tabs(), chips: [...root.querySelectorAll('.stat-chip')].map((c) => c.textContent.trim() + (/active/.test(c.className) ? '*' : '')), topSel: document.querySelectorAll('.top-selected').length, status: status() };
