// tool_sessions_layouts on the field wells: a workspace saved as the session NAME, then the
// Open Session dialog over it. Leaves the dialog open for the picture; close it afterwards.
for (const t of tabs()) if (!/^(Wells|Tops|Processing|Performance)$/.test(t) && !/ \u2014 .*Layout$/.test(t)) { closeTab(t); await sleep(250); }
const w = [...document.querySelectorAll('.tree-well')].find((x) => x.textContent.includes('A (')); if (!w.classList.contains('tree-selected')) { w.click(); await sleep(1800); }
ribbonTab('Plot'); setVal(document.querySelector('#layout-select'), 'Standard Layout'); await sleep(900);
// a workspace worth saving: the Inspector open beside the log view
const g = [...document.querySelectorAll('.dv-groupview')].find((x) => [...x.querySelectorAll('.dv-tab')].some((t) => / Layout$/.test(t.textContent.trim())));
[...g.querySelectorAll('[title]')].find((b) => (b.title || '').startsWith('Split right') || (b.title || '').startsWith('Add a panel')).click(); await sleep(500);
{ const it = byText('.dock-add-menu .ribbon-menu-item', 'Inspector'); if (it) { it.click(); await sleep(2500); } else document.body.click(); }
front('A \u2014'); await sleep(400);
ribbonTab('Project');
document.querySelector('#save-session-btn').click(); await sleep(1200);
let d = document.querySelector('#modal-root .modal-dialog'); const out = { save: d ? d.innerText.replace(/\s+/g, ' ').slice(0, 160) : 'no dialog' };
if (d) { const i = d.querySelector('input'); setVal(i, NAME); await sleep(200); const ok = [...d.querySelectorAll('button')].find((b) => /save|ok/i.test(b.textContent) && !/cancel/i.test(b.textContent)); ok.click(); await sleep(1500); }
out.afterSave = status();
document.querySelector('#open-session-btn').click(); await sleep(1500);
d = document.querySelector('#modal-root .modal-dialog');
out.open = d ? d.innerText.replace(/\s+/g, ' ').slice(0, 300) : 'no dialog';
out.layouts = [...document.querySelector('#layout-select').options].length;
return out;
