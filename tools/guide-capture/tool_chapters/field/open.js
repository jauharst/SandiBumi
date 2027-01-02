// Opens one pane from the + menu of the log view's window, on the well WELL, and outlines it.
// ITEM is the menu entry's text (or its start), TITLE the start of the pane's tab title.
// KEEP, if given, is a pattern of tab titles that are left open besides the fixed ones.
// A pane opened this way takes the log view's width, which a tool pane's picture needs.
const keep = typeof KEEP === 'string' && KEEP ? new RegExp(KEEP) : null;
for (const t of tabs()) if (!/^(Wells|Tops|Processing|Performance)$/.test(t) && !/ \u2014 .*(Layout|SandiMin)$/.test(t) && !(keep && keep.test(t))) { closeTab(t); await sleep(250); }
for (const g of [...document.querySelectorAll('.dv-groupview')].filter((x) => x.querySelectorAll('.dv-tab').length === 0)) { const c = [...g.querySelectorAll('[title]')].find((b) => (b.title || '').startsWith('Close this window')); if (c) c.click(); await sleep(400); }
const w = [...document.querySelectorAll('.tree-well')].find((x) => x.textContent.includes(WELL + ' (')); if (!w.classList.contains('tree-selected')) { w.click(); await sleep(1800); }
{ const chosen = [...document.querySelectorAll('.top-node')].find((n) => n.classList.contains('top-selected')); if (chosen) { chosen.click(); await sleep(600); } }
const g = [...document.querySelectorAll('.dv-groupview')].find((x) => [...x.querySelectorAll('.dv-tab')].some((t) => / (Layout|SandiMin)$/.test(t.textContent.trim())));
[...g.querySelectorAll('[title]')].find((b) => (b.title || '').startsWith('Add a panel')).click();
await sleep(600);
const items = [...document.querySelectorAll('.dock-add-menu .ribbon-menu-item')];
const it = items.find((x) => x.textContent.trim() === ITEM) || items.find((x) => x.textContent.trim().startsWith(ITEM));
if (!it) { document.body.click(); return { menu: items.map((x) => x.textContent.trim()) }; }
it.click(); await sleep(4500);
const root = paneOf(TITLE);
if (!root) return { tabs: tabs() };
const lab = (e) => (e.closest('label')?.textContent || e.previousElementSibling?.textContent || (e.id && document.querySelector('label[for="' + e.id + '"]')?.textContent) || '').trim().replace(/\s+/g, ' ').slice(0, 28);
return {
  tabs: tabs(),
  selects: [...root.querySelectorAll('select')].slice(0, 14).map((s) => lab(s) + ' = ' + s.value + ' [' + [...s.options].slice(0, 6).map((o) => o.textContent.trim().slice(0, 18)).join('|') + (s.options.length > 6 ? '|+' + (s.options.length - 6) : '') + ']'),
  inputs: [...root.querySelectorAll('input:not([type=checkbox])')].slice(0, 14).map((i) => lab(i) + ' = ' + i.value + (i.placeholder ? ' (' + i.placeholder + ')' : '')),
  checks: [...root.querySelectorAll('input[type=checkbox]')].slice(0, 14).map((c) => lab(c) + (c.checked ? ' [x]' : ' [ ]')),
  buttons: [...new Set([...root.querySelectorAll('button')].map((b) => (b.textContent.trim() || b.title || '').slice(0, 26)))].slice(0, 40),
  text: root.innerText.replace(/\s+/g, ' ').slice(0, 700),
  status: status(),
};
