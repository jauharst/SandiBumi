import { appState, setStatus } from "./state";
import type { DepthUnit, TempUnit } from "./units";
import { shownTemp, storedTemp, tempLabel } from "./units";

/** The temperature DISPLAY unit - a view preference, exactly like the depth display unit in
 *  `depthUnitPref.ts`. Stored curves keep the unit they declare (the import stores a degF
 *  temperature in degC); this decides only what is shown and what a typed scale means, so it can
 *  be changed at any time on a project that already exists and nothing stored moves. */
const DISPLAY_KEY = "sandibumi.displayTempUnit";

function readStoredPreference(): TempUnit | null {
  try {
    const v = localStorage.getItem(DISPLAY_KEY);
    return v === "degC" || v === "degF" ? v : null;
  } catch {
    return null; // private mode / storage disabled - fall back to the project's convention
  }
}

/** Called with the project's depth unit when a project opens. With no saved choice the display
 *  follows the depth unit - a foot project is an oilfield-unit project, so degF - and a saved
 *  choice always wins. */
export function syncTempUnit(project: DepthUnit): void {
  appState.displayTempUnit.set(readStoredPreference() ?? (project === "FT" ? "degF" : "degC"));
}

export function setDisplayTempUnit(unit: TempUnit): void {
  if (appState.displayTempUnit.get() === unit) return;
  appState.displayTempUnit.set(unit);
  try {
    localStorage.setItem(DISPLAY_KEY, unit);
  } catch {
    // preference simply does not persist
  }
  setStatus(`Temperatures shown in ${tempLabel(unit)} — stored data is unchanged`);
}

/** A stored value and its declared unit as they should be shown now. */
export function shownValue(value: number, unit: string | null | undefined): { value: number; unit: string | undefined } {
  return shownTemp(value, unit, appState.displayTempUnit.get());
}

/** A number typed in the shown unit, back in the curve's own unit. */
export function storedValue(shown: number, unit: string | null | undefined): number {
  return storedTemp(shown, unit, appState.displayTempUnit.get());
}
