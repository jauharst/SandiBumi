// tool_vega: scatter of NPHI against RHOB coloured by GR on the well WELL.
for (const t of tabs()) if (!/^(Wells|Tops|Processing|Performance)$/.test(t) && !/ — .*Layout$/.test(t)) { closeTab(t); await sleep(250); }
front(WELL + ' —'); ribbonTab('Plot');
if (!tabEl('Vega')) { const b = [...document.querySelectorAll('#ribbon-panel-plot button')].find((x) => x.textContent.trim() === 'Vega Chart'); b.click(); await sleep(4000); }
const root = paneOf('Vega');
const named = {};
for (const s of root.querySelectorAll('select')) { const l = (s.closest('label')?.textContent || s.previousElementSibling?.textContent || '').trim().split('\n')[0].slice(0, 14); named[l || ('sel' + Object.keys(named).length)] = s; }
const before = Object.fromEntries(Object.entries(named).map(([k, s]) => [k, s.value]));
const pick = (k, v) => { const e = Object.entries(named).find(([n]) => n.startsWith(k)); return e ? setVal(e[1], v) : 'no ' + k; };
const did = { type: pick('Type', 'Scatter') }; await sleep(800);
did.x = pick('X', 'NPHI'); await sleep(800); did.y = pick('Y', 'RHOB'); await sleep(800); did.c = pick('Color', 'GR'); await sleep(3000);
return { before, did, status: status(), text: root.innerText.slice(0, 300) };
