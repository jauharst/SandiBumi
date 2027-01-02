// Retakes a module chapter's pictures ("pane" before the run, "result" after it) in a sandboxed
// SandiBumi, through the pane itself: the chapter's values are typed into its fields and Run is
// pressed. See README.md. Writes to the sandbox project only.
// usage: GUIDE_SANDBOX=<folder> SB_CDP_PORT=<port> node capture.mjs <run list.json> [chapter] [--layouts]
//   --layouts  saves the run list's log layouts into the project and reloads the window (once per list)
import fs from "node:fs";
import path from "node:path";
import { connect, REPO, SANDBOX, sandboxOnly } from "./cdp.mjs";
const recipes = JSON.parse(fs.readFileSync(process.argv[2], "utf8"));
const ONLY = process.argv[3] && !process.argv[3].startsWith("--") ? process.argv[3] : "";
const LAYOUTS_ONLY = process.argv.includes("--layouts");
let sb = await connect();
const js = (body) => sb.evalJson(`(async () => JSON.stringify(await (async () => { ${body} })()))()`);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const shot = async (name) => { const s = await sb.send("Page.captureScreenshot", { format: "png" }); fs.writeFileSync(`${OUT}/${name}`, Buffer.from((s.result ?? s).data, "base64")); console.log("  written", name); };
await sandboxOnly(sb);
const OUT = path.join(SANDBOX, "shots").replace(/\\/g, "/");
fs.mkdirSync(OUT, { recursive: true });

if (LAYOUTS_ONLY) {
  for (const r of recipes) if (r.layout) console.log("layout", r.layout.name, JSON.stringify(await sb.inv("save_document", { docType: "layout", name: r.layout.name, json: JSON.stringify(r.layout) }, true)).slice(0, 60));
  await sb.send("Page.reload", { ignoreCache: true });
  sb.close();
  console.log("window reloaded");
  process.exit(0);
}

// The guide's pictures are 2880 x 1800: a 1440 x 900 window at twice the pixel density.
await sb.send("Emulation.setDeviceMetricsOverride", { width: 1440, height: 900, deviceScaleFactor: 2, mobile: false });
await js(`window.dispatchEvent(new Event('resize')); const ps = await import('/src/ui/paramSources.ts'); ps.setSourcesShown(false); if (!document.querySelector('#no-anim')) { const st = document.createElement('style'); st.id = 'no-anim'; st.textContent = '* { transition: none !important; animation: none !important; }'; document.head.appendChild(st); } return 1;`);

// Helpers that run in the page. PANE() is the open module pane's content root.
const PAGE = `
  const paneRoot = (title) => { const tab = [...document.querySelectorAll('.dv-tab')].find((t) => t.textContent.trim() === title); return tab ? tab.closest('.dv-groupview').querySelector('.dv-content-container') : null; };
  const control = (root, label) => { const l = [...root.querySelectorAll('label, .field-label')].find((e) => e.textContent.trim().toUpperCase().replace(/\\s*\\(OPTIONAL\\)$/, '') === label.toUpperCase()); if (!l) return null; return (l.htmlFor && document.getElementById(l.htmlFor)) || l.querySelector('input, select, textarea') || l.parentElement.querySelector('input, select, textarea'); };
  const setValue = (el, value) => {
    if (el.type === 'checkbox') { const want = value === true || value === 'true'; if (el.checked !== want) el.click(); return 'ok'; }
    if (el.tagName === 'SELECT') { const os = [...el.options]; const loose = os.find((o) => o.value === value || o.textContent.trim() === value || o.textContent.trim().startsWith(value)); const o = os.find((o) => o.value === value) || os.find((o) => o.textContent.trim() === value) || os.find((o) => o.textContent.trim().startsWith(value)); if (!o) return 'no option ' + value + ' in [' + os.map((o) => o.value).join(',') + ']'; el.value = o.value; el.dispatchEvent(new Event('change', { bubbles: true })); return o === loose ? 'ok' : 'ok (the first-match rule had picked ' + loose.value + ')'; }
    const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, String(value));
    el.dispatchEvent(new Event('input', { bubbles: true })); el.dispatchEvent(new Event('change', { bubbles: true })); return 'ok';
  };`;

