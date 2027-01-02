// tool_equation_editor, second half: answer the custody dialog, then run on all wells.
const root = paneOf('Inspector');
const result = () => [...root.querySelectorAll('[class*=result], [class*=status], .eq-output-line')].map((e) => e.textContent.trim()).filter(Boolean).join(' | ').slice(0, 200);
const custody = async () => {
  const d = document.querySelector('.modal-dialog'); if (!d) return 'no dialog';
  const ctl = (text) => { const l = [...d.querySelectorAll('label')].find((x) => x.textContent.trim().startsWith(text)); return l ? ((l.htmlFor && document.getElementById(l.htmlFor)) || l.querySelector('input, textarea, select') || l.parentElement.querySelector('input, textarea, select')) : null; };
  setVal(ctl('Session operator'), 'JST');
  setVal(ctl('Run source'), "Guide demo: gamma-ray index from the well's own extremes");
  await sleep(300);
  byText('.modal-dialog button', 'Run equation').click();
  let t = ''; for (let i = 0; i < 40; i++) { await sleep(500); t = result(); if (/succeeded|fail|Error/i.test(t)) break; }
  return t;
};
const seen = {};
if (document.querySelector('.modal-dialog')) seen.one = await custody();
const all = root.querySelector('#eq-all-wells'); if (!all.checked) all.click();
await sleep(300);
byText('button', 'Run', root).click(); await sleep(1500);
seen.all = await custody();
await sleep(1200);
front('Processing');
const st = await import('/src/state.ts'); st.setStatus('Loaded well SANDI-01');
return seen;
