// tool_lorenz on the field wells: porosity PHI and permeability PERM of the selected well between
// the depths FROM and TO. Run after open.js has opened the Lorenz Plot.
const root = paneOf('Lorenz');
const ctl = (text) => { const l = [...root.querySelectorAll('label, .field-label')].find((e) => e.textContent.trim().startsWith(text)); return l ? ((l.htmlFor && document.getElementById(l.htmlFor)) || l.querySelector('input, select') || l.parentElement.querySelector('input, select')) : null; };
const did = { phi: setVal(ctl('Porosity'), PHI), k: setVal(ctl('Permeability'), PERM), from: setVal(ctl('Depth from'), String(FROM)) };
const to = [...root.querySelectorAll('input')].find((i) => (i.previousElementSibling?.textContent || i.closest('label')?.textContent || '').trim() === 'to'); did.to = to ? setVal(to, String(TO)) : 'no to';
await sleep(300);
byText('button', 'Build Lorenz Plot', root).click();
let t = ''; for (let i = 0; i < 60; i++) { await sleep(500); t = root.innerText; if (/flow unit/i.test(t) && /Lorenz coefficient|L =|coefficient/i.test(t)) break; }
await sleep(1500);
return { did, lines: t.split('\n').map((x) => x.trim()).filter((x) => /flow unit|coefficient|skipped|kh|Σ/i.test(x)).slice(0, 6).map((x) => x.slice(0, 260)), table: [...root.querySelectorAll('tr')].map((r) => r.innerText.replace(/\s+/g, ' ')).slice(0, 12) };