const MODULE_TITLES = JSON.parse(fs.readFileSync(path.join(REPO, "docs", "generated", "module_manifests.json"), "utf8")).map((m) => m.title);
const results = [];
for (const r of recipes) {
  if (ONLY && r.chapter !== ONLY) continue;
  if (Array.isArray(r.pictures)) { const by = (role) => r.pictures.find((p) => p.role === role)?.file; r.others = r.pictures.filter((p) => p.role === 'other'); r.pictures = { pane: by('pane'), result: by('result') }; }
  console.log(`== ${r.chapter} (${r.title})`);
  // the well, the layout, the pane
  const opened = await js(PAGE + `
    const rows = [...document.querySelectorAll('.tree-well')]; const want = rows.find((x) => x.textContent.replace(/^[^A-Za-z0-9]+/, '').startsWith(${JSON.stringify((r.well || "SANDI-01") + " ")})) || rows.find((x) => x.textContent.includes(${JSON.stringify(r.well || "SANDI-01")})); if (want && !want.classList.contains('tree-selected')) want.click();
    await new Promise((x) => setTimeout(x, 900));
    const sel = document.querySelector('#layout-select');
    const listed = [...sel.options].some((o) => o.value === ${JSON.stringify(r.layout.name)});
    if (listed) { sel.value = ${JSON.stringify(r.layout.name)}; sel.dispatchEvent(new Event('change', { bubbles: true })); }
    await new Promise((x) => setTimeout(x, 1200));
    for (const t of [...document.querySelectorAll('.dv-tab')]) { const name = t.textContent.trim(); if (name !== ${JSON.stringify(r.title)} && ${JSON.stringify(MODULE_TITLES)}.includes(name)) { const x = t.querySelector('.dv-default-tab-action'); if (x) { x.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0 })); x.click(); } } }
    await new Promise((x) => setTimeout(x, 700));
    if (!paneRoot(${JSON.stringify(r.title)})) { const item = [...document.querySelectorAll('.ribbon-menu-item')].find((e) => e.textContent.trim() === ${JSON.stringify(r.title)}) || [...document.querySelectorAll('#advance-modules button')].find((e) => (e.title || '').startsWith(${JSON.stringify(r.title)})); if (!item) return { err: 'no ribbon item' }; const tabName = item.closest('#advance-modules') ? 'Advance' : 'Petrophysics'; const tab = [...document.querySelectorAll('.ribbon-tab')].find((t) => t.textContent.trim() === tabName); if (tab && !tab.classList.contains('active')) tab.click(); item.click(); await new Promise((x) => setTimeout(x, 2500)); }
    const root = paneRoot(${JSON.stringify(r.title)});
    if (!root) return { err: 'pane did not open' };
    // the composition every module picture has: Wells and Processing in front, the log at the chapter's depth scale
    const front = (title) => { const t = [...document.querySelectorAll('.dv-tab')].find((x) => x.textContent.trim() === title); if (t) { t.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0 })); t.click(); } return !!t; };
    front('Wells'); front('Processing');
    const reset = [...document.querySelectorAll('.logview-tools button')].find((b) => (b.title || '').startsWith('Reset view')); if (reset) reset.click();
    await new Promise((x) => setTimeout(x, 400));
    const sc = document.querySelector('.lv-scale'); if (sc) { sc.value = ${JSON.stringify(String(r.scale || 500))}; sc.dispatchEvent(new Event('change', { bubbles: true })); }
    await new Promise((x) => setTimeout(x, 400));
    // a picture at a larger scale than 1:500 starts at the reservoir, as the guide's pictures do
    // a field recipe names the top the picture starts at: choosing it in the Tops pane scrolls the log there
    // (a top that is already chosen is un-chosen by a click, so it is released first)
    const gotoTop = ${JSON.stringify(r.goto_top || "")};
    if (gotoTop) { const find = () => [...document.querySelectorAll('.top-node')].find((n) => n.querySelector('.top-name')?.textContent.trim() === gotoTop); if (find()?.classList.contains('top-selected')) { find().click(); await new Promise((x) => setTimeout(x, 500)); } const row = find(); if (row) row.click(); await new Promise((x) => setTimeout(x, 900)); }
    const topWanted = gotoTop ? null : ${JSON.stringify(r.top ?? ((r.scale || 500) < 500 ? 1511 : null))};
    if (topWanted !== null && sc) { const g = sc.closest('.dv-groupview'); const dy = (topWanted - 1499.5) * (3779.53 / ${JSON.stringify(r.scale || 500)}); for (const c of g.querySelectorAll('canvas')) c.dispatchEvent(new WheelEvent('wheel', { deltaY: dy, bubbles: true, cancelable: true })); }
    await new Promise((x) => setTimeout(x, 800));
    const done = {};
    for (const [label, value] of Object.entries(${JSON.stringify(r.fields)})) { const el = control(root, label); done[label] = el ? setValue(el, value) : 'no field'; }
    await new Promise((x) => setTimeout(x, 1500));
    root.scrollTop = 0; for (const sc of root.querySelectorAll('*')) if (sc.scrollTop > 0) sc.scrollTop = 0;
    return { layoutListed: listed, fields: done };`);
  console.log("  ", JSON.stringify(opened).slice(0, 600));
  if (opened.err) continue;
  // the left column (Wells, Tops, Processing) at the width the guide's pictures have
  const LEFT = 232;
  const sash = await js(`const g = [...document.querySelectorAll('.dv-groupview')].find((x) => [...x.querySelectorAll('.dv-tab')].some((t) => t.textContent.trim() === 'Wells')); if (!g) return null; const right = g.getBoundingClientRect().right; const s = [...document.querySelectorAll('.dv-sash')].map((e) => e.getBoundingClientRect()).filter((b) => b.height > 300 && b.width < 12 && Math.abs(b.left + b.width / 2 - right) < 12)[0]; return s ? { x: s.left + s.width / 2, y: s.top + s.height / 2, right } : { right };`);
  if (sash && sash.x && Math.abs(sash.right - (LEFT + 8)) > 4) {
    await sb.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: sash.x, y: sash.y });
    await sb.send("Input.dispatchMouseEvent", { type: "mousePressed", x: sash.x, y: sash.y, button: "left", clickCount: 1 });
    for (let i = 1; i <= 6; i++) await sb.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: sash.x + ((LEFT + 8 - sash.right) * i) / 6, y: sash.y, button: "left" });
    await sb.send("Input.dispatchMouseEvent", { type: "mouseReleased", x: sash.x + (LEFT + 8 - sash.right), y: sash.y, button: "left", clickCount: 1 });
    await sb.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 720, y: 892 });
    await sleep(500);
    console.log("   left column", Math.round(sash.right), "->", LEFT + 8);
  }
  await sleep(600);
  if (r.pictures.pane && !r.refused) await shot(r.pictures.pane);
  if (!r.pictures.result && !r.run && !r.refused) { results.push({ chapter: r.chapter, opened }); continue; }
  const ran = await js(PAGE + `
    const root = paneRoot(${JSON.stringify(r.title)});
    const run = [...root.querySelectorAll('button')].find((b) => b.textContent.trim().startsWith('Run '));
    if (!run) return { err: 'no run button' };
    run.click();
    let text = '';
    for (let i = 0; i < 120; i++) { await new Promise((x) => setTimeout(x, 500)); text = (root.querySelector('.modal-result')?.textContent || '').trim(); if (/clean|degraded|failed|refus|did not run|must be set|required|Error/i.test(text) && !/running/i.test(text)) break; }
    await new Promise((x) => setTimeout(x, 1500));
    const scroller = [root, ...root.querySelectorAll('*')].filter((e) => e.scrollHeight > e.clientHeight + 4 && getComputedStyle(e).overflowY !== 'visible').sort((a, b) => b.clientHeight - a.clientHeight)[0];
    if (scroller) scroller.scrollTop = scroller.scrollHeight;
    return { outcome: text.slice(0, ${r.refused ? 700 : 200}), dialog: document.querySelector('.modal-dialog .modal-head h3')?.textContent || null };`);
  console.log("  ", JSON.stringify(ran).slice(0, 400));
  await sleep(1200);
  if (r.refused) await shot(r.refused); else if (r.pictures.result) await shot(r.pictures.result);
  const want = (r.expect?.outcome || '').replace(/\s+/g, ' ').trim();
  const same = want ? ran.outcome?.replace(/\s+/g, ' ').startsWith(want) : null;
  console.log('  outcome', same === null ? 'NO EXPECTATION' : same ? 'MATCH' : 'DIFF  wanted: ' + want);
  const leak = await js(`const t = document.body.innerText; const m = t.match(/[A-Z]:\\\\[^\\n]{0,60}|Users\\\\[^\\n]{0,40}/); return m ? m[0] : null;`);
  if (leak) console.log('  PATH ON SCREEN:', leak);
  results.push({ chapter: r.chapter, opened, ran, same, others: (r.others || []).map((o) => o.file) });
}
fs.appendFileSync(`${OUT}/results.jsonl`, results.map((x) => JSON.stringify(x)).join('\n') + '\n');
sb.close();
