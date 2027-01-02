// tool_composite on the field wells: the Standard layout of the selected well rendered at the
// print scale SCALE (200, 500 or 1000) on A4. Run after open.js has opened Composite Log.
const root = paneOf('Composite');
const sel = (label) => [...root.querySelectorAll('select')].find((s) => ((s.closest('label')?.textContent || s.previousElementSibling?.textContent || (s.id && document.querySelector('label[for="' + s.id + '"]')?.textContent) || '').trim()).startsWith(label));
const did = { layout: setVal(sel('Layout'), 'Standard Layout'), scale: setVal(sel('Print scale'), String(SCALE)), page: setVal(sel('Page size'), 'a4') };
await sleep(300);
byText('button', 'Render', root).click();
let line = '';
for (let i = 0; i < 120; i++) { await sleep(1000); line = (root.innerText.match(/[^\n]*page\(s\) at 1:[^\n]*/) || [''])[0]; if (line) break; if (document.querySelector('.modal-dialog')) break; }
await sleep(2500);
return { did, line, dialog: document.querySelector('.modal-dialog')?.innerText.slice(0, 200) || null, pager: [...root.querySelectorAll('*')].filter((e) => e.children.length === 0 && /^\s*(Page )?\d+\s*(\/|of)\s*\d+/.test(e.textContent)).map((e) => e.textContent.trim()).slice(0, 3), status: status() };
