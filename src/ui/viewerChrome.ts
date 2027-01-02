import type { CurveStyle, Layout, PointStyle, Track, WellSummary } from "../ipc";
import { trackCurveKey } from "../trackCurveRequest";
import { depthReference, depthReferenceUnit } from "../depthScale";
import { FACIES_PALETTE, curveIsLog, faciesColor, fillColourBy, lineWidthFactor, paletteHex, pointDisplayIn } from "./plotCanvas";
import { classText, type ClassKey } from "./classLabels";
import { formatValue } from "./plotCommon";
import { headerHatch } from "../fillPatterns";
import { appState } from "../state";
import { formatDepth, parseTempUnit, unitLabel } from "../units";
import { shownValue, storedValue } from "../tempUnitPref";

export interface TrackChromeCallbacks {
  /** Fired after resize, reorder, or scale edit — needs a full geometry rebuild. */
  onLayoutMutated: () => void;
  /** Fired on curve visibility toggle — cheap path, no geometry rebuild needed. */
  onCurveToggle: (curveName: string, hidden: boolean) => void;
  /** Fired after an edit made in the header that one undo should take back - a curve dragged
   *  to another track (move, or copy with Ctrl held), a scale typed - BEFORE onLayoutMutated.
   *  `before` is a snapshot of the layout pre-mutation so the panel can push an undo action. */
  onUndoableEdit?: (before: Layout, label: string) => void;
}

const CURVE_DRAG_TYPE = "application/x-sandibumi-curve";

/** Renders track headers (title, curve legend, editable scale) and wires up drag-resize,
 * drag-reorder, curve visibility toggle, and inline scale editing. `trackWeights` is
 * mutated in place by resize interactions. `hiddenCurves` reflects (and is mutated by)
 * which curves are currently toggled off, so re-rendering headers doesn't lose that state. */
export function renderTrackHeaders(
  container: HTMLElement,
  layout: Layout,
  trackWeights: Map<string, number>,
  hiddenCurves: Set<string>,
  callbacks: TrackChromeCallbacks,
  units?: Map<string, string>,
  depthUnits?: Map<string, string>,
  classKeys?: Map<string, ClassKey>,
): void {
  container.innerHTML = "";

  // The cell over the depth axis says what the axis counts in, written up it as a narrow
  // track's title is. Blank, it read as a header somebody forgot.
  const spacer = document.createElement("div");
  spacer.className = "track-header-spacer";
  const counts = document.createElement("span");
  counts.className = "track-header-depth";
  counts.textContent = `MD (${unitLabel(appState.displayDepthUnit.get())})`;
  counts.title = "Measured depth";
  spacer.appendChild(counts);
  container.appendChild(spacer);

  layout.tracks.forEach((track) => {
    const header = document.createElement("div");
    header.className = "track-header";
    header.dataset.track = track.title; // hover highlight targets headers by title
    header.style.flexGrow = String(trackWeights.get(track.title) ?? 150);
    header.style.flexBasis = "0";
    const keyOf = (c: CurveStyle) => (c.fill === "blocks" ? classKeys?.get(trackCurveKey(c)) : undefined);
    const unitOf = (c: CurveStyle) => units?.get(c.curve_name);
    // A track that lists nothing by value (flags, class blocks with no names, text labels) is
    // titled up its header where it is narrow, as it is in print (`.lists-nothing`).
    if (!headerListsValues(track, (c) => !!keyOf(c))) header.classList.add("lists-nothing");

    const title = document.createElement("div");
    title.className = "track-header-title";
    title.textContent = `${track.title}${track.scale_type === "log" && track.kind !== "depth" ? " (log)" : ""}`;
    title.title = "Drag to reorder";
    attachHeaderDragReorder(title, header, layout, track, callbacks);
    header.appendChild(title);

    const legend = document.createElement("div");
    legend.className = "track-header-legend";
    if (track.kind === "depth") {
      // A depth scale has no value axis: the header names what it counts in.
      legend.appendChild(buildDepthScaleRow(track, depthUnits));
    } else {
      // Neighbours on one scale and axis share ONE scale line, under their names
      // (`headerRuns`): thirteen layers of a mineral column take fourteen lines, not twenty-six.
      for (const run of headerRuns(track, unitOf, (c) => !!keyOf(c))) {
        const entry = document.createElement("div");
        entry.className = "curve-entry";
        for (const index of run.curves) entry.appendChild(buildCurveRow(track.curves[index], track, hiddenCurves, callbacks));
        entry.appendChild(buildRunLine(run, track, layout, callbacks, unitOf));
        // A class curve whose numbers have names (a formation curve) shows them: the classes this
        // well holds, each in the colour of its blocks. Past six classes no palette separates every
        // pair and the colours repeat, so the name is what tells two blocks apart.
        const key = run.curves.length === 1 ? keyOf(track.curves[run.curves[0]]) : undefined;
        if (key) entry.appendChild(buildClassKey(key));
        legend.appendChild(entry);
      }
    }
    // Point series have a scale of their own, so the header says what the marks are and what
    // they are measured against - in a point-data track and over the curves of a curve track.
    if (track.kind !== "depth") {
      for (const run of pointRuns(track)) {
        const entry = document.createElement("div");
        entry.className = "curve-entry";
        for (const index of run.points) entry.appendChild(buildPointRow(track.points![index], pointDisplayIn(track.kind, track.points![index].display)));
        if (run.scale) entry.appendChild(buildPointScale(run.scale));
        legend.appendChild(entry);
      }
    }
    header.appendChild(legend);

    const resizer = document.createElement("div");
    resizer.className = "track-resizer";
    attachTrackResizer(resizer, track, trackWeights, header, callbacks);
    header.appendChild(resizer);

    container.appendChild(header);
  });
  equalizeTitleCells(container.querySelectorAll<HTMLElement>(".track-header-title"));
}

