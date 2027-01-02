// tool_statistics on the field wells: Curve Summary of CURVES over every well, whole well (Per zone off).
// Run after open.js has opened the Statistics pane.
const root = paneOf('Statistics');
const sel = [...root.querySelectorAll('select')].find((s) => s.multiple);
for (const o of sel.options) o.selected = CURVES.includes(o.value);
sel.dispatchEvent(new Event('change', { bubbles: true }));
const per = [...root.querySelectorAll('input[type=checkbox]')].find((c) => /Per zone/i.test(c.closest('label')?.textContent || c.parentElement.textContent || ''));
if (per && per.checked) per.click();
byText('.seg-opt, button', 'All', root).click(); await sleep(500);
byText('button', 'Run Curve Summary', root).click();
let rows = [];
for (let i = 0; i < 90; i++) { await sleep(1000); rows = [...root.querySelectorAll('table tr')]; if (rows.length > 3) break; }
await sleep(1200);
const m = document.querySelector('#modal-root .modal-dialog'); const custody = m ? m.innerText.slice(0, 200) : null;
return { picked: [...sel.selectedOptions].map((o) => o.value), custody, scope: [...root.querySelectorAll('*')].find((e) => e.children.length === 0 && /^\d+ wells?$/.test(e.textContent.trim()))?.textContent, head: rows[0]?.innerText.replace(/\s+/g, ' '), rows: rows.slice(1).map((r) => r.innerText.replace(/\s+/g, ' ')), status: status() };
