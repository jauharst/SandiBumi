// tool_field_map on the field wells: the four wells at the positions the project holds.
for (const t of tabs()) if (!/^(Wells|Tops|Processing|Performance)$/.test(t) && !/ — .*Layout$/.test(t)) { closeTab(t); await sleep(250); }
const w = [...document.querySelectorAll('.tree-well')].find((x) => x.textContent.includes('A (')); if (!w.classList.contains('tree-selected')) { w.click(); await sleep(1500); }
ribbonTab('Petrophysics');
document.querySelector('#map-btn').click(); await sleep(3500);
const root = paneOf('Field Map');
const fit = byText('button', 'Fit', root); if (fit) fit.click();
await sleep(1500);
return { text: root.innerText.replace(/\s+/g, ' ').slice(0, 400), tabs: tabs() };
