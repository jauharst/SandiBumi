// tool_pickett on the field wells: the well WELL, zone ZONE, porosity PHI against deep resistivity.
for (const t of tabs()) if (!/^(Wells|Tops|Processing|Performance)$/.test(t) && !/ — .*Layout$/.test(t)) { closeTab(t); await sleep(250); }
const w = [...document.querySelectorAll('.tree-well')].find((x) => x.textContent.includes(WELL + ' (')); if (!w.classList.contains('tree-selected')) { w.click(); await sleep(1500); }
{ const chosen = [...document.querySelectorAll('.top-node')].find((n) => n.classList.contains('top-selected')); if (chosen) { chosen.click(); await sleep(600); } }
ribbonTab('Plot');
document.querySelector('#pickett-btn').click(); await sleep(3500);
const root = paneOf('Pickett');
if (!root) return { tabs: tabs(), ids: [...document.querySelectorAll('#ribbon-panel-plot button')].map((b) => b.id) };
const sels = [...root.querySelectorAll('select')];
const named = sels.map((s) => [(s.previousElementSibling?.textContent || s.closest('label')?.textContent || '').trim().slice(0, 12), s]);
const did = {};
for (const [k, s] of named) { if (/^(Porosity|Phi|X|PHI)/i.test(k)) did.phi = setVal(s, PHI); if (/^Zone/i.test(k)) did.zone = setVal(s, ZONE); await sleep(700); }
await sleep(1500);
return { did, named: named.map(([k, s]) => k + '=' + s.value + ' [' + s.options.length + ']'), inputs: [...root.querySelectorAll('input')].map((i) => (i.previousElementSibling?.textContent || i.closest('label')?.textContent || '').trim().slice(0, 14) + '=' + i.value), text: root.innerText.replace(/\s+/g, ' ').slice(-500) };
