// First hour, picture 5: the VSH from Gamma Ray pane with the GR endpoints entered.
front('Inspector');
ribbonTab('Petrophysics');
if (!tabEl('VSH from Gamma Ray')) { byText('.ribbon-menu-item', 'VSH from Gamma Ray').click(); await sleep(3000); }
const root = paneOf('VSH from Gamma Ray');
const control = (label) => { const l = [...root.querySelectorAll('label, .field-label')].find((e) => e.textContent.trim().toUpperCase().replace(/\s*\(OPTIONAL\)$/, '') === label.toUpperCase()); if (!l) return null; return (l.htmlFor && document.getElementById(l.htmlFor)) || l.querySelector('input, select, textarea') || l.parentElement.querySelector('input, select, textarea'); };
const done = {};
for (const [k, v] of Object.entries(({ GR_MA: "44", GR_SH: "112" }))) { const el = control(k); done[k] = el ? setVal(el, v) : 'no field'; }
await sleep(1200);
root.scrollTop = 0; for (const s of root.querySelectorAll('*')) if (s.scrollTop > 0) s.scrollTop = 0;
return { tabs: tabs(), done, labels: [...root.querySelectorAll('label, .field-label')].map((l) => l.textContent.trim()).slice(0, 30) };
