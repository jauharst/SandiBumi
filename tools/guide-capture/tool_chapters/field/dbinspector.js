// tool_db_inspector on the field wells: the Computed Curves table of the selected well, then the
// project integrity check. Run after open.js has opened the Database Inspector.
const root = paneOf('Database');
setVal(root.querySelector('select'), 'Computed Curves'); await sleep(2500);
byText('button', 'Check all classes', root).click();
let t = '';
for (let i = 0; i < 180; i++) { await sleep(1000); t = root.innerText; if (!/Not checked yet|Checking/i.test(t.slice(0, 900))) break; }
await sleep(1000);
return { head: root.innerText.replace(/\s+/g, ' ').slice(0, 700), status: status() };
