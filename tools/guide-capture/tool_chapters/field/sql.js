// tool_sql_query on the field wells: types SQL into the SQL Query pane and runs it.
// Run after open.js has opened the pane.
const root = paneOf('SQL');
const ta = root.querySelector('textarea.sql-input');
Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set.call(ta, SQL);
ta.dispatchEvent(new Event('input', { bubbles: true }));
root.querySelector('.sql-run').click();
let info = '';
for (let i = 0; i < 120; i++) { await sleep(1000); info = root.querySelector('.sql-info').textContent.trim(); const g = root.querySelector('.sql-grid').innerText; if (info || !/Results appear here|Running/.test(g)) break; }
await sleep(800);
return { info, grid: root.querySelector('.sql-grid').innerText.replace(/[ \t]+/g, ' ').replace(/\n+/g, ' | ').slice(0, 700), status: status() };
