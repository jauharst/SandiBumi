// tool_processing_history on the field wells: the record scrolled so that its first line is the
// first entry whose text starts with FROM. Run after open.js has opened Processing History.
const root = paneOf('Processing History') || paneOf('History');
const rows = [...root.querySelectorAll('*')].filter((e) => e.children.length === 0 && e.textContent.trim().startsWith(FROM));
if (!rows.length) return { none: FROM };
const row = rows[0].closest('li, tr, .history-row, .history-entry') || rows[0].parentElement;
let sc = row.parentElement; while (sc && sc.scrollHeight <= sc.clientHeight + 4) sc = sc.parentElement;
sc.scrollTop += row.getBoundingClientRect().top - sc.getBoundingClientRect().top - 2;
await sleep(500);
return { count: root.innerText.split('\n')[0], first: row.innerText.replace(/\s+/g, ' ').slice(0, 120) };
