// Dependency-free driver for a sandboxed SandiBumi debug exe over the WebView2 debug port.
// usage from another script: import { connect } from "./cdp.mjs"; const sb = await connect();
const PORT = process.env.SB_CDP_PORT || "9225";

export async function connect() {
  const list = await (await fetch(`http://127.0.0.1:${PORT}/json/list`)).json();
  const page = list.find((t) => t.type === "page" && (String(t.url).startsWith("http://localhost:1420") || String(t.url).includes("tauri.localhost")));
  if (!page) throw new Error("no SandiBumi page on the debug port: " + JSON.stringify(list.map((t) => t.url)));
  const ws = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej; });
  let next = 1;
  const waiting = new Map();
  ws.onmessage = (ev) => {
    const msg = JSON.parse(ev.data);
    const w = waiting.get(msg.id);
    if (w) { waiting.delete(msg.id); w(msg); }
  };
  const send = (method, params = {}) => new Promise((res) => {
    const id = next++;
    waiting.set(id, res);
    ws.send(JSON.stringify({ id, method, params }));
  });
  // Evaluates an expression in the page; the expression must resolve to a JSON string.
  async function evalJson(expression) {
    const r = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    if (r.error) throw new Error("cdp: " + JSON.stringify(r.error));
    if (r.result.exceptionDetails) {
      throw new Error("page threw: " + JSON.stringify(r.result.exceptionDetails.exception?.description || r.result.exceptionDetails.text));
    }
    return JSON.parse(r.result.result.value);
  }
  const REPLACER = `(k, v) => v instanceof ArrayBuffer ? { __bytes: Array.from(new Uint8Array(v)) } : (ArrayBuffer.isView(v) ? { __bytes: Array.from(new Uint8Array(v.buffer, v.byteOffset, v.byteLength)) } : (typeof v === "number" && !Number.isFinite(v) ? null : v))`;
  // Calls a Tauri command. Throws on a command error unless soft=true, in which case {err} comes back.
  async function inv(cmd, args = {}, soft = false) {
    const expr = `window.__TAURI_INTERNALS__.invoke(${JSON.stringify(cmd)}, ${JSON.stringify(args)})`
      + `.then((r) => JSON.stringify({ ok: r === undefined ? null : r }, ${REPLACER}))`
      + `.catch((e) => JSON.stringify({ err: String((e && e.message) || e) }))`;
    const out = await evalJson(expr);
    if (out.err !== undefined) {
      if (soft) return out;
      throw new Error(`${cmd}: ${out.err}`);
    }
    return soft ? out : out.ok;
  }
  // Read-only SQL through the app's own query panel command; returns an array of row objects.
  // The app returns at most 5000 rows and says when it cut the result. A cut result is REFUSED
  // here: a comparison made on the first 5000 rows of a well looks exactly like one made on all of it. Read in pages (order by a key, "where key > last", limit 5000) or aggregate
  // in SQL; pass allowCut = true only where a sample of rows is what is wanted.
  async function sql(q, limit = 5000, allowCut = false) {
    const page = await inv("run_query", { sql: q, limit });
    if (page.truncated && !allowCut) throw new Error(`run_query cut this result at ${page.returned_rows} rows: read it in pages or aggregate in SQL -> ${q.slice(0, 160)}`);
    const cols = page.columns || page.column_names || [];
    return (page.rows || []).map((row) => Object.fromEntries(row.map((v, i) => [cols[i], v])));
  }
  return { inv, sql, evalJson, send, close: () => ws.close() };
}

import path from "node:path";
import { fileURLToPath } from "node:url";
export const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");
export const EXAMPLES = path.join(REPO, "dataset for test", "examples");
// The sandbox folder: the project the application has open must lie inside it, and the pictures
// are written to <sandbox>/shots. Nothing here ever touches a project outside that folder.
export const SANDBOX = process.env.GUIDE_SANDBOX ? path.resolve(process.env.GUIDE_SANDBOX) : null;
export async function sandboxOnly(sb) {
  if (!SANDBOX) { console.log("STOP: set GUIDE_SANDBOX to the sandbox folder"); process.exit(1); }
  const cur = (await sb.inv("current_project")).path;
  if (!path.resolve(cur).toLowerCase().startsWith(SANDBOX.toLowerCase() + path.sep)) { console.log("STOP: the open project is not in the sandbox:", cur); process.exit(1); }
  return cur;
}