/** The title cells of a header strip are ONE height, the tallest title's, so the names under a
 *  one-line title start where they start under a two-line one - as the rule under the titles is
 *  at one height in print (`composite.rs::header_band`). A title wraps by its track's width, so
 *  this is measured, and measured again whenever the strip changes size. A title written up its
 *  header takes no line across and is left alone. `across` says which titles are written
 *  across. */
export function equalizeTitleCells(
  titles: Iterable<HTMLElement>,
  across: (title: HTMLElement) => boolean = (title) => getComputedStyle(title).writingMode.startsWith("horizontal"),
): void {
  const all = [...titles];
  for (const title of all) title.style.minHeight = "";
  const row = all.filter(across);
  const tallest = Math.max(0, ...row.map((title) => title.offsetHeight));
  // Nothing to measure while the pane is not in the page: leave the titles as they are.
  if (tallest > 0) for (const title of row) title.style.minHeight = `${tallest}px`;
}

/** What closes a run of header entries: the scale the entries above it share, or a note where
 *  they have none. `targets` are the curves whose stored ends the scale states, by position in
 *  the track: the first layer for a stack, the curve itself for any other. */
export type HeaderRunLine =
  | { kind: "scale"; min: number; max: number; log: boolean; targets: number[] }
  | { kind: "note"; text: "flag" | "class blocks" };

/** Neighbouring curves of a track and the one line that closes them. */
export interface HeaderRun {
  curves: number[];
  line: HeaderRunLine;
}

/** The runs of a track's curves in its header, in the track's order: neighbours drawn on one
 *  scale and axis share ONE scale line under their names, as they do in print
 *  (`composite.rs::scale_runs`). So a scale line is always the scale of the names above it, back
 *  to the line before. A stack is one quantity: every layer is on the FIRST layer's ends and
 *  axis, whatever its own say. Two curves share a line only where their ends are the same AS
 *  SHOWN - a temperature curve is shown in the display unit. A flag and a class curve have no
 *  scale and share a note instead; a class curve with a key of names stands alone, because its
 *  key follows its own row. */
export function headerRuns(
  track: Track,
  unitOf: (curve: CurveStyle) => string | undefined = () => undefined,
  keyed: (curve: CurveStyle) => boolean = () => false,
): HeaderRun[] {
  const base = track.curves.findIndex((c) => c.fill === "stack");
  const runs: HeaderRun[] = [];
  let last: string | null = null;
  track.curves.forEach((curve, index) => {
    let line: HeaderRunLine;
    let signature: string | null;
    if (curve.fill === "flag" || curve.fill === "blocks") {
      const text = curve.fill === "flag" ? "flag" : "class blocks";
      line = { kind: "note", text };
      signature = keyed(curve) ? null : text;
    } else {
      const on = curve.fill === "stack" ? base : index;
      const placed = track.curves[on];
      const log = curveIsLog(track.scale_type, placed.scale);
      line = { kind: "scale", min: placed.min, max: placed.max, log, targets: [on] };
      const unit = unitOf(placed);
      signature = `${shownValue(placed.min, unit).value}|${shownValue(placed.max, unit).value}|${log}`;
    }
    const open = runs[runs.length - 1];
    if (open && signature !== null && signature === last) {
      open.curves.push(index);
      if (line.kind === "scale" && open.line.kind === "scale" && !open.line.targets.includes(line.targets[0])) open.line.targets.push(line.targets[0]);
    } else {
      runs.push({ curves: [index], line });
    }
    last = signature;
  });
  return runs;
}

