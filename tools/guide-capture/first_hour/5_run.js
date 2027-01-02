// First hour: press Run three times as the chapter does (no operator, no source, then both).
const root = paneOf('VSH from Gamma Ray');
const control = (label) => { const l = [...root.querySelectorAll('label, .field-label')].find((e) => e.textContent.trim().toUpperCase() === label.toUpperCase()); if (!l) return null; return (l.htmlFor && document.getElementById(l.htmlFor)) || l.querySelector('input, select, textarea') || l.parentElement.querySelector('input, select, textarea'); };
const run = [...root.querySelectorAll('button')].find((b) => b.textContent.trim().startsWith('Run '));
const outcome = async () => { let t = ''; for (let i = 0; i < 80; i++) { await sleep(400); t = (root.querySelector('.modal-result')?.textContent || '').trim(); if (t && !/running/i.test(t)) break; } return t.slice(0, 260); };
const seen = { button: run.textContent.trim() };
setVal(control('Session operator'), ''); setVal(control('Run source / reference'), '');
run.click(); seen.first = await outcome();
setVal(control('Session operator'), 'GUIDE');
run.click(); await sleep(600); seen.second = await outcome();
setVal(control('Run source / reference'), 'GR histogram P5/P95 picks, SANDI-01 (43.5 / 111.8 gAPI, rounded)');
run.click(); await sleep(1500); seen.third = await outcome();
return seen;
