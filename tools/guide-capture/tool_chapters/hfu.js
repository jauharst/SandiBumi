// tool_hfu: five hydraulic flow units from the core plugs of all three wells, Ward clustering.
await openRight(async () => {
  const g = tabEl('Inspector').closest('.dv-groupview');
  [...g.querySelectorAll('[title]')].find((b) => (b.title || '').startsWith('Add a panel')).click();
  await sleep(600);
  byText('.dock-add-menu .ribbon-menu-item', 'HFU Clustering').click();
}, 2500);
const root = paneOf('HFU Clustering');
const labels = [...root.querySelectorAll('label, .field-label')].map((l) => l.textContent.trim().slice(0, 40));
const ctl = (text) => { const l = [...root.querySelectorAll('label, .field-label')].find((e) => e.textContent.trim().startsWith(text)); return l ? ((l.htmlFor && document.getElementById(l.htmlFor)) || l.querySelector('input, select') || l.parentElement.querySelector('input, select')) : null; };
const did = { k: ctl('HFUs') ? setVal(ctl('HFUs'), '5') : 'no K', method: ctl('Method') ? setVal(ctl('Method'), 'Ward') : 'no method' };
const all = byText('.seg-opt, button', 'All', root); if (all) all.click();
await sleep(400);
[...root.querySelectorAll('button')].find((b) => /Cluster/.test(b.textContent)).click();
let t = ''; for (let i = 0; i < 40; i++) { await sleep(500); t = root.innerText; if (/HFU\(s\) from/.test(t)) break; }
await sleep(1200);
ribbonTab('Plot');
return { labels, did, line: (t.match(/[^\n]*HFU\(s\) from[^\n]*/) || [null])[0], table: [...root.querySelectorAll('tr')].map((r) => r.innerText.replace(/\s+/g, ' ')).slice(0, 7) };
