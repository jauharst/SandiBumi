import type { SandiminRequest } from "../ipc";

/**
 * Saved SandiMin parameter sets and the zone plan that uses them.
 *
 * A PARAMETER SET is everything about a run that describes the model: components and their
 * endpoints, the input logs and their uncertainties, the fluid properties, the saturation
 * equation and the constraints. It deliberately leaves out what belongs to one run and not to the
 * model: which wells, which zone, which log sets, and who ran it. So one set can be run on any
 * well and any zone.
 *
 * A ZONE PLAN says, for one well, which parameter set each zone is solved with. Running a plan is
 * the existing zone run, once per planned zone from the shallowest down, so every zone is solved
 * with its own model and the well ends with one set of curves.
 *
 * Both are stored as project documents. Nothing here talks to the backend, so the rules can be
 * tested without one.
 */

/** Document type of a saved parameter set; the document name is the set's name. */
export const PARAMS_DOC_TYPE = "sandimin_params";
/** Document type of a well's zone plan; the document name is the well id. */
export const PLAN_DOC_TYPE = "sandimin_plan";

/** The model part of a run. */
export type SandiminParams = Omit<SandiminRequest, "apply_well_ids" | "custody" | "zone" | "input_set" | "output_set">;

/** Zone name to parameter-set name, for one well. A zone that is absent has no set. */
export type ZonePlan = Record<string, string>;

/** Strips a run request down to its model. Field by field on purpose: a new request field has to
 *  be classified here as model or as run before it can be saved, the `colour_only` argument. */
export function paramsOf(req: SandiminRequest): SandiminParams {
  return {
    components: req.components,
    tools: req.tools,
    output_prefix: req.output_prefix,
    unity: req.unity,
    fluid: req.fluid,
    ftemp_curve: req.ftemp_curve,
    fluid_responses: req.fluid_responses,
    recon_qc: req.recon_qc,
    normalized: req.normalized,
    sw_model: req.sw_model,
    porosity_source: req.porosity_source,
    enforce_porosity: req.enforce_porosity,
    enforce_bndwat: req.enforce_bndwat,
    enforce_water_mud: req.enforce_water_mud,
    sigma_constraint: req.sigma_constraint,
    neutron_excavation: req.neutron_excavation,
  };
}

/** A saved set read back, or null when the text is not a parameter set. */
export function parseParams(json: string): SandiminParams | null {
  try {
    const p = JSON.parse(json) as Partial<SandiminParams> | null;
    if (!p || !Array.isArray(p.components) || !Array.isArray(p.tools)) return null;
    return p as SandiminParams;
  } catch {
    return null;
  }
}

/** A saved plan read back. Anything that is not zone-to-set text is dropped, never guessed. */
export function parsePlan(json: string): ZonePlan {
  try {
    const p = JSON.parse(json) as unknown;
    if (!p || typeof p !== "object" || Array.isArray(p)) return {};
    const out: ZonePlan = {};
    for (const [zone, set] of Object.entries(p as Record<string, unknown>)) {
      if (typeof set === "string" && set.trim() !== "") out[zone] = set;
    }
    return out;
  } catch {
    return {};
  }
}

/** One zone of a well's plan, ready to run or named as the reason it cannot. */
export interface PlannedRun {
  zone: string;
  set: string;
  /** Null when the plan names a set that no longer exists. */
  params: SandiminParams | null;
}

/**
 * The runs a plan asks for on one well, shallowest zone first. A zone with no set is left out: it
 * is not solved and keeps whatever its curves held. A zone whose set has been deleted is KEPT with
 * `params: null`, so the caller reports it by name - silently skipping it would leave a zone
 * unsolved inside a run that said it ran the plan.
 */
export function planRuns(
  zones: ReadonlyArray<{ zone_name: string; top_depth: number }>,
  plan: ZonePlan,
  sets: ReadonlyMap<string, SandiminParams>,
): PlannedRun[] {
  return [...zones]
    .sort((a, b) => a.top_depth - b.top_depth)
    .filter((z) => plan[z.zone_name] !== undefined)
    .map((z) => ({ zone: z.zone_name, set: plan[z.zone_name], params: sets.get(plan[z.zone_name]) ?? null }));
}

/** The run request of one planned zone on one well. */
export function requestFor(
  params: SandiminParams,
  run: { wellId: string; zone: string; inputSet: SandiminRequest["input_set"]; outputSet: SandiminRequest["output_set"]; custody: SandiminRequest["custody"] },
): SandiminRequest {
  return {
    ...params,
    apply_well_ids: [run.wellId],
    zone: run.zone,
    input_set: run.inputSet,
    output_set: run.outputSet,
    custody: run.custody,
  };
}
