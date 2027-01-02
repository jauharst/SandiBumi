// tool_tops_editor on the field wells: the markers MARKERS of the selected (source) well carried
// to the other wells by log character. Proposals only: the script never presses Apply.
// Run after open.js has opened Autocorrelate Tops. METHOD is "shift" or "warp".
const root = paneOf('Autocorrelate');
const lab = (e) => (e.closest('label')?.textContent || e.previousElementSibling?.textContent || (e.id && document.querySelector('label[for="' + e.id + '"]')?.textContent) || '').trim().replace(/\s+/g, ' ');
const inp = (start) => [...root.querySelectorAll('input:not([type=checkbox])')].find((x) => lab(x).startsWith(start));
const did = {};
for (const c of root.querySelectorAll('input[type=checkbox]')) {
  const name = (c.closest('label')?.textContent || c.parentElement.textContent).trim();
  if (c.checked !== MARKERS.includes(name)) { c.click(); await sleep(100); }
}
did.log = setVal(inp('Log'), LOG);
const m = root.querySelector('select'); m.value = [...m.options].find((o) => o.value === METHOD || o.textContent.toLowerCase().includes(METHOD)).value; m.dispatchEvent(new Event('change', { bubbles: true })); did.method = m.value;
did.window = setVal(inp('Window'), String(WINDOW));
did.search = setVal(inp('Search'), String(SEARCH));
await sleep(300);
const go = [...root.querySelectorAll('button')].find((b) => /^Correlate/.test(b.textContent.trim()));
did.button = go.textContent.trim();
go.click();
for (let i = 0; i < 180; i++) { await sleep(1000); if (root.querySelector('table tr:nth-child(2)') || /no proposal|failed|cannot|refus|nothing/i.test(root.innerText.slice(-300))) break; }
await sleep(1500);
did.rows = [...root.querySelectorAll('table tr')].map((r) => r.innerText.replace(/\s+/g, ' ').trim() + ([...r.querySelectorAll('input[type=checkbox]')].map((c) => c.checked ? ' [x]' : ' [ ]').join(''))).slice(0, 40);
did.tail = root.innerText.split('\n').map((x) => x.trim()).filter((x) => x.length > 15 && x.length < 300).slice(-6);
did.status = status();
return did;
