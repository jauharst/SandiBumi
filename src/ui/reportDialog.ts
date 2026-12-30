import { open, save } from "@tauri-apps/plugin-dialog";
import {
  exportReportBatch,
  exportReportDocx,
  exportReportDocxBatch,
  capabilityRefusal,
  exportReportPdf,
  listDocuments,
  listLayouts,
  renderReport,
  saveDocument,
  savePng,
  type CompositeResult,
  type Layout,
  type MethodRow,
  type PageSize,
  type ReportSpec,
  type WellSummary,
} from "../ipc";
import { appState, bumpDataVersion } from "../state";
import type { WellPaneContext } from "./workspace";
import { loadCutoffDefaults } from "./cutoffs";
import { buildLogSetPicker } from "./logSetPicker";
import { formRow } from "./modal";
import { PARAM_SOURCE_TOPICS, withParamSources } from "./paramSources";
import { buildWellScope } from "./wellScope";
import { requestRunCustody } from "./runCustody";
import { setFace } from "./icons";

const TEMPLATE_DOC_TYPE = "report_template";
const TEMPLATE_NAME = "default";

/** Serializes methodology rows to the editable "Parameter | Method | Remarks" lines. */
function rowsToText(rows: MethodRow[]): string {
  return rows.map((r) => `${r.parameter} | ${r.method} | ${r.remarks}`).join("\n");
}

function textToRows(text: string): MethodRow[] {
  return text
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => l.length > 0)
    .map((l) => {
      const [parameter = "", method = "", ...rest] = l.split("|").map((s) => s.trim());
      return { parameter, method, remarks: rest.join(" | ") };
    });
}

/** Report generator (Phase 8b): cover + methodology table + zone parameters +
 *  pay summary + composite pages → one PDF, previewed page by page. The methodology
 *  table is editable and persists as a `report_template` document.
 *  Hosted as a dock pane (workspace component "report") that follows the selected
 *  well, not a popup. */