/** The runs of a track's point series: neighbours on the same ends share one scale line. A
 *  series shown as text has no value axis, so it states no scale and stands alone. */
export function pointRuns(track: Track): { points: number[]; scale: [number, number] | null }[] {
  const runs: { points: number[]; scale: [number, number] | null }[] = [];
  (track.points ?? []).forEach((point, index) => {
    const scale: [number, number] | null = pointDisplayIn(track.kind, point.display) === "text" ? null : [point.min, point.max];
    const open = runs[runs.length - 1];
    if (open?.scale && scale && open.scale[0] === scale[0] && open.scale[1] === scale[1]) open.points.push(index);
    else runs.push({ points: [index], scale });
  });
  return runs;
}

/** Whether a track's header lists anything by value: a curve with a scale, a class curve with
 *  a key of names, or a point series drawn by value. A track that lists none is titled up its
 *  header where it is narrow - the rule of the printed header (`title_is_upright`). */
export function headerListsValues(track: Track, keyed: (curve: CurveStyle) => boolean = () => false): boolean {
  if (track.kind === "depth") return true;
  return (
    track.curves.some((c) => (c.fill !== "flag" && c.fill !== "blocks") || keyed(c)) ||
    (track.points ?? []).some((p) => pointDisplayIn(track.kind, p.display) !== "text")
  );
}

