// Runs one page script in the sandboxed application and optionally takes a picture. It is how
// a picture that is not "a module pane before and after its run" is retaken: each step of such
// a picture is a short script (see first_hour/).
// usage: GUIDE_SANDBOX=<folder> SB_CDP_PORT=<port> node page.mjs <script.js | -e "body"> [options]
//   the script is the BODY of an async function; what it returns is printed as JSON. It may use
//   the helpers below (front, closeTab, paneOf, ribbonTab, byText, setVal, inv, openRight, tabs, status)
//   and two constants: EXAMPLES (the example data folder) and SANDBOX (the sandbox folder),
//   both ending in a separator.
//   --size   sets the guide's window (1440 x 900 at twice the density), Sources off, no animation.
//            The size lasts only for this call, so every call that takes a picture passes it.
//   --sash "<tab title>:<left|right|top>:<css px>"  drags that pane's edge to the position
//   --shot <name.png>  writes <sandbox>/shots/<name> after the script, and reports a drive path on screen
//   --peek   writes a small jpeg to <sandbox>/shots/_now.jpg after the script
// Unlike capture.mjs it does not refuse a project outside the sandbox before the script runs,
// because a step may be the one that creates the sandbox project; it refuses to take a picture of one.
import fs from "node:fs";
import path from "node:path";
import { connect, EXAMPLES, SANDBOX } from "./cdp.mjs";
if (!SANDBOX) { console.log("STOP: set GUIDE_SANDBOX to the sandbox folder"); process.exit(1); }
const OUT = path.join(SANDBOX, "shots").replace(/\\/g, "/");
const a = process.argv.slice(2);
const ei = a.indexOf("-e");
const body = ei >= 0 ? a[ei + 1] : fs.readFileSync(a.find((x, i) => x.endsWith(".js") && a[i - 1] !== "--shot"), "utf8");
const opt = (k) => { const i = a.indexOf(k); return i < 0 ? null : (a[i + 1] && !a[i + 1].startsWith("--") ? a[i + 1] : true); };
const sb = await connect();
const js = (b) => sb.evalJson(`(async () => JSON.stringify((await (async () => { ${b} })()) ?? null))()`);
if (opt("--size")) {
  await sb.send("Emulation.setDeviceMetricsOverride", { width: 1440, height: 900, deviceScaleFactor: 2, mobile: false });
  await js(`window.dispatchEvent(new Event('resize')); const ps = await import('/src/ui/paramSources.ts'); ps.setSourcesShown(false); if (!document.querySelector('#no-anim')) { const st = document.createElement('style'); st.id = 'no-anim'; st.textContent = '* { transition: none !important; animation: none !important; }'; document.head.appendChild(st); } return 1;`);
}
const HELP = `
  const EXAMPLES = ${JSON.stringify(EXAMPLES + path.sep)};
  const SANDBOX = ${JSON.stringify(SANDBOX + path.sep)};
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const tabEl = (title) => [...document.querySelectorAll('.dv-tab')].find((t) => t.textContent.trim() === title || t.textContent.trim().startsWith(title));
  const front = (title) => { const t = tabEl(title); if (t) { t.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0 })); t.click(); } return !!t; };
  const closeTab = (title) => { const t = tabEl(title); const x = t && t.querySelector('.dv-default-tab-action'); if (x) { x.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0 })); x.click(); } return !!x; };
  const paneOf = (title) => { const t = tabEl(title); return t ? t.closest('.dv-groupview').querySelector('.dv-content-container') : null; };
  const ribbonTab = (name) => { const t = [...document.querySelectorAll('.ribbon-tab')].find((x) => x.textContent.trim() === name); if (t && !t.classList.contains('active')) t.click(); return !!t; };
  const byText = (sel, text, root = document) => [...root.querySelectorAll(sel)].find((e) => e.textContent.trim() === text) || [...root.querySelectorAll(sel)].find((e) => e.textContent.trim().startsWith(text));
  const setVal = (el, value) => { if (el.tagName === 'SELECT') { const o = [...el.options].find((o) => o.value === value) || [...el.options].find((o) => o.textContent.trim() === value) || [...el.options].find((o) => o.textContent.trim().startsWith(value)); if (!o) return 'no option ' + value + ' in [' + [...el.options].map((o) => o.textContent.trim()).join(' | ') + ']'; el.value = o.value; el.dispatchEvent(new Event('change', { bubbles: true })); return 'ok'; } if (el.type === 'checkbox') { if (el.checked !== !!value) el.click(); return 'ok'; } const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype; Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, String(value)); el.dispatchEvent(new Event('input', { bubbles: true })); el.dispatchEvent(new Event('change', { bubbles: true })); return 'ok'; };
  const inv = (cmd, args) => window.__TAURI_INTERNALS__.invoke(cmd, args || {});
  const openRight = async (open, wait = 3000) => { for (const g of [...document.querySelectorAll('.dv-groupview')].filter((x) => x.querySelectorAll('.dv-tab').length === 0)) { const c = [...g.querySelectorAll('[title]')].find((b) => (b.title || '').startsWith('Close this window')); if (c) c.click(); await sleep(400); } if (!tabEl('Inspector')) { ribbonTab('Data'); [...document.querySelectorAll('#ribbon-panel-data button')].find((x) => x.textContent.trim() === 'Curve Catalog').click(); await sleep(2500); } front('Processing'); front('Inspector'); await sleep(300); await open(); await sleep(wait); closeTab('Inspector'); await sleep(600); };
  const tabs = () => [...document.querySelectorAll('.dv-tab')].map((t) => t.textContent.trim());
  const status = () => (document.querySelector('#status-bar')?.textContent || '').trim().slice(0, 200);
`;
try {
  const out = await js(HELP + body);
  console.log(typeof out === "string" ? out : JSON.stringify(out, null, 1).slice(0, 6000));
} catch (e) { console.log("ERR", String(e.message || e).slice(0, 1500)); }
await new Promise((r) => setTimeout(r, 700));
// --sash "<tab title>:<edge>:<css px>" drags the vertical sash at that pane's left or right edge to x
for (let i = 0; i < a.length; i++) if (a[i] === "--sash") {
  const [title, edge, px] = a[i + 1].split(":");
  const want = Number(px);
  if (edge === "top") {
    const h = await js(`const g = [...document.querySelectorAll('.dv-groupview')].find((x) => [...x.querySelectorAll('.dv-tab')].some((t) => t.textContent.trim().startsWith(${JSON.stringify(title)}))); if (!g) return null; const r = g.getBoundingClientRect(); const b = [...document.querySelectorAll('.dv-sash')].map((e) => e.getBoundingClientRect()).filter((b) => b.width > 100 && b.height < 12 && Math.abs(b.top + b.height / 2 - r.top) < 14 && b.left < r.right && b.right > r.left)[0]; return b ? { x: b.left + b.width / 2, y: b.top + b.height / 2, at: r.top } : { at: r.top };`);
    if (h && h.x) {
      const dy = want - h.at;
      await sb.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: h.x, y: h.y });
      await sb.send("Input.dispatchMouseEvent", { type: "mousePressed", x: h.x, y: h.y, button: "left", clickCount: 1 });
      for (let k = 1; k <= 6; k++) await sb.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: h.x, y: h.y + (dy * k) / 6, button: "left" });
      await sb.send("Input.dispatchMouseEvent", { type: "mouseReleased", x: h.x, y: h.y + dy, button: "left", clickCount: 1 });
      await sb.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 720, y: 892 });
      await new Promise((r) => setTimeout(r, 600));
      console.log("sash", title, "top", Math.round(h.at), "->", want);
    } else console.log("sash", title, "top: none found");
    continue;
  }
  const s = await js(`const g = [...document.querySelectorAll('.dv-groupview')].find((x) => [...x.querySelectorAll('.dv-tab')].some((t) => t.textContent.trim().startsWith(${JSON.stringify(title)}))); if (!g) return null; const r = g.getBoundingClientRect(); const at = ${JSON.stringify(edge)} === 'left' ? r.left : r.right; const b = [...document.querySelectorAll('.dv-sash')].map((e) => e.getBoundingClientRect()).filter((b) => b.height > 200 && b.width < 12 && Math.abs(b.left + b.width / 2 - at) < 14 && b.top < r.bottom && b.bottom > r.top)[0]; return b ? { x: b.left + b.width / 2, y: Math.max(b.top, r.top) + 60, at } : { at };`);
  if (s && s.x && Math.abs(s.at - want) > 3) {
    const dx = want - s.at;
    await sb.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: s.x, y: s.y });
    await sb.send("Input.dispatchMouseEvent", { type: "mousePressed", x: s.x, y: s.y, button: "left", clickCount: 1 });
    for (let k = 1; k <= 6; k++) await sb.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: s.x + (dx * k) / 6, y: s.y, button: "left" });
    await sb.send("Input.dispatchMouseEvent", { type: "mouseReleased", x: s.x + dx, y: s.y, button: "left", clickCount: 1 });
    await sb.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 720, y: 892 });
    await new Promise((r) => setTimeout(r, 600));
    console.log("sash", title, edge, Math.round(s.at), "->", want);
  } else console.log("sash", title, edge, s ? (s.x ? "already there" : "no sash found at " + Math.round(s.at)) : "no pane");
}
if (opt("--shot")) {
  const cur = (await sb.evalJson(`window.__TAURI_INTERNALS__.invoke('current_project').then((p) => JSON.stringify(p.path))`));
  if (!path.resolve(cur).toLowerCase().startsWith(SANDBOX.toLowerCase() + path.sep)) { console.log("STOP: the open project is not in the sandbox"); process.exit(1); }
  fs.mkdirSync(OUT, { recursive: true });
  const leak = await js(`const t = document.body.innerText; const m = t.match(/[A-Z]:\\\\[^\\n]{0,60}|Users\\\\[^\\n]{0,40}|[A-Z]:\\/[^\\n]{0,60}/); return m ? m[0] : null;`);
  if (leak) console.log("PATH ON SCREEN:", leak);
  const s = await sb.send("Page.captureScreenshot", { format: "png" });
  fs.writeFileSync(`${OUT}/${opt("--shot")}`, Buffer.from((s.result ?? s).data, "base64"));
  console.log("written", opt("--shot"));
}
if (opt("--peek")) {
  const s = await sb.send("Page.captureScreenshot", { format: "jpeg", quality: 55 });
  fs.writeFileSync(`${OUT}/_now.jpg`, Buffer.from((s.result ?? s).data, "base64"));
}
sb.close();
