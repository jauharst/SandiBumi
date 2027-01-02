// tool_facies_tie on the field wells: PREDICTED against REFERENCE on every well that holds both.
// Run after open.js has opened Facies Tie-in.
const root = paneOf('Facies Tie');
const lab = (e) => (e.closest('label')?.textContent || e.previousElementSibling?.textContent || (e.id && document.querySelector('label[for="' + e.id + '"]')?.textContent) || '').trim().replace(/\s+/g, ' ');
const sel = (start) => [...root.querySelectorAll('select')].find((s) => lab(s).startsWith(start));
const did = { predicted: setVal(sel('Predicted'), PREDICTED), reference: setVal(sel('Reference'), REFERENCE) };
byText('.seg-opt, button', 'All', root).click(); await sleep(300);
const before = root.innerText.length;
byText('button', 'Compare', root).click();
for (let i = 0; i < 120; i++) { await sleep(1000); if (root.querySelector('table') && root.innerText.length !== before) break; if (/refus|cannot|no wells|failed/i.test(root.innerText.slice(-400))) break; }
await sleep(1500);
did.lines = root.innerText.split('\n').map((x) => x.trim()).filter((x) => x && x.length < 400 && !/^(GR|RES_DEEP|NPHI|RHOB|DT|SP)$/.test(x) && !/^[A-Z0-9_]{2,40}$/.test(x)).slice(0, 60);
did.tables = [...root.querySelectorAll('table')].map((t) => [...t.querySelectorAll('tr')].map((r) => r.innerText.replace(/\s+/g, ' ')).slice(0, 12));
did.status = status();
return did;
