// tool_workflow_builder on the field wells: a chain of STEPS built in the pane, saved as NAME and
// run on SCOPE. Run after open.js has opened the Workflow Builder.
//   STEPS = [{ module: "vsh_gr", set: { "GR_MA": "53", "Write VSH as": "VSH" } }, ...]
// A key of `set` is the start of the row's label in the step editor: an argument's name, "Mask",
// "Partial precondition" or "Write <output> as". The value "(none)" clears an optional input.
const root = paneOf('Workflow');
const lab = (e) => (e.closest('label')?.textContent || e.previousElementSibling?.textContent || (e.id && document.querySelector('label[for="' + e.id + '"]')?.textContent) || '').trim().replace(/\s+/g, ' ');
const did = {};
// start from an empty chain
for (let i = 0; i < 40; i++) { const rm = root.querySelector('.workflow-step .workflow-step-ctrls button[title^="Remove"]'); if (!rm) break; rm.click(); await sleep(150); }
const addSel = [...root.querySelectorAll('select')].find((s) => [...s.options].some((o) => o.value === 'vsh_gr'));
for (const st of STEPS) { setVal(addSel, st.module); await sleep(200); byText('button', '+ Add step', root).click(); await sleep(400); }
const stepEls = () => [...root.querySelectorAll('.workflow-step')];
for (let i = 0; i < STEPS.length; i++) {
  const el = stepEls()[i];
  if (!el.querySelector('.workflow-step-editor')) { el.querySelector('.workflow-step-ctrls button[title^="Edit parameters"]').click(); await sleep(600); }
  const rows = [...stepEls()[i].querySelectorAll('.workflow-editor-row')];
  for (const [key, value] of Object.entries(STEPS[i].set)) {
    const row = rows.find((r) => r.innerText.trim().replace(/\s+/g, ' ').startsWith(key + ' ') || r.innerText.trim().replace(/\s+/g, ' ') === key);
    const ctl = row && row.querySelector('select, input');
    if (!ctl) { did[i + ':' + key] = 'no row'; continue; }
    let r;
    if (ctl.tagName === 'SELECT' && value === '(none)') { ctl.value = ''; ctl.dispatchEvent(new Event('change', { bubbles: true })); r = ctl.value === '' ? 'ok' : 'not cleared'; }
    else r = setVal(ctl, value);
    if (r !== 'ok') did[i + ':' + key] = r;
    await sleep(120);
  }
}
await sleep(400);
did.badges = stepEls().map((s) => s.querySelector('.workflow-step-head').innerText.replace(/\s+/g, ' '));
// the run's own settings
// SCOPE is "All", or the list of wells to tick in the Custom checklist.
if (typeof SCOPE === 'undefined' || SCOPE === 'All') { byText('.seg-opt, button', 'All', root).click(); await sleep(300); }
else {
  byText('.seg-opt, button', 'Custom\u2026', root).click(); await sleep(600);
  for (const c of root.querySelectorAll('.well-scope input[type=checkbox]')) {
    const name = (c.closest('label')?.textContent || c.parentElement.textContent).trim().split(/\s/)[0];
    if (c.checked !== SCOPE.includes(name)) { c.click(); await sleep(120); }
  }
  did.scope = root.querySelector('.well-scope').innerText.replace(/\s+/g, ' ').slice(-60);
}
const inSet = [...root.querySelectorAll('select')].find((s) => lab(s).startsWith('Input log set'));
did.input = setVal(inSet, 'LQC');
const inp = (start) => [...root.querySelectorAll('input, textarea')].find((x) => lab(x).startsWith(start) || (x.placeholder || '').startsWith(start));
did.output = setVal(inp('Output log set'), 'GUIDE');
did.operator = setVal(inp('Session operator'), 'guide');
did.source = setVal(inp('Method, study or other reference'), SOURCE);
did.name = setVal(inp('Save as') || inp('workflow name'), NAME);
await sleep(300);
byText('button', 'Save', root).click(); await sleep(1500);
did.saved = status();
if (typeof RUN === 'undefined' || RUN) {
  byText('button', 'Run chain', root).click();
  let line = '';
  for (let i = 0; i < 900; i++) { await sleep(1000); line = root.querySelector('.workflow-status')?.innerText || ''; if (/^Done|fail|refus|cancel|did not run|Enter /i.test(line.trim())) break; }
  await sleep(1500);
  did.line = (root.querySelector('.workflow-status')?.innerText || '').replace(/\s+/g, ' ').slice(0, 600);
}
did.status = status();
return did;