export async function buildReportContent(
  well: WellSummary,
  setStatus: (text: string) => void,
  pane?: WellPaneContext,
): Promise<{ el: HTMLElement; dispose?: () => void }> {
  const builtins = await listLayouts().catch(() => [] as Layout[]);
  const active = appState.activeLayout.get();
  const layouts: Layout[] = [...builtins];
  if (active && !layouts.some((l) => l.name === active.name)) layouts.unshift(active);
  // Batch export runs over the scope selector (group / ★ pinned / selection / all); the single
  // Render/PDF/PNG buttons still target this pane's own well. The Batch button's count tracks
  // the live scope.
  const scope = await buildWellScope({
    onChange: (ids) => {
      batchBtn.textContent = `Batch (${ids.length} wells)…`;
    },
  });

  const content = document.createElement("div");
  content.className = "report-pane";

  const titleIn = document.createElement("input");
  titleIn.className = "form-control";
  titleIn.value = `Petrophysical Evaluation — ${well.field_name ?? well.well_name}`;
  const authorIn = document.createElement("input");
  authorIn.className = "form-control";
  authorIn.placeholder = "optional";

  const layoutSel = document.createElement("select");
  layoutSel.className = "form-control";
  for (const l of layouts) {
    const o = document.createElement("option");
    o.value = l.name;
    o.textContent = l.name;
    layoutSel.appendChild(o);
  }
  if (active) layoutSel.value = active.name;

  const scaleSel = document.createElement("select");
  scaleSel.className = "form-control";
  for (const sc of [200, 500, 1000]) {
    const o = document.createElement("option");
    o.value = String(sc);
    o.textContent = `1:${sc}`;
    if (sc === 500) o.selected = true;
    scaleSel.appendChild(o);
  }
  const pageSel = document.createElement("select");
  pageSel.className = "form-control";
  for (const [val, label] of [
    ["a4", "A4 (210×297)"],
    ["a3", "A3 (297×420)"],
    ["letter", "Letter (216×279)"],
  ] as const) {
    const o = document.createElement("option");
    o.value = val;
    o.textContent = label;
    pageSel.appendChild(o);
  }
  const scalePageWrap = document.createElement("div");
  scalePageWrap.style.display = "flex";
  scalePageWrap.style.gap = "6px";
  scalePageWrap.appendChild(scaleSel);
  scalePageWrap.appendChild(pageSel);

  // Cutoffs (pay-summary convention).
  const cutoffWrap = document.createElement("div");
  cutoffWrap.style.display = "flex";
  cutoffWrap.style.gap = "6px";
  const mkNum = (value: string, title: string): HTMLInputElement => {
    const el = document.createElement("input");
    el.type = "number";
    el.step = "any";
    el.className = "form-control";
    el.value = value;
    el.title = title;
    return el;
  };
  // Seed from the one shared cutoff source (saved project defaults → canonical fallback), so the
  // report opens with the same cutoffs as the pay summary, Monte Carlo and the cutoff editor.
  const cuts = await loadCutoffDefaults();
  const vshIn = mkNum(String(cuts.vsh_max), "VSH ≤ (sand)");
  const phieIn = mkNum(String(cuts.phie_min), "PHIE ≥ (reservoir)");
  const sweIn = mkNum(String(cuts.swe_max), "SWE ≤ (pay)");
  const permIn = mkNum(cuts.perm_min != null ? String(cuts.perm_min) : "", "PERM ≥ mD (optional)");
  permIn.placeholder = "PERM (off)";
  cutoffWrap.appendChild(withParamSources(vshIn, PARAM_SOURCE_TOPICS.cutoffVshMax));
  cutoffWrap.appendChild(withParamSources(phieIn, PARAM_SOURCE_TOPICS.cutoffPhieMin));
  cutoffWrap.appendChild(withParamSources(sweIn, PARAM_SOURCE_TOPICS.cutoffSweMax));
  cutoffWrap.appendChild(permIn);

  const tablesOnly = document.createElement("input");
  tablesOnly.type = "checkbox";

  // Methodology editor with template persistence.
  const methodTa = document.createElement("textarea");
  methodTa.className = "form-control";
  methodTa.rows = 6;
  methodTa.placeholder = "One row per line: Parameter | Method | Remarks\n(blank = built-in default template)";
  methodTa.classList.add("mono-input");
  try {
    const docs = await listDocuments(TEMPLATE_DOC_TYPE);
    const tpl = docs.find((d) => d.name === TEMPLATE_NAME);
    if (tpl) methodTa.value = rowsToText(JSON.parse(tpl.json) as MethodRow[]);
  } catch {
    /* no template yet */
  }
  const saveTplBtn = document.createElement("button");
  saveTplBtn.className = "btn";
  saveTplBtn.textContent = "Save Template";
  saveTplBtn.addEventListener("click", async () => {
    try {
      await saveDocument(TEMPLATE_DOC_TYPE, TEMPLATE_NAME, JSON.stringify(textToRows(methodTa.value)));
      status.textContent = "Methodology template saved.";
    } catch (err) {
      status.textContent = `Template save failed: ${err}`;
    }
  });

  content.appendChild(formRow("Study title", titleIn));
  content.appendChild(formRow("Prepared by", authorIn));
  content.appendChild(formRow("Layout", layoutSel));
  content.appendChild(formRow("Scale / page", scalePageWrap));
  content.appendChild(formRow("Cutoffs VSH/PHIE/SWE/PERM", cutoffWrap, "Pay summary flags: VSH ≤, PHIE ≥, SWE ≤, PERM ≥ (blank = off)"));
  content.appendChild(formRow("Tables only (no composite)", tablesOnly));

  // --- Input log set (`logSetPicker.ts`). A client report that cannot name the version of the
  // interpretation it quotes is a report nobody can reproduce.
  const setPicker = buildLogSetPicker({ write: false });
  for (const row of setPicker.rows) content.appendChild(row);

  content.appendChild(formRow("Methodology table", methodTa, "Parameter | Method | Remarks per line; blank = default"));

  // Scope for the Batch export below (Render/PDF/PNG act on this pane's single well).
  content.appendChild(scope.el);

  const btnRow = document.createElement("div");
  btnRow.className = "pick-row";
  const renderBtn = document.createElement("button");
  renderBtn.className = "btn btn-accent";
  renderBtn.textContent = "Render";
  const pdfBtn = document.createElement("button");
  pdfBtn.className = "btn";
  pdfBtn.textContent = "Save PDF…";
  pdfBtn.disabled = true;
  const pngBtn = document.createElement("button");
  pngBtn.className = "btn";
  pngBtn.textContent = "Save PNG (page)…";
  pngBtn.disabled = true;
  // The Word twin needs no Render first: it carries no composite pages, only the tables, so
  // there is nothing to preview that the pane is not already showing.
  const docxBtn = document.createElement("button");
  docxBtn.className = "btn";
  docxBtn.textContent = "Save Word…";
  docxBtn.title =
    "Editable .docx twin: cover, methodology, zone parameters and pay summary. The composite log pages stay in the PDF — they are drawn at a true print scale, which a resized picture would silently break.";
  const batchBtn = document.createElement("button");
  batchBtn.className = "btn";
  batchBtn.textContent = `Batch (${scope.getWellIds().length} wells)…`;
  const batchFmt = document.createElement("select");
  batchFmt.className = "form-control";
  batchFmt.title = "What the Batch button writes, one file per well";
  for (const [value, label] of [["pdf", "as PDF"], ["docx", "as Word"]] as const) {
    const o = document.createElement("option");
    o.value = value;
    o.textContent = label;
    batchFmt.appendChild(o);
  }
  btnRow.appendChild(renderBtn);
  btnRow.appendChild(pdfBtn);
  btnRow.appendChild(docxBtn);
  btnRow.appendChild(pngBtn);
  btnRow.appendChild(saveTplBtn);
  btnRow.appendChild(batchBtn);
  btnRow.appendChild(batchFmt);
  content.appendChild(btnRow);

  const status = document.createElement("div");
  status.className = "modal-result";
  content.appendChild(status);

  const nav = document.createElement("div");
  nav.className = "pick-row";
  nav.style.display = "none";
  const prevBtn = document.createElement("button");
  prevBtn.className = "ribbon-stepbtn";
  setFace(prevBtn, "icon:prev");
  prevBtn.title = "Previous page";
  const pageLabel = document.createElement("span");
  pageLabel.className = "pick-label";
  const nextBtn = document.createElement("button");
  nextBtn.className = "ribbon-stepbtn";
  setFace(nextBtn, "icon:next");
  nextBtn.title = "Next page";
  nav.appendChild(prevBtn);
  nav.appendChild(pageLabel);
  nav.appendChild(nextBtn);
  content.appendChild(nav);

  const preview = document.createElement("div");
  preview.className = "composite-preview";
  content.appendChild(preview);

  let result: CompositeResult | null = null;
  let pageIdx = 0;

  const buildSpec = (): ReportSpec | string => {
    const layout = layouts.find((l) => l.name === layoutSel.value);
    if (!layout) return "No layout selected.";
    // SB-CUT-019: a cut-off carries the unit it was entered in; a blank box is ABSENT, which the
    // report prints as "unfiltered" rather than as a number that was never applied.
    const cutOf = (i: HTMLInputElement, unit: string) => {
      if (i.value.trim() === "") return null;
      const v = Number(i.value);
      return Number.isFinite(v) ? { value: v, unit } : undefined;
    };
    const vsh = cutOf(vshIn, "v/v");
    const phie = cutOf(phieIn, "v/v");
    const swe = cutOf(sweIn, "v/v");
    const perm = cutOf(permIn, "mD");
    if ([vsh, phie, swe, perm].some((c) => c === undefined)) {
      return "Cutoffs must be numbers, or blank to leave that property unfiltered.";
    }
    return {
      composite: {
        well_id: well.well_id,
        layout,
        depth_top: null,
        depth_bottom: null,
        scale: Number(scaleSel.value),
        page_size: pageSel.value as PageSize,
        temp_display: appState.displayTempUnit.get(),
      },
      title: titleIn.value.trim() || "Petrophysical Evaluation",
      author: authorIn.value.trim(),
      methodology: textToRows(methodTa.value),
      vsh_max: vsh ?? null,
      phie_min: phie ?? null,
      swe_max: swe ?? null,
      perm_min: perm ?? null,
      input_set: setPicker.inputSet(),
      tables_only: tablesOnly.checked,
    };
  };

  const showPage = () => {
    if (!result) return;
    preview.innerHTML = result.pages[pageIdx].svg;
    const svgEl = preview.querySelector("svg");
    if (svgEl) {
      svgEl.removeAttribute("width");
      svgEl.setAttribute("height", "auto");
      (svgEl as SVGElement).style.width = "100%";
      (svgEl as SVGElement).style.height = "auto";
      (svgEl as SVGElement).style.border = "1px solid var(--border, #ccc)";
    }
    pageLabel.textContent = `Page ${pageIdx + 1} / ${result.pages.length}`;
    prevBtn.disabled = pageIdx === 0;
    nextBtn.disabled = pageIdx === result.pages.length - 1;
  };

  prevBtn.addEventListener("click", () => {
    if (pageIdx > 0) {
      pageIdx--;
      showPage();
    }
  });
  nextBtn.addEventListener("click", () => {
    if (result && pageIdx < result.pages.length - 1) {
      pageIdx++;
      showPage();
    }
  });

  renderBtn.addEventListener("click", async () => {
    const spec = buildSpec();
    if (typeof spec === "string") {
      status.textContent = spec;
      return;
    }
    const custody = await requestRunCustody("render the report and compute its pay-summary flags");
    if (!custody) {
      status.textContent = "Report render cancelled — run custody was not supplied.";
      return;
    }
    spec.custody = custody;
    renderBtn.disabled = true;
    status.textContent = "Rendering report…";
    try {
      result = await renderReport(spec);
      pageIdx = 0;
      nav.style.display = result.pages.length > 1 ? "flex" : "none";
      pdfBtn.disabled = false;
      pngBtn.disabled = false;
      status.textContent = `${result.well_name}: ${result.pages.length} report page(s).`;
      showPage();
      // Rendering a report writes FLAG_SAND/RESERVOIR/PAY in place (its pay-summary pass), so
      // refresh any open plots/log views showing those flag curves — but keep THIS pane: a
      // rebuild would destroy the preview just drawn and reset the form (the latch is one-shot,
      // consumed synchronously by the bump below).
      pane?.suppressNextDataRebuild();
      bumpDataVersion();
    } catch (err) {
      status.textContent = `Render failed: ${err}`;
      result = null;
      pdfBtn.disabled = true;
      pngBtn.disabled = true;
    } finally {
      renderBtn.disabled = false;
    }
  });

  pdfBtn.addEventListener("click", async () => {
    const spec = buildSpec();
    if (typeof spec === "string") {
      status.textContent = spec;
      return;
    }
    let dest: string | null;
    try {
      dest = await save({
        defaultPath: `${well.well_name}_report.pdf`,
        filters: [{ name: "PDF", extensions: ["pdf"] }],
      });
    } catch (err) {
      status.textContent = `Save dialog unavailable: ${err}`;
      return;
    }
    if (!dest) return;
    const custody = await requestRunCustody("export the PDF and compute its pay-summary flags");
    if (!custody) {
      status.textContent = "PDF export cancelled — run custody was not supplied.";
      return;
    }
    spec.custody = custody;
    pdfBtn.disabled = true;
    status.textContent = "Writing PDF…";
    try {
      const path = await exportReportPdf(spec, dest);
      status.textContent = `Wrote ${path.split(/[\\/]/).pop()}`;
      setStatus(`Report PDF exported for ${well.well_name}.`);
      pane?.suppressNextDataRebuild(); // keep this pane's preview/form through its own bump
      bumpDataVersion(); // the export's pay-summary pass writes FLAG curves in place

    } catch (err) {
      status.textContent = `Report export failed: ${err}`;
    } finally {
      pdfBtn.disabled = false;
    }
  });

  /** The Word twin is written by python-docx. Asked before any file or folder dialog opens, so a
   *  missing package is refused by name with the command that installs it (SB-INS-006), never
   *  after the user has already chosen where the document goes. Empty when it can run. */
  const wordRefusal = async (): Promise<string> => {
    status.textContent = "Checking python-docx…";
    docxBtn.disabled = batchBtn.disabled = true;
    const refusal = await capabilityRefusal("document_export");
    docxBtn.disabled = batchBtn.disabled = false;
    status.textContent = "";
    return refusal;
  };

  docxBtn.addEventListener("click", async () => {
    const spec = buildSpec();
    if (typeof spec === "string") {
      status.textContent = spec;
      return;
    }
    const refusal = await wordRefusal();
    if (refusal) {
      status.textContent = refusal;
      return;
    }
    let dest: string | null;
    try {
      dest = await save({
        defaultPath: `${well.well_name}_report.docx`,
        filters: [{ name: "Word document", extensions: ["docx"] }],
      });
    } catch (err) {
      status.textContent = `Save dialog unavailable: ${err}`;
      return;
    }
    if (!dest) return;
    docxBtn.disabled = true;
    status.textContent = "Writing Word document…";
    try {
      const path = await exportReportDocx(spec, dest);
      status.textContent = `Wrote ${path.split(/[\\/]/).pop()}`;
      setStatus(`Report Word document exported for ${well.well_name}.`);
      // No bumpDataVersion: unlike the PDF path this export writes nothing back to the project.
    } catch (err) {
      status.textContent = `Word export failed: ${err}`;
    } finally {
      docxBtn.disabled = false;
    }
  });

  // PNG of the CURRENT preview page, rasterized at ~150 dpi for slides.
  pngBtn.addEventListener("click", async () => {
    if (!result) return;
    let dest: string | null;
    try {
      dest = await save({
        defaultPath: `${well.well_name}_report_p${pageIdx + 1}.png`,
        filters: [{ name: "PNG", extensions: ["png"] }],
      });
    } catch (err) {
      status.textContent = `Save dialog unavailable: ${err}`;
      return;
    }
    if (!dest) return;
    pngBtn.disabled = true;
    status.textContent = "Rasterizing PNG…";
    try {
      const pxPerMm = 150 / 25.4;
      const w = Math.round(result.page_width_mm * pxPerMm);
      const h = Math.round(result.page_height_mm * pxPerMm);
      const img = new Image();
      const svgBlob = new Blob([result.pages[pageIdx].svg], { type: "image/svg+xml" });
      const url = URL.createObjectURL(svgBlob);
      await new Promise<void>((resolve, reject) => {
        img.onload = () => resolve();
        img.onerror = () => reject(new Error("SVG rasterization failed"));
        img.src = url;
      });
      const canvas = document.createElement("canvas");
      canvas.width = w;
      canvas.height = h;
      const g = canvas.getContext("2d");
      if (!g) throw new Error("no 2d context");
      g.fillStyle = "#ffffff";
      g.fillRect(0, 0, w, h);
      g.drawImage(img, 0, 0, w, h);
      URL.revokeObjectURL(url);
      const base64 = canvas.toDataURL("image/png").split(",")[1];
      const path = await savePng(dest, base64, { wellIds: [well.well_id] });
      status.textContent = `Wrote ${path.split(/[\\/]/).pop()}`;
      setStatus(`Report page PNG exported for ${well.well_name}.`);
    } catch (err) {
      status.textContent = `PNG export failed: ${err}`;
    } finally {
      pngBtn.disabled = false;
    }
  });

  batchBtn.addEventListener("click", async () => {
    const spec = buildSpec();
    if (typeof spec === "string") {
      status.textContent = spec;
      return;
    }
    const wellIds = scope.getWellIds();
    if (wellIds.length === 0) {
      status.textContent = "No wells in scope — pick a group, pin/select wells, or choose All.";
      return;
    }
    if (batchFmt.value === "docx") {
      const refusal = await wordRefusal();
      if (refusal) {
        status.textContent = refusal;
        return;
      }
    }
    let dir: string | null;
    try {
      const picked = await open({ directory: true, multiple: false });
      dir = typeof picked === "string" ? picked : null;
    } catch (err) {
      status.textContent = `Folder dialog unavailable: ${err}`;
      return;
    }
    if (!dir) return;
    const asWord = batchFmt.value === "docx";
    if (!asWord) {
      const custody = await requestRunCustody(
        `export ${wellIds.length} PDF report(s) and compute their pay-summary flags`,
      );
      if (!custody) {
        status.textContent = "Batch PDF export cancelled — run custody was not supplied.";
        return;
      }
      spec.custody = custody;
    }
    batchBtn.disabled = true;
    status.textContent = `Exporting ${wellIds.length} ${asWord ? "Word document" : "report"}(s)…`;
    try {
      const paths = asWord
        ? await exportReportDocxBatch(spec, scope.backend(), dir)
        : await exportReportBatch(spec, scope.backend(), dir);
      status.textContent = `Wrote ${paths.length} report ${asWord ? "Word document" : "PDF"}(s) to ${dir}`;
      setStatus(`Batch report export: ${paths.length} well(s).`);
      // Only the PDF path writes FLAG curves per well; the Word path exports without touching
      // the project, so there is nothing for open views to refresh.
      if (!asWord) {
        pane?.suppressNextDataRebuild(); // keep this pane's form through its own bump
        bumpDataVersion();
      }
    } catch (err) {
      status.textContent = `Batch export: ${err}`;
    } finally {
      batchBtn.disabled = false;
    }
  });

  return { el: content, dispose: () => scope.dispose() };
}
