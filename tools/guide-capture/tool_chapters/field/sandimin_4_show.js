// tool_sandimin, step 4: the layout Guide SandiMin at 1:500 from the Upper TAF top, pane scrolled to its top.
const sel = document.querySelector('#layout-select');
const listed = [...sel.options].some((o) => o.value === 'Guide SandiMin');
if (listed) { sel.value = 'Guide SandiMin'; sel.dispatchEvent(new Event('change', { bubbles: true })); }
await sleep(1500);
const sc = document.querySelector('.lv-scale'); if (sc) { sc.value = '500'; sc.dispatchEvent(new Event('change', { bubbles: true })); }
await sleep(500);
const find = () => [...document.querySelectorAll('.top-node')].find((n) => n.querySelector('.top-name')?.textContent.trim() === 'Upper TAF');
if (find()?.classList.contains('top-selected')) { find().click(); await sleep(500); }
if (find()) find().click();
await sleep(1200);
front('Wells'); front('Processing');
const root = paneOf('SandiMin'); root.scrollTop = 0; for (const e of root.querySelectorAll('*')) if (e.scrollTop > 0) e.scrollTop = 0;
return { listed, tabs: tabs() };