function buildCurveRow(
  curve: CurveStyle,
  track: Track,
  hiddenCurves: Set<string>,
  callbacks: TrackChromeCallbacks,
): HTMLElement {
  const isBlocks = curve.fill === "blocks";
  const isFlag = curve.fill === "flag";
  // Position in the track's stack, or -1.
  const stackIndex = curve.fill === "stack" ? track.curves.filter((c) => c.fill === "stack").indexOf(curve) : -1;
  const curveKey = trackCurveKey(curve);

  const row = document.createElement("div");
  row.className = "curve-row" + (hiddenCurves.has(curveKey) ? " hidden" : "");
  // Where the name is cut or, in a narrow track, not shown, the row still says which curve it is.
  row.title = `${curve.curve_name}${curve.set_name ? ` · ${curve.set_name}` : ""}`;
  // Drag a curve onto another track's header to MOVE it there (hold Ctrl to COPY).
  row.draggable = true;
  row.addEventListener("dragstart", (e) => {
    e.dataTransfer?.setData(CURVE_DRAG_TYPE, JSON.stringify({ track: track.title, curveKey }));
    if (e.dataTransfer) e.dataTransfer.effectAllowed = "copyMove";
  });

  const swatch = document.createElement("span");
  swatch.className = "legend-dot" + (isBlocks ? " blocks" : "");
  if (isBlocks) {
    // Discrete block curve: striped swatch from the facies palette instead of one color.
    const stops = FACIES_PALETTE.slice(0, 6)
      .map((c, i) => `${c} ${(i / 6) * 100}%, ${c} ${((i + 1) / 6) * 100}%`)
      .join(", ");
    swatch.style.background = `linear-gradient(90deg, ${stops})`;
  } else if (stackIndex >= 0 || isFlag) {
    // A stack layer and a flag are read by their shading, not by a line.
    swatch.classList.add("blocks");
    swatch.style.background = curve.fill_color ?? curve.color;
  } else {
    swatch.style.borderTopColor = curve.color;
    // The mark is the line as it is drawn: dashed or dotted, thinner or thicker.
    if (curve.line_dash === "dash") swatch.style.borderTopStyle = "dashed";
    if (curve.line_dash === "dot") swatch.style.borderTopStyle = "dotted";
    if (curve.line_width != null) {
      // One pixel per step of thickness around the standard 3 px mark: a mark as thick as the line
      // would read as the block of a stacked or flag curve.
      const factor = lineWidthFactor(curve.line_width);
      swatch.style.borderTopWidth = `${factor < 1 ? 2 : Math.min(6, 2 + Math.round(factor))}px`;
    }
  }
  // A shading coloured by a curve shows its ramp beside the line's own mark - only when the
  // colouring curve is in this track, because otherwise nothing is shaded.
  const named = fillColourBy(curve);
  const colourBy = named && track.curves.some((c) => c.curve_name.trim().toUpperCase() === named.toUpperCase()) ? named : null;
  const ramp = colourBy ? document.createElement("span") : null;
  if (ramp && colourBy) {
    ramp.className = "legend-ramp";
    ramp.style.background = `linear-gradient(90deg, ${[0, 5, 10, 16, 21, 26, 31].map((bin) => paletteHex(curve.fill_palette, bin)).join(", ")})`;
    ramp.title = `Shaded by ${colourBy.toUpperCase()}, low to high`;
  }
  // A hatched shading shows its hatch: two minerals in one colour are told apart by it. A
  // stack layer's mark IS its shading, so the hatch goes on the mark; any other curve keeps the
  // mark of its line and shows the shading in a box of its own.
  const hatch = headerHatch(curve, track.curves.map((c) => c.curve_name));
  let hatchBox: HTMLElement | null = null;
  if (hatch && stackIndex >= 0) {
    swatch.classList.add("hatched");
    swatch.style.backgroundImage = hatch.image;
  } else if (stackIndex >= 0 && track.curves.some((c) => headerHatch(c, track.curves.map((o) => o.curve_name)))) {
    // Beside a hatched shading, a layer with no hatch takes a mark of the same size: the marks
    // of one column are one size.
    swatch.classList.add("boxed");
  } else if (hatch) {
    hatchBox = document.createElement("span");
    hatchBox.className = "legend-hatch";
    // At the strength the shading is drawn, so a pale shading is keyed pale.
    hatchBox.style.backgroundColor = `color-mix(in srgb, ${hatch.color} ${Math.round(hatch.opacity * 100)}%, transparent)`;
    hatchBox.style.backgroundImage = hatch.image;
    hatchBox.title = "The hatch of this curve's shading";
  }
  swatch.title = "Toggle visibility";

  const name = document.createElement("span");
  name.className = "legend-name";
  name.textContent = `${curve.curve_name}${curve.set_name ? ` · ${curve.set_name}` : ""}`;

  const toggle = () => {
    row.classList.toggle("hidden");
    const nowHidden = row.classList.contains("hidden");
    if (nowHidden) hiddenCurves.add(curveKey);
    else hiddenCurves.delete(curveKey);
    callbacks.onCurveToggle(curveKey, nowHidden);
  };
  swatch.addEventListener("click", toggle);
  name.addEventListener("click", toggle);
  row.appendChild(swatch);
  row.appendChild(name);
  if (ramp) row.appendChild(ramp);
  if (hatchBox) row.appendChild(hatchBox);
  return row;
}

/** The line that closes a run: the scale its curves share, editable, or a note. Editing a
 *  shared scale changes every curve it is the scale of - that is what sharing the line says. */
