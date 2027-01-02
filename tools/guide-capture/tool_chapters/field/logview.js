// tool_log_view on the field wells: the Standard layout of the well WELL at the depth scale SCALE,
// starting at the top GOTO, or at the measured depth MD where no top is near what the picture
// shows (both null = top of the log). MD scrolls as a chosen top does and chooses none.
for (const t of tabs()) if (!/^(Wells|Tops|Processing|Performance)$/.test(t) && !/ — .*Layout$| — Guide/.test(t)) { closeTab(t); await sleep(250); }
for (const g of [...document.querySelectorAll('.dv-groupview')].filter((x) => x.querySelectorAll('.dv-tab').length === 0)) { const c = [...g.querySelectorAll('[title]')].find((b) => (b.title || '').startsWith('Close this window')); if (c) c.click(); await sleep(400); }
const w = [...document.querySelectorAll('.tree-well')].find((x) => x.textContent.includes(WELL + ' (')); if (!w.classList.contains('tree-selected')) { w.click(); await sleep(1500); }
ribbonTab('Plot');
setVal(document.querySelector('#layout-select'), 'Standard Layout'); await sleep(1200);
front('Wells'); front('Processing');
const find = () => [...document.querySelectorAll('.top-node')].find((n) => n.classList.contains('top-selected'));
if (find()) { find().click(); await sleep(500); }
const reset = [...document.querySelectorAll('.logview-tools button')].find((b) => (b.title || '').startsWith('Reset view')); if (reset) reset.click();
await sleep(400);
const sc = document.querySelector('.lv-scale');
const scales = [...sc.options].map((o) => o.value);
sc.value = String(SCALE); sc.dispatchEvent(new Event('change', { bubbles: true }));
await sleep(600);
if (GOTO) { const row = [...document.querySelectorAll('.top-node')].find((n) => n.querySelector('.top-name')?.textContent.trim() === GOTO); if (row) row.click(); await sleep(1200); }
if (MD !== null) { const st = await import('/src/state.ts'); const well = st.appState.selectedWell.get(); st.appState.selectedInterval.set({ wellId: well.well_id, topName: '', depthMin: MD, depthMax: null }); await sleep(900); st.appState.selectedInterval.set(null); await sleep(600); }
return { scales, status: status(), tabs: tabs(), head: document.querySelector('.logview-header, .lv-header')?.innerText.replace(/\s+/g, ' ').slice(0, 120) };
