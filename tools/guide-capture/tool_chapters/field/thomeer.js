// tool_thomeer_fit on the field wells: the Thomeer fit of every plug of the active SCAL sets.
// Run after open.js has opened Pc Fit (Thomeer).
const root = paneOf('Pc Fit');
byText('.seg-opt, button', 'All', root).click(); await sleep(400);
byText('button', 'Fit Thomeer', root).click();
let rows = [];
for (let i = 0; i < 60; i++) { await sleep(700); rows = [...root.querySelectorAll('table tr')]; if (rows.length > 2) break; }
await sleep(1500);
return { lines: root.innerText.split('\n').map((x) => x.trim()).filter((x) => /plug|skipped|fit|Swanson|warning|flag/i.test(x) && x.length < 260).slice(0, 8), head: rows[0]?.innerText.replace(/\s+/g, ' '), rows: rows.slice(1).map((r) => r.innerText.replace(/\s+/g, ' ')).slice(0, 24), status: status() };
