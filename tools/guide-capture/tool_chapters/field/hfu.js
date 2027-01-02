// tool_hfu on the field wells: K flow units from the core plugs of every well, Ward clustering.
// Run after open.js has opened HFU Clustering.
const root = paneOf('HFU Clustering');
const ctl = (text) => { const l = [...root.querySelectorAll('label, .field-label')].find((e) => e.textContent.trim().startsWith(text)); return l ? ((l.htmlFor && document.getElementById(l.htmlFor)) || l.querySelector('input, select') || l.parentElement.querySelector('input, select')) : null; };
const did = { k: ctl('HFUs') ? setVal(ctl('HFUs'), String(K)) : 'no K', method: ctl('Method') ? setVal(ctl('Method'), 'Ward') : 'no method' };
const all = byText('.seg-opt, button', 'All', root); if (all) all.click();
await sleep(400);
[...root.querySelectorAll('button')].find((b) => /Cluster/.test(b.textContent)).click();
let t = ''; for (let i = 0; i < 60; i++) { await sleep(500); t = root.innerText; if (/HFU\(s\) from/.test(t)) break; }
await sleep(1500);
return { did, line: (t.match(/[^\n]*HFU\(s\) from[^\n]*/) || [null])[0], notes: [...root.querySelectorAll('.mc-chain-note, .sm-hint, .pane-note')].map((e) => e.textContent.trim().slice(0, 240)).slice(0, 5), table: [...root.querySelectorAll('tr')].map((r) => r.innerText.replace(/\s+/g, ' ')).slice(0, 8) };
