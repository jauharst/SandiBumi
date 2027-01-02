// tool_equation_editor: the GR_INDEX equation, saved, run on SANDI-01, then on all wells.
const root = paneOf('Inspector');
{ const t = [...root.querySelectorAll('button, [role=tab]')].find((e) => e.textContent.trim() === 'Equation Editor'); if (t) t.click(); await sleep(900); }
const set = (id, v) => setVal(root.querySelector('#' + id), v);
set('eq-name', 'GR_INDEX'); set('eq-description', "Linear gamma-ray index from the well's own extremes");
set('eq-inputs', 'GR'); set('eq-output', 'IGR'); set('eq-units', 'V/V');
if (root.querySelector('#eq-language').value !== 'python') setVal(root.querySelector('#eq-language'), 'Python');
await sleep(1500); // changing the language rebuilds the script editor
const cm = root.querySelector('.cm-content');
cm.focus();
document.execCommand('selectAll', false, null);
document.execCommand('insertText', false, 'igr = np.clip((gr - np.nanmin(gr)) / (np.nanmax(gr) - np.nanmin(gr)), 0, 1)');
await sleep(400);
const seen = { lang: root.querySelector('#eq-language').value, script: cm.innerText.trim() };
const result = () => [...root.querySelectorAll('[class*=result], [class*=status], .eq-output-line')].map((e) => e.textContent.trim()).filter(Boolean).join(' | ').slice(0, 300);
const click = async (name) => { byText('button', name, root).click(); await sleep(3000); return { status: status(), result: result(), dialog: document.querySelector('.modal-dialog')?.innerText.slice(0, 400) || null }; };
seen.runUnsaved = await click('Run');
seen.save = await click('Save');
seen.run1 = await click('Run');
return seen;
