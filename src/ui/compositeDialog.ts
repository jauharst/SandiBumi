import { save } from "@tauri-apps/plugin-dialog";
import {
  exportCompositePdf,
  exportCompositeSvg,
  listDocuments,
  listLayouts,
  renderComposite,
  saveDocument,
  type CompositeResult,
  type CompositeSpec,
  type Layout,
  type PageSize,
  type WellSummary,
} from "../ipc";
import { storedDepthLabel } from "../depthUnitPref";
import { appState } from "../state";
import { formRow } from "./modal";
import { setFace } from "./icons";

/** The project's print header, as `composite.rs` reads it (`PrintHeaderDoc`): three lines of
 *  text and up to two logos for the well block of a printed page. ONE document for the project. */
export interface PrintHeader {
  company: string;
  project: string;
  author: string;
  logos: { name: string; mime: string; width: number; height: number; data: string }[];
}
export const PRINT_HEADER_DOC = ["print_header", "default"] as const;
export const MAX_LOGOS = 2;
/** A stored logo is no taller than this: it prints about 15 mm tall, so more is only file size. */
const LOGO_MAX_PX = 360;

/** What a stored document says, with every missing part empty: a project that never set a
 *  header, and a document that cannot be read, give the empty header. */
export function readPrintHeader(json: string | null | undefined): PrintHeader {
  const text = (v: unknown): string => (typeof v === "string" ? v : "");
  try {
    const j = (json ? JSON.parse(json) : {}) as Record<string, unknown>;
    const logos = Array.isArray(j.logos) ? (j.logos as PrintHeader["logos"]) : [];
    return {
      company: text(j.company),
      project: text(j.project),
      author: text(j.author),
      logos: logos.filter((l) => l && typeof l.data === "string" && l.data.length > 0 && l.width > 0 && l.height > 0).slice(0, MAX_LOGOS),
    };
  } catch {
    return { company: "", project: "", author: "", logos: [] };
  }
}

/** The size a picture is stored at: its own proportions, no taller than the cap, never enlarged. */
export function logoSize(width: number, height: number): { width: number; height: number } {
  const k = Math.min(1, LOGO_MAX_PX / Math.max(1, height));
  return { width: Math.max(1, Math.round(width * k)), height: Math.max(1, Math.round(height * k)) };
}

/** A chosen picture as the JPEG the print carries. On white, because a JPEG has no transparency
 *  and a transparent logo would otherwise print on black; a JPEG, because it is the one format
 *  the PDF writer can carry. */
async function logoFromFile(file: File): Promise<PrintHeader["logos"][number]> {
  const bitmap = await createImageBitmap(file);
  const { width, height } = logoSize(bitmap.width, bitmap.height);
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("no drawing surface for the logo");
  ctx.fillStyle = "#ffffff";
  ctx.fillRect(0, 0, width, height);
  ctx.drawImage(bitmap, 0, 0, width, height);
  bitmap.close();
  const url = canvas.toDataURL("image/jpeg", 0.92);
  return { name: file.name, mime: "image/jpeg", width, height, data: url.slice(url.indexOf(",") + 1) };
}

/** Composite log deliverable: pick a layout, print scale, page size and depth
 *  window, preview the rendered vector pages, and export to SVG. The composite is
 *  rendered in Rust (`render_composite`) at a physically exact print scale.
 *  Hosted as a dock pane (workspace component "composite") that follows the
 *  selected well, not a popup. */