function buildRunLine(
  run: HeaderRun,
  track: Track,
  layout: Layout,
  callbacks: TrackChromeCallbacks,
  unitOf: (curve: CurveStyle) => string | undefined,
): HTMLElement {
  const scaleLine = document.createElement("div");
  scaleLine.className = "scale-line";
  if (run.line.kind === "note") {
    // Class index has no meaningful min/max scale — blocks always span the track.
    scaleLine.classList.add("scale-note");
    const label = document.createElement("span");
    label.textContent = run.line.text;
    if (run.line.text === "flag") label.title = "Shaded wherever the curve is not zero";
    label.style.cursor = "default";
    scaleLine.appendChild(label);
    return scaleLine;
  }
  const targets = run.line.targets.map((index) => track.curves[index]);
  const unit = unitOf(targets[0]);
  // The layout keeps a scale in the curve's own unit. A temperature curve is SHOWN, and its
  // scale typed, in the chosen display unit; every other curve passes through unchanged.
  const minSpan = document.createElement("span");
  minSpan.textContent = fmtScale(shownValue(run.line.min, unit).value);
  const maxSpan = document.createElement("span");
  maxSpan.textContent = fmtScale(shownValue(run.line.max, unit).value);
  const shown = shownValue(run.line.min, unit).unit;
  if (parseTempUnit(unit) && shown && shown.toLowerCase() !== unit?.trim().toLowerCase()) {
    scaleLine.title = `Scale shown in ${shown}, converted from the stored ${unit?.trim()} - stored data is unchanged`;
  } else if (run.curves.length > 1) {
    scaleLine.title = `The scale of the ${run.curves.length} curves above`;
  }
  minSpan.addEventListener("click", () => editScale(minSpan, targets, "min", layout, callbacks, unitOf));
  maxSpan.addEventListener("click", () => editScale(maxSpan, targets, "max", layout, callbacks, unitOf));
  scaleLine.appendChild(minSpan);
  // A curve on an axis that is not the track's says so between its two scale ends; the
  // track title already says which axis the others are on.
  if (run.line.log !== (track.scale_type === "log")) {
    const axis = document.createElement("span");
    axis.className = "scale-axis";
    axis.textContent = run.line.log ? "log" : "lin";
    axis.title = run.line.log
      ? "On its own logarithmic axis, not the track's"
      : "On its own linear axis, not the track's";
    scaleLine.appendChild(axis);
  }
  scaleLine.appendChild(maxSpan);
  return scaleLine;
}

/** The key under a class curve: one row per class present, swatch then name. */
export function buildClassKey(key: ClassKey): HTMLElement {
  const box = document.createElement("div");
  box.className = "class-key";
  if (key.stale) {
    const note = document.createElement("div");
    note.className = "class-key-stale";
    note.textContent = "Written before the formation order was rebuilt. Run Formation Code on this well again.";
    box.appendChild(note);
  }
  for (const row of key.rows) {
    const line = document.createElement("div");
    line.className = "class-key-row";
    line.title = `Class ${row.code}`;
    const swatch = document.createElement("span");
    swatch.className = "class-key-swatch";
    swatch.style.background = faciesColor(row.code);
    const name = document.createElement("span");
    name.className = "class-key-name";
    name.textContent = row.label;
    line.append(swatch, name);
    box.appendChild(line);
  }
  return box;
}

/** Header line of a depth-scale track: the reference it counts in, and the depth unit on
 *  display for a measured-depth scale. */
function buildDepthScaleRow(track: Track, depthUnits?: Map<string, string>): HTMLElement {
  const wrapper = document.createElement("div");
  wrapper.className = "curve-entry";
  const row = document.createElement("div");
  row.className = "curve-row";
  const name = document.createElement("span");
  name.className = "legend-name";
  const reference = depthReference(track);
  // A reference that is a depth is numbered in the depth unit on display, so the header says so.
  const shown = unitLabel(appState.displayDepthUnit.get());
  const isDepth =
    !!reference &&
    depthReferenceUnit(reference.curve_name, depthUnits?.get(trackCurveKey(reference)), appState.projectDepthUnit.get()) !== null;
  name.textContent = reference
    ? `${reference.curve_name.trim().toUpperCase()}${isDepth ? ` (${shown})` : ""}`
    : `MD (${shown})`;
  name.title = reference
    ? "Marks at round values of this curve, each at the measured depth where the well reaches it"
    : "Measured depth";
  row.appendChild(name);
  wrapper.appendChild(row);
  return wrapper;
}

/** A point series in the header: its mark and its name. The mark is what the track draws - the
 *  diamond of a sample, or a box where the series is drawn as a box plot or a histogram.
 *  Read-only here; it is edited in Layout properties. */
function buildPointRow(point: PointStyle, display: string): HTMLElement {
  const row = document.createElement("div");
  row.className = "curve-row";
  const swatch = document.createElement("span");
  swatch.className = display === "box" || display === "histogram" ? "legend-dot blocks" : "legend-dot points";
  swatch.style.background = point.color;
  const name = document.createElement("span");
  name.className = "legend-name";
  name.textContent = `${point.item}${point.dataset ? ` · ${point.dataset}` : ""}`;
  name.title = point.source === "core" ? "Core plugs" : "Point data";
  row.appendChild(swatch);
  row.appendChild(name);
  return row;
}

