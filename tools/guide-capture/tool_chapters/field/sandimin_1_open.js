// tool_sandimin, step 1: open the SandiMin pane on well A.
const rows = [...document.querySelectorAll('.tree-well')]; const want = rows.find((x) => x.textContent.includes('A (')); if (want && !want.classList.contains('tree-selected')) want.click();
await sleep(900);
for (const t of tabs()) if (/^(VSH|Porosity|SW|Permeability|Rock|Lucia|Pittman|Despike|Smooth|Clip|Fill|Flip|Bed|Block|Electrofacies)/.test(t)) closeTab(t);
await sleep(500);
ribbonTab('Advance');
if (!tabEl('SandiMin')) { closeTab('Pre-Calculation'); await sleep(400); const b = [...document.querySelectorAll('.ribbon-body button, .ribbon-body .ribbon-menu-item')].find((x) => x.textContent.trim().startsWith('SandiMin')); if (!b) return { nobutton: [...document.querySelectorAll('.ribbon-body button')].map((x) => x.id + ':' + x.textContent.trim().slice(0, 14)).slice(0, 60) }; b.click(); await sleep(4000); }
const root = paneOf('SandiMin'); if (!root) return { tabs: tabs() };
const out = { tabs: tabs(), smTabs: [...root.querySelectorAll('.sm-tab')].map((b) => b.textContent.trim() + (b.classList.contains('active') ? '*' : '')), heads: [...root.querySelectorAll('.sm-group-head')].map((h) => h.textContent.trim().slice(0, 40)),
  selects: [...root.querySelectorAll('select')].slice(0, 14).map((s) => (s.closest('label')?.textContent || s.previousElementSibling?.textContent || '').trim().slice(0, 24) + ' = ' + s.value + ' [' + s.options.length + ']'),
  checks: [...root.querySelectorAll('input[type=checkbox]')].slice(0, 40).map((c) => (c.closest('label')?.textContent || '').trim().slice(0, 28) + (c.checked ? ' [x]' : ' [ ]')).filter((x) => x.length > 5).slice(0, 30),
  buttons: [...root.querySelectorAll('button')].map((b) => b.textContent.trim()).filter((x) => x && x.length < 30).slice(0, 40) };
return out;
