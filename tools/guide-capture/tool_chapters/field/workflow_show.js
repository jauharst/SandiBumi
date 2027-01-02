// tool_workflow_builder pictures. MODE "chain": every step editor closed, the pane scrolled to
// its top. MODE "params": Sources on, the editor of step STEP open and the catalogue of the
// parameter PARAM expanded.
const root = paneOf('Workflow');
front('Workflow'); await sleep(300);
const steps = () => [...root.querySelectorAll('.workflow-step')];
const gear = (el) => el.querySelector('.workflow-step-ctrls button[title^="Edit parameters"]');
const ps = await import('/src/ui/paramSources.ts');
for (const el of steps()) if (el.querySelector('.workflow-step-editor')) { gear(el).click(); await sleep(250); }
const scroller = [...document.querySelectorAll('*')].filter((e) => e.contains(root) && e.scrollHeight > e.clientHeight + 4 && getComputedStyle(e).overflowY !== 'visible').pop() || root;
if (MODE === 'chain') { ps.setSourcesShown(false); ps.applySourcesShown?.(); scroller.scrollTop = 0; await sleep(400); return { heads: steps().map((s) => s.querySelector('.workflow-step-head').innerText.replace(/\s+/g, ' ')), line: root.querySelector('.workflow-status')?.innerText, status: status() }; }
ps.setSourcesShown(true); ps.applySourcesShown?.(); await sleep(200);
gear(steps()[STEP]).click();
// the step list is drawn again when an editor opens, so the step is looked up afresh
for (let i = 0; i < 20 && !steps()[STEP].querySelector('.workflow-step-editor'); i++) await sleep(200);
const el = steps()[STEP];
const row = [...el.querySelectorAll('.workflow-editor-row')].find((r) => r.querySelector('label')?.textContent.trim() === PARAM);
// the catalogue is loaded after the editor is drawn
for (let i = 0; i < 25 && row && !row.querySelector('.param-sources-head'); i++) await sleep(200);
const chip = row && row.querySelector('.param-sources-head');
const out = { value: row ? row.querySelector('input')?.value : null, row: row ? row.innerText.replace(/\s+/g, ' ').slice(0, 200) : null, chip: chip ? chip.innerText.trim().slice(0, 80) : null };
if (chip) { chip.click(); await sleep(600); }
if (row) { row.scrollIntoView({ block: 'center' }); await sleep(400); }
const src = row && row.querySelector('.param-sources');
out.catalogue = src ? src.innerText.replace(/\s+/g, ' ').slice(0, 900) : null;
out.sources = [...el.querySelectorAll('.param-sources')].length;
return out;
