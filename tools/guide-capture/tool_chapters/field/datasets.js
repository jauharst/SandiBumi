// tool_data_sets on the field wells: the Data Sets dialog of the well WELL.
for (const t of tabs()) if (!/^(Wells|Tops|Processing|Performance)$/.test(t) && !/ \u2014 .*Layout$/.test(t)) { closeTab(t); await sleep(250); }
{ const x = document.querySelector('#modal-root .modal-close, #modal-root [aria-label="Close"]'); if (x) { x.click(); await sleep(400); } }
const w = [...document.querySelectorAll('.tree-well')].find((x) => x.textContent.includes(WELL + ' (')); if (!w.classList.contains('tree-selected')) { w.click(); await sleep(1800); }
ribbonTab('Data');
document.querySelector('#data-sets-btn').click(); await sleep(2500);
const d = document.querySelector('#modal-root .modal-dialog');
return d ? { title: d.querySelector('h2, h3, .modal-title')?.textContent, text: d.innerText.replace(/[ \t]+/g, ' ').replace(/\n+/g, ' | ').slice(0, 1800) } : { none: true };
