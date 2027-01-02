// tool_depth_reg on the field wells: a shift PROPOSED for the selected well's core against the
// log curve LOG. Nothing is applied: the script never presses Apply.
// Run after open.js has opened Register Core Depth.
const root = paneOf('Register');
const lab = (e) => (e.closest('label')?.textContent || e.previousElementSibling?.textContent || (e.id && document.querySelector('label[for="' + e.id + '"]')?.textContent) || '').trim().replace(/\s+/g, ' ');
const sel = (start) => [...root.querySelectorAll('select')].find((s) => lab(s).startsWith(start));
const did = { log: setVal(sel('Log curve'), LOG) };
const ref = sel('Core reference');
did.refs = [...ref.options].map((o) => o.textContent.trim().slice(0, 44)).slice(0, 8);
const want = [...ref.options].find((o) => o.textContent.trim().startsWith(CORE));
if (want) { ref.value = want.value; ref.dispatchEvent(new Event('change', { bubbles: true })); did.ref = want.textContent.trim(); } else did.ref = 'not found';
await sleep(800);
did.note = [...root.querySelectorAll('.pane-note, .mc-chain-note, .sm-hint, p, div')].filter((e) => e.children.length === 0 && /measure different|like-for-like|same quantity|proxy/i.test(e.textContent)).map((e) => e.textContent.trim().slice(0, 300))[0] || null;
const before = root.innerText;
byText('button', 'Propose a shift', root).click();
for (let i = 0; i < 90; i++) { await sleep(1000); if (root.innerText !== before && /correlation|shift of|no plug|cannot|refus|propos/i.test(root.innerText.replace(before, ''))) break; }
await sleep(2000);
did.lines = root.innerText.split('\n').map((x) => x.trim()).filter((x) => x.length > 12 && x.length < 420 && !/^[A-Z0-9_]+( \([^)]*\))?$/.test(x) && /shift|correlat|plug|barrel|within|score|rival|Search|appl/i.test(x)).slice(0, 24);
did.fields = [...root.querySelectorAll('input:not([type=checkbox])')].map((i) => lab(i).slice(0, 30) + '=' + i.value).slice(0, 10);
did.status = status();
return did;
