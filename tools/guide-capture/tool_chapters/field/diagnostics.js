// tool_diagnostics on the field wells: the built report, with the "how the selected well's curves
// were made" part left out so the picture is the report's head. Run after open.js has opened it.
const root = paneOf('Diagnostics');
const how = root.querySelector('input[type=checkbox]'); if (how && how.checked !== !!HOW) how.click();
await sleep(200);
const shown = () => { const pre = root.querySelector('pre, textarea, .diag-report'); return pre ? (pre.value || pre.textContent || '') : ''; };
const before = shown();
byText('button', 'Build report', root).click();
// A report already on screen stays there until the new one replaces it, so wait for a change.
let text = '';
for (let i = 0; i < 300; i++) { await sleep(1000); text = shown(); if (text.length > 400 && (text !== before || i > 20)) break; }
await sleep(800);
const howAt = text.indexOf('== HOW THESE CURVES WERE MADE ==');
const heads = text.split('\n').filter((l) => /^[A-Z][A-Z ,]{5,}$/.test(l.trim()) || /^==|^--/.test(l)).slice(0, 30);
const grab = (rx) => (text.match(rx) || [''])[0].slice(0, 1600);
const probes = Object.fromEntries((typeof PROBES !== 'undefined' ? PROBES : []).map((q) => [q, text.split(q).length - 1]));
return { chars: text.length, lines: text.split('\n').length, probes, ops: grab(/== OPERATIONS THIS SESSION ==[\s\S]{0,1500}/), how: howAt < 0 ? null : text.slice(howAt, howAt + 900), howChars: howAt < 0 ? 0 : text.length - howAt, heads, machine: grab(/MACHINE[\s\S]{0,600}/), shape: grab(/PROJECT SHAPE[\s\S]{0,700}/), names: (text.match(/WELL-\d+/g) || []).filter((v, i, a) => a.indexOf(v) === i).slice(0, 8), leak: (text.match(/[A-Z]:\\[^\n]{0,50}|Users[\\/][^\n]{0,30}/) || [null])[0] };
