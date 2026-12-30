/** The application's drawn icons.
 *
 *  Until 2026-12-30 a button's face was a character: a dingbat, an arrow, a box-drawing shape or
 *  an emoji. A character is drawn by whichever font the machine falls back to, so the same button
 *  was a thin outline on one machine and a colour picture on the next (the waste basket, the
 *  label, the pin, the crayon and the torch are emoji, and Windows draws them in colour), no two
 *  were the same weight, and none followed the theme. These are drawn here once, in the same
 *  style as the ribbon's icons - a 20 by 20 box, a 1.5 stroke, round ends, `currentColor` - so
 *  they are the same on every machine and take the colour of the text beside them.
 *
 *  The drawings are this project's own: plain strokes written by hand for this file, taken from
 *  no icon set.
 *
 *  A mark INSIDE text is a different thing and is not replaced by this: the arrow in "Data, then
 *  Import", the warning and tick of a result line, the star of a pinned well, a tree's twisty.
 *  Those are read as part of a sentence or a table cell, and stay characters. */

const PATHS = {
  plus: "M10 4v12M4 10h12",
  minus: "M4 10h12",
  close: "M5 5l10 10M15 5L5 15",
  splitRight: "M3.5 4.5h13v11h-13zM10 4.5v11",
  splitDown: "M3.5 4.5h13v11h-13zM3.5 10h13",
  maximize: "M5 4h10a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1z",
  popout: "M9 5H5v10h10v-4M11.5 4H16v4.5M16 4l-6.5 6.5",
  dock: "M4 11V4h7M16 16L7.5 7.5M7.5 12.5v-5h5",
  // An eight-tooth cog: the outline was computed (teeth 7.6 from the centre, roots 5.7), since
  // a ring with rays read as a sun at 14 px.
  gear:
    "M8.72 4.45L8.94 2.47L11.06 2.47L11.28 4.45L13.02 5.17L14.57 3.93L16.07 5.43L14.83 6.98L15.55 8.72L17.53 8.94" +
    "L17.53 11.06L15.55 11.28L14.83 13.02L16.07 14.57L14.57 16.07L13.02 14.83L11.28 15.55L11.06 17.53L8.94 17.53" +
    "L8.72 15.55L6.98 14.83L5.43 16.07L3.93 14.57L5.17 13.02L4.45 11.28L2.47 11.06L2.47 8.94L4.45 8.72L5.17 6.98" +
    "L3.93 5.43L5.43 3.93L6.98 5.17zM10 7.4a2.6 2.6 0 1 0 0 5.2a2.6 2.6 0 0 0 0-5.2z",
  download: "M10 3v9.5M6 8.5l4 4l4-4M4 16.5h12",
  copy: "M7 7h9v9H7zM4 13V4h9",
  print:
    "M6 7V3.5h8V7M6 13H4.5a1 1 0 0 1-1-1V8a1 1 0 0 1 1-1h11a1 1 0 0 1 1 1v4a1 1 0 0 1-1 1H14M6 11h8v5.5H6z",
  trash: "M4 6h12M8 6V4h4v2M5.5 6l.8 10.5h7.4l.8-10.5M8.5 9v4.5M11.5 9v4.5",
  tag: "M3.5 4.5a1 1 0 0 1 1-1h5.6l6.9 6.9l-6.6 6.6l-6.9-6.9zM7 6.5a.5 .5 0 1 0 0 1a.5 .5 0 0 0 0-1z",
  highlighter: "M12.5 3l4.5 4.5l-7.5 7.5H5v-4.5zM3 17.5h14",
  pencil: "M13 3.5l3.5 3.5L7 16.5l-4 .5l.5-4zM11 5.5l3.5 3.5",
  headerRows: "M4 4h12v12H4zM4 8h12M4 12h12",
  borders: "M4 4h12v12H4zM4 10h12M10 4v12",
  hexagon: "M10 2.8l6.2 3.6v7.2L10 17.2l-6.2-3.6V6.4z",
  star: "M10 3l1.88 4.91l5.25.27l-4.09 3.31l1.37 5.08L10 13.7l-4.41 2.87l1.37-5.08l-4.09-3.31l5.25-.27z",
  pin: "M7.5 3.5h5l-.5 5l2.5 2.5v1.5h-9V11L8 8.5zM10 12.5v5",
  swap: "M4 7h11M12 4l3 3l-3 3M16 13H5M8 10l-3 3l3 3",
  reset: "M6.5 6.5a5 5 0 1 1-1.5 3.5M6.5 3v3.5H3",
  calibrate: "M3 10h14M6 7l-3 3l3 3M14 7l3 3l-3 3M10 6v8",
  link: "M3.5 10h13M6.5 7l-3 3l3 3M13.5 7l3 3l-3 3",
  up: "M10 16V4M5 9l5-5l5 5",
  down: "M10 4v12M5 11l5 5l5-5",
  prev: "M12.5 5l-5 5l5 5",
  next: "M7.5 5l5 5l-5 5",
} as const;

export type IconName = keyof typeof PATHS;

/** Every icon name, for the check that no button asks for one that is not drawn. */
export const ICON_NAMES: readonly string[] = Object.keys(PATHS);

/** The icon as markup, for a template string. It is decoration: the button's own title or label
 *  is what a screen reader says, so the drawing itself is hidden from it. */
export function iconSvg(name: IconName): string {
  return (
    `<svg class="ico" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.5" ` +
    `stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="${PATHS[name]}"/></svg>`
  );
}

const FACE = /^icon:([A-Za-z]+)(?: (.*))?$/;

/** Sets what a button shows. `"icon:gear"` is the gear alone, `"icon:gear Properties"` is the gear
 *  and a label, and any other text is plain text - so a helper that takes a button's text can be
 *  handed either without knowing which. The form is a string, not a typed name, because those
 *  helpers take a string; `every_icon_a_button_asks_for_is_one_that_is_drawn` reads every
 *  `"icon:..."` in the source so a misspelt name cannot ship as visible text. */
export function setFace(el: HTMLElement, face: string): void {
  const m = FACE.exec(face);
  if (!m || !(m[1] in PATHS)) {
    el.textContent = face;
    return;
  }
  el.textContent = "";
  el.classList.add("has-ico");
  el.insertAdjacentHTML("afterbegin", iconSvg(m[1] as IconName));
  if (m[2]) {
    const label = document.createElement("span");
    label.className = "ico-label";
    label.textContent = m[2];
    el.appendChild(label);
  }
}