export async function buildCompositeContent(
  well: WellSummary,
  setStatus: (text: string) => void,
): Promise<{ el: HTMLElement; dispose?: () => void }> {
  // Layout choices: built-ins plus the currently active layout (deduped by name).
  const builtins = await listLayouts().catch(() => [] as Layout[]);
  const active = appState.activeLayout.get();
  const layouts: Layout[] = [...builtins];
  if (active && !layouts.some((l) => l.name === active.name)) layouts.unshift(active);

  const content = document.createElement("div");
  content.className = "composite-pane";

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

  const topIn = document.createElement("input");
  topIn.type = "number";
  topIn.step = "any";
  topIn.className = "form-control";
  topIn.placeholder = "full";
  const botIn = document.createElement("input");
  botIn.type = "number";
  botIn.step = "any";
  botIn.className = "form-control";
  botIn.placeholder = "full";
  const rangeWrap = document.createElement("div");
  rangeWrap.style.display = "flex";
  rangeWrap.style.gap = "6px";
  rangeWrap.appendChild(topIn);
  rangeWrap.appendChild(botIn);

  content.appendChild(formRow("Layout", layoutSel));
  content.appendChild(formRow("Print scale", scaleSel));
  content.appendChild(formRow("Page size", pageSel));
  // A print range is matched against the stored depth column, and the named print scale is
  // itself derived from the stored unit (`units::pxPerUnitAt1to1`), so this is project-native.
  content.appendChild(
    formRow(`Depth top / bottom (${storedDepthLabel()})`, rangeWrap, "Blank = full logged interval"),
  );

  // The page header: the project's own lines and logos for the well block. Kept with the
  // project, not with this pane, so every well and every later print carries the same head.
  const headerDocs = await listDocuments(PRINT_HEADER_DOC[0]).catch(() => []);
  const printHeader = readPrintHeader(headerDocs.find((d) => d.name === PRINT_HEADER_DOC[1])?.json);
  const headerBox = document.createElement("details");
  headerBox.className = "composite-header";
  const headerSummary = document.createElement("summary");
  headerSummary.textContent = "Page header";
  headerBox.appendChild(headerSummary);
  const saveHeader = async (): Promise<void> => {
    try {
      await saveDocument(PRINT_HEADER_DOC[0], PRINT_HEADER_DOC[1], JSON.stringify(printHeader));
      setStatus("Page header saved. Render again to see it.");
    } catch (e) {
      setStatus(`The page header was not saved: ${e}`);
    }
  };
  for (const [label, key] of [["Company", "company"], ["Project", "project"], ["Author", "author"]] as const) {
    const input = document.createElement("input");
    input.type = "text";
    input.className = "form-control";
    input.value = printHeader[key];
    input.addEventListener("change", () => {
      printHeader[key] = input.value.trim();
      void saveHeader();
    });
    headerBox.appendChild(formRow(label, input));
  }
  const logoWrap = document.createElement("div");
  logoWrap.className = "composite-logos";
  const logoFile = document.createElement("input");
  logoFile.type = "file";
  logoFile.accept = "image/*";
  logoFile.hidden = true;
  const drawLogos = (): void => {
    logoWrap.replaceChildren(logoFile);
    printHeader.logos.forEach((logo, index) => {
      const item = document.createElement("span");
      item.className = "composite-logo";
      const img = document.createElement("img");
      img.src = `data:${logo.mime};base64,${logo.data}`;
      img.alt = logo.name;
      const remove = document.createElement("button");
      remove.type = "button";
      remove.className = "lp-btn";
      remove.textContent = "Remove";
      remove.title = `Remove ${logo.name} from the page header`;
      remove.addEventListener("click", () => {
        printHeader.logos.splice(index, 1);
        drawLogos();
        void saveHeader();
      });
      item.append(img, remove);
      logoWrap.appendChild(item);
    });
    if (printHeader.logos.length < MAX_LOGOS) {
      const add = document.createElement("button");
      add.type = "button";
      add.className = "lp-btn";
      add.textContent = "Add logo…";
      add.addEventListener("click", () => logoFile.click());
      logoWrap.appendChild(add);
    }
  };
  logoFile.addEventListener("change", async () => {
    const file = logoFile.files?.[0];
    logoFile.value = "";
    if (!file) return;
    try {
      printHeader.logos.push(await logoFromFile(file));
      drawLogos();
      await saveHeader();
    } catch (e) {
      setStatus(`${file.name} could not be read as a picture: ${e}`);
    }
  });
  drawLogos();
  headerBox.appendChild(formRow("Logos", logoWrap));
  content.appendChild(headerBox);

  const btnRow = document.createElement("div");
  btnRow.className = "pick-row";
  const renderBtn = document.createElement("button");
  renderBtn.className = "form-run-btn";
  renderBtn.textContent = "Render";
  const saveBtn = document.createElement("button");
  saveBtn.className = "form-run-btn";
  saveBtn.textContent = "Save SVG…";
  saveBtn.disabled = true;
  const pdfBtn = document.createElement("button");
  pdfBtn.className = "form-run-btn";
  pdfBtn.textContent = "Save PDF…";
  pdfBtn.disabled = true;
  btnRow.appendChild(renderBtn);
  btnRow.appendChild(saveBtn);
  btnRow.appendChild(pdfBtn);
  content.appendChild(btnRow);

  const status = document.createElement("div");
  status.className = "modal-result";
  content.appendChild(status);

  // Page navigation + preview surface.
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

  const buildSpec = (): CompositeSpec | string => {
    const layout = layouts.find((l) => l.name === layoutSel.value);
    if (!layout) return "No layout selected.";
    const top = topIn.value.trim() === "" ? null : Number(topIn.value);
    const bottom = botIn.value.trim() === "" ? null : Number(botIn.value);
    if (top !== null && Number.isNaN(top)) return "Depth top must be a number or blank.";
    if (bottom !== null && Number.isNaN(bottom)) return "Depth bottom must be a number or blank.";
    return {
      well_id: well.well_id,
      layout,
      depth_top: top,
      depth_bottom: bottom,
      scale: Number(scaleSel.value),
      page_size: pageSel.value as PageSize,
      temp_display: appState.displayTempUnit.get(),
    };
  };

  const showPage = () => {
    if (!result) return;
    const page = result.pages[pageIdx];
    preview.innerHTML = page.svg;
    const svgEl = preview.querySelector("svg");
    if (svgEl) {
      // Fit the mm-sized page into the preview column; viewBox keeps it crisp.
      svgEl.removeAttribute("width");
      svgEl.setAttribute("height", "auto");
      (svgEl as SVGElement).style.width = "100%";
      (svgEl as SVGElement).style.height = "auto";
      (svgEl as SVGElement).style.border = "1px solid var(--border, #ccc)";
    }
    // The page span comes back in the project's STORED unit — it is the same depth column the
    // range boxes above take — so it is labelled in that unit, not the display preference.
    pageLabel.textContent =
      `Page ${pageIdx + 1} / ${result.pages.length}  ·  ` +
      `${page.top_depth.toFixed(1)}–${page.bottom_depth.toFixed(1)} ${storedDepthLabel()}`;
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
    renderBtn.disabled = true;
    status.textContent = "Rendering…";
    try {
      result = await renderComposite(spec);
      pageIdx = 0;
      nav.style.display = result.pages.length > 1 ? "flex" : "none";
      saveBtn.disabled = false;
      pdfBtn.disabled = false;
      status.textContent = `${result.well_name}: ${result.pages.length} page(s) at 1:${result.scale}.`;
      showPage();
    } catch (err) {
      status.textContent = `Render failed: ${err}`;
      result = null;
      saveBtn.disabled = true;
      pdfBtn.disabled = true;
    } finally {
      renderBtn.disabled = false;
    }
  });

  saveBtn.addEventListener("click", async () => {
    const spec = buildSpec();
    if (typeof spec === "string") {
      status.textContent = spec;
      return;
    }
    let dest: string | null;
    try {
      dest = await save({
        defaultPath: `${well.well_name}_composite.svg`,
        filters: [{ name: "SVG", extensions: ["svg"] }],
      });
    } catch (err) {
      status.textContent = `Save dialog unavailable: ${err}`;
      return;
    }
    if (!dest) return;
    saveBtn.disabled = true;
    status.textContent = "Writing SVG…";
    try {
      const paths = await exportCompositeSvg(spec, dest);
      status.textContent = `Wrote ${paths.length} file(s): ${paths.map((p) => p.split(/[\\/]/).pop()).join(", ")}`;
      setStatus(`Composite exported: ${paths.length} SVG page(s) for ${well.well_name}.`);
    } catch (err) {
      status.textContent = `Export failed: ${err}`;
    } finally {
      saveBtn.disabled = false;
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
        defaultPath: `${well.well_name}_composite.pdf`,
        filters: [{ name: "PDF", extensions: ["pdf"] }],
      });
    } catch (err) {
      status.textContent = `Save dialog unavailable: ${err}`;
      return;
    }
    if (!dest) return;
    pdfBtn.disabled = true;
    status.textContent = "Writing PDF…";
    try {
      const path = await exportCompositePdf(spec, dest);
      status.textContent = `Wrote ${path.split(/[\\/]/).pop()}`;
      setStatus(`Composite PDF exported for ${well.well_name}.`);
    } catch (err) {
      status.textContent = `PDF export failed: ${err}`;
    } finally {
      pdfBtn.disabled = false;
    }
  });

  return { el: content };
}
