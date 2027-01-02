// tool_correlation on the field wells: GR across the four wells on the datum DATUM, on the scale
// MIN to MAX, which every column shares (DATUM is an option of the datum list, such as
// 'Measured depth' or 'Flatten on Upper TAF').
// The pane is set, closed and opened again: it comes back with the curve, the scale and the
// datum it was left with, and the picture is of that restored pane.
for (const t of tabs()) if (!/^(Wells|Tops|Processing|Performance)$/.test(t) && !/ \u2014 .*Layout$/.test(t)) { closeTab(t); await sleep(250); }
// A plot opens in the window whose + menu is used: the log view's, so the four wells get its width.
const open = async () => {
  const g = [...document.querySelectorAll('.dv-groupview')].find((x) => [...x.querySelectorAll('.dv-tab')].some((t) => / Layout$/.test(t.textContent.trim())));
  [...g.querySelectorAll('[title]')].find((b) => (b.title || '').startsWith('Add a panel')).click();
  await sleep(600);
  byText('.dock-add-menu .ribbon-menu-item', 'New Correlation').click(); await sleep(4500);
  return paneOf('Correlation');
};
let root = await open();
if (!root) return { tabs: tabs() };
const type = (el, v) => { Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(el, String(v)); el.dispatchEvent(new Event('input', { bubbles: true })); el.dispatchEvent(new Event('change', { bubbles: true })); };
type(root.querySelector('input[placeholder="min"]'), MIN); type(root.querySelector('input[placeholder="max"]'), MAX); await sleep(1200);
const datum = [...root.querySelectorAll('select')].find((x) => [...x.options].some((o) => o.textContent.trim() === 'Measured depth'));
const did = { datum: setVal(datum, DATUM) }; await sleep(1500);
byText('button', 'Fit', root).click(); await sleep(1200);
closeTab('Correlation'); await sleep(800);
// choosing another well and the first one again leaves the status line saying only that
for (const name of ['B (', 'A (']) { [...document.querySelectorAll('.tree-well')].find((x) => x.textContent.includes(name)).click(); await sleep(1800); }
ribbonTab('Plot');
root = await open();
return { did, status: status(), min: root.querySelector('input[placeholder="min"]').value, max: root.querySelector('input[placeholder="max"]').value, selects: [...root.querySelectorAll('select')].map((s) => s.value), wells: byText('button', 'Wells (', root)?.textContent.trim() };