/** The scale a run of point series shares. Read-only, as the series are here. */
function buildPointScale(scale: [number, number]): HTMLElement {
  const scaleLine = document.createElement("div");
  scaleLine.className = "scale-line";
  for (const v of scale) {
    const span = document.createElement("span");
    span.textContent = fmtScale(v);
    span.style.cursor = "default";
    scaleLine.appendChild(span);
  }
  return scaleLine;
}

function fmtScale(v: number): string {
  if (Math.abs(v) >= 1000 || (Math.abs(v) < 0.001 && v !== 0)) return v.toExponential(0);
  return (Math.round(v * 1000) / 1000).toString();
}

function editScale(
  span: HTMLElement,
  curves: CurveStyle[],
  key: "min" | "max",
  layout: Layout,
  callbacks: TrackChromeCallbacks,
  unitOf: (curve: CurveStyle) => string | undefined,
): void {
  const rect = span.getBoundingClientRect();
  const input = document.createElement("input");
  input.className = "edit-input";
  input.value = String(Math.round(shownValue(curves[0][key], unitOf(curves[0])).value * 1000) / 1000);
  input.style.left = `${rect.left}px`;
  input.style.top = `${rect.top - 2}px`;
  document.body.appendChild(input);
  input.focus();
  input.select();

  const commit = () => {
    const v = parseFloat(input.value);
    input.remove();
    if (Number.isNaN(v) || curves.every((curve) => curve[key] === storedValue(v, unitOf(curve)))) return;
    // One typed value can move several curves, so it is one undo step.
    const before = structuredClone(layout);
    // Each curve keeps the scale in its own unit, so the typed value is stored curve by curve.
    for (const curve of curves) curve[key] = storedValue(v, unitOf(curve));
    callbacks.onUndoableEdit?.(before, `scale ${key} of ${curves.map((curve) => curve.curve_name).join(", ")}`);
    callbacks.onLayoutMutated();
  };
  input.addEventListener("blur", commit);
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter") input.blur();
    if (e.key === "Escape") input.remove();
  });
}

function attachTrackResizer(
  resizer: HTMLElement,
  track: Track,
  trackWeights: Map<string, number>,
  header: HTMLElement,
  callbacks: TrackChromeCallbacks,
): void {
  resizer.addEventListener("mousedown", (e) => {
    e.preventDefault();
    const startX = e.clientX;
    const startWeight = trackWeights.get(track.title) ?? 150;
    resizer.classList.add("active");

    const onMove = (ev: MouseEvent) => {
      const w = Math.max(40, startWeight + (ev.clientX - startX));
      trackWeights.set(track.title, Math.round(w));
      header.style.flexGrow = String(w);
    };
    const onUp = () => {
      resizer.classList.remove("active");
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
      callbacks.onLayoutMutated();
    };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  });
}

function attachHeaderDragReorder(
  title: HTMLElement,
  header: HTMLElement,
  layout: Layout,
  track: Track,
  callbacks: TrackChromeCallbacks,
): void {
  title.draggable = true;
  title.addEventListener("dragstart", (e) => {
    e.dataTransfer?.setData("text/plain", track.title);
    if (e.dataTransfer) e.dataTransfer.effectAllowed = "move";
  });
  header.addEventListener("dragover", (e) => {
    e.preventDefault();
    if (e.dataTransfer) {
      // Curve drags copy with Ctrl held; track reorders are always a move.
      const isCurve = e.dataTransfer.types.includes(CURVE_DRAG_TYPE);
      e.dataTransfer.dropEffect = isCurve && e.ctrlKey ? "copy" : "move";
    }
    header.classList.add("drag-over");
  });
  header.addEventListener("dragleave", () => header.classList.remove("drag-over"));
  header.addEventListener("drop", (e) => {
    e.preventDefault();
    header.classList.remove("drag-over");

    // A curve row dropped on this track: move it here (Ctrl at drop = copy, keeping
    // the original). The panel gets a pre-mutation snapshot for undo.
    const curvePayload = e.dataTransfer?.getData(CURVE_DRAG_TYPE);
    if (curvePayload) {
      const { track: srcTitle, curveKey } = JSON.parse(curvePayload) as { track: string; curveKey: string };
      if (srcTitle === track.title) return;
      // A depth scale reads its first curve as what it counts in: a log dropped on it would
      // either become that, or vanish from its own track and be drawn nowhere.
      if (track.kind === "depth") return;
      const src = layout.tracks.find((t) => t.title === srcTitle);
      const style = src?.curves.find((curve) => trackCurveKey(curve) === curveKey);
      if (!src || !style) return;
      if (track.curves.some((curve) => trackCurveKey(curve) === curveKey)) return; // already shown here
      const before = structuredClone(layout);
      const copy = e.ctrlKey;
      if (!copy) src.curves.splice(src.curves.indexOf(style), 1);
      track.curves.push(copy ? structuredClone(style) : style);
      callbacks.onUndoableEdit?.(before, `${copy ? "copy" : "move"} ${style.curve_name} → ${track.title}`);
      callbacks.onLayoutMutated();
      return;
    }

    const srcTitle = e.dataTransfer?.getData("text/plain");
    if (!srcTitle || srcTitle === track.title) return;
    const from = layout.tracks.findIndex((t) => t.title === srcTitle);
    const to = layout.tracks.findIndex((t) => t.title === track.title);
    if (from === -1 || to === -1) return;
    const [moved] = layout.tracks.splice(from, 1);
    layout.tracks.splice(to, 0, moved);
    callbacks.onLayoutMutated();
  });
}

