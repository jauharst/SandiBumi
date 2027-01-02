// tool_sandimin, step 3: output set GUIDE, well A pinned and in scope, Run SandiMin, run custody.
const root = paneOf('SandiMin'); if (!root) return 'no pane';
const out = [...root.querySelectorAll('input')].find((i) => i.type !== 'checkbox' && (i.closest('label')?.textContent || i.parentElement?.textContent || '').trim().startsWith('Output log set'));
if (out) { Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(out, 'GUIDE'); out.dispatchEvent(new Event('input', { bubbles: true })); out.dispatchEvent(new Event('change', { bubbles: true })); }
await sleep(300);
const rowA = [...document.querySelectorAll('.tree-well')].find((x) => x.textContent.includes('A ('));
const star = rowA && [...rowA.querySelectorAll('*')].find((e) => e.children.length === 0 && /[☆★]/.test(e.textContent));
let pinned = star ? star.textContent.trim() : 'no star';
if (star && star.textContent.includes('☆')) { star.click(); await sleep(600); pinned = 'pinned now'; }
const pill = [...root.querySelectorAll('.seg-opt, button')].find((b) => b.textContent.trim() === '★ Pinned'); if (pill) pill.click(); await sleep(500);
const scope = [...root.querySelectorAll('*')].find((e) => e.children.length === 0 && /^\d+ wells?$/.test(e.textContent.trim()))?.textContent;
const run = [...root.querySelectorAll('button')].find((b) => b.textContent.trim() === 'Run SandiMin'); run.click();
await sleep(1500);
const m = document.querySelector('#modal-root');
const inputs = m ? [...m.querySelectorAll('input, textarea')] : [];
const id = inputs.find((e) => e.tagName === 'INPUT'), src = inputs.find((e) => e.tagName === 'TEXTAREA');
let custody = 'no prompt';
if (id && src) { const set = (el, v) => { const p = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype; Object.getOwnPropertyDescriptor(p, 'value').set.call(el, v); el.dispatchEvent(new Event('input', { bubbles: true })); }; set(id, 'guide'); set(src, 'Guide example: the saved parameter set of this formation'); const ok = [...m.querySelectorAll('button')].find((b) => /run|ok|continue|confirm|compute/i.test(b.textContent) && !/cancel/i.test(b.textContent)); if (ok) { ok.click(); custody = 'confirmed ' + ok.textContent.trim(); } }
let text = '';
for (let i = 0; i < 240; i++) { await sleep(1000); text = status(); if (/SandiMin.*(done|finished|rows|written|failed|refus)/i.test(text) && !/running/i.test(text)) break; }
await sleep(1500);
const res = [...root.querySelectorAll('.modal-result, .sm-result, table')].map((e) => e.textContent.trim().replace(/\s+/g, ' ').slice(0, 500)).filter((x) => /incoher|solved|RMS|bias|Core/i.test(x)).slice(0, 4);
return { out: out ? out.value : null, pinned, scope, custody, status: text, res, notes: [...root.querySelectorAll('.mc-chain-note, .sm-hint')].map((e) => e.textContent.trim().slice(0, 160)).filter((x) => /grain|core|solved|incoher/i.test(x)).slice(0, 5) };