export function renderDepthAxis(container: HTMLElement, top: number, bottom: number, tickCount = 6): void {
  container.innerHTML = "";
  for (let i = 0; i < tickCount; i++) {
    const frac = i / (tickCount - 1);
    const depth = top + frac * (bottom - top);
    const tick = document.createElement("div");
    tick.className = "depth-tick";
    tick.style.top = `${frac * 100}%`;
    // Depths arrive in the project's STORED unit; show them in the unit the user chose.
    tick.textContent = formatDepth(depth, appState.projectDepthUnit.get(), appState.displayDepthUnit.get(), 0);
    container.appendChild(tick);
  }
}

export function renderReadout(
  container: HTMLElement,
  depth: number | null,
  samples: { curveName: string; value: number }[],
  emphasize?: Set<string>,
  units?: Map<string, string>,
  labels?: Map<string, string>,
  classNames?: Map<string, string[]>,
): void {
  if (depth === null) {
    container.hidden = true;
    return;
  }
  container.hidden = false;
  container.innerHTML = "";
  const depthSpan = document.createElement("span");
  const display = appState.displayDepthUnit.get();
  depthSpan.textContent = `Depth: ${formatDepth(depth, appState.projectDepthUnit.get(), display, 1)} ${unitLabel(display)}`;
  container.appendChild(depthSpan);
  for (const s of samples) {
    const item = document.createElement("span");
    item.className = "readout-item" + (emphasize?.has(s.curveName) ? " em" : "");
    const shown = shownValue(s.value, units?.get(s.curveName));
    // A class with a name reads as its number and its name; every other value as it always did.
    const named = classText(s.value, classNames?.get(s.curveName));
    item.textContent = `${labels?.get(s.curveName) ?? s.curveName}: ${named ?? formatValue(shown.value, { unit: shown.unit })}`;
    container.appendChild(item);
  }
}

const REPORT_FIELDS: { key: "well" | "field" | "depth"; label: string }[] = [
  { key: "well", label: "Well" },
  { key: "field", label: "Field" },
  { key: "depth", label: "Depth Coverage" },
];

/** "Printed sheet" style info strip: Well / Field / Depth Coverage, from what our schema
 * actually captures (no UWI/Company/Location fields yet — those show as empty). */
export function renderReportHeader(container: HTMLElement, well: WellSummary | null, depthRange: [number, number] | null): void {
  if (!well) {
    container.hidden = true;
    return;
  }
  container.hidden = false;
  container.innerHTML = "";

  const values: Record<string, string> = {
    well: well.well_name,
    field: well.field_name ?? "",
    depth: depthRange ? `${depthRange[0].toFixed(1)} – ${depthRange[1].toFixed(1)}` : "",
  };

  for (const field of REPORT_FIELDS) {
    const item = document.createElement("div");
    item.className = "rh-item";
    const label = document.createElement("div");
    label.className = "rh-label";
    label.textContent = field.label;
    const value = document.createElement("div");
    value.className = "rh-value";
    const text = values[field.key];
    if (!text) {
      value.classList.add("empty");
      value.textContent = "—";
    } else {
      value.textContent = text;
    }
    item.appendChild(label);
    item.appendChild(value);
    container.appendChild(item);
  }
}
