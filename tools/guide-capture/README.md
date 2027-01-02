# Guide picture capture

Retakes the guidebook's pictures (`docs/guide/img/`) from the running application, so a picture
shows today's interface and agrees with the text of its chapter. It drives a **sandboxed**
SandiBumi through its WebView debug port: a module pane is opened from the ribbon, the chapter's
values are typed into its fields, Run is pressed, and the window is captured at 2880 x 1800
(a 1440 x 900 window at twice the pixel density, the size every guide picture has).

Nothing here is part of the application or of the green gate.

## What is in this folder

| File | What it does |
|---|---|
| `cdp.mjs` | Talks to the application over the debug port: Tauri commands, read-only SQL, page script. Also the sandbox guard: every script stops unless the open project lies inside `GUIDE_SANDBOX`. |
| `project.mjs` | Builds the example project: the three SANDI wells, the tops the chapters quote, core, and the neutron log's declared matrix basis. |
| `recipes/A.json` to `F.json` | One recipe per module chapter: pane title, the values typed into its fields, the log layout beside it, its pictures, and the outcome line the chapter expects. Transcribed from the chapter text and the August pictures. |
| `build.mjs` | Turns recipes into a run list, in the order given, with the corrections recorded in it (where a chapter's text and its old picture disagreed, the text wins). |
| `capture.mjs` | Runs a run list and writes the pictures to `<sandbox>/shots`. Prints MATCH or DIFF for each run's outcome line against the chapter's. |
| `page.mjs` | Runs one page script and takes one picture; for pictures that are not a module pane before and after its run. |
| `first_hour/` | The steps of the first-hour chapter's ten pictures, in order. |

A name given to `build.mjs` may carry a mark: `name~` runs the chapter and takes no picture (used
to set a state up), `name!` takes the chapter's refused-run picture.

## How to run it

1. Start a sandboxed debug build with its own project folder and a WebView debug port, and the
   vite server of the tree whose interface is to be pictured. Never point this at a real project.
2. `GUIDE_SANDBOX=<folder> SB_CDP_PORT=<port> node project.mjs`
3. `node build.mjs run.json <chapter> [<chapter> ...]`
4. `node capture.mjs run.json --layouts` once (saves the log layouts and reloads the window),
   then `node capture.mjs run.json`.
5. Check every DIFF, check the numbers the chapter quotes (`expect.quoted` in its recipe) with
   the SQL the chapter itself gives, look at the pictures, and only then copy them into
   `docs/guide/img/`.

## The chapters were not measured on one project state

This is the part that cost the most to find, and the reason the order of a run list matters.
A chapter's numbers reproduce exactly, but only on the state that chapter was measured on.
Three states cover the 44 chapters retaken so far; each was identified by setting it up and
getting the chapter's own figures back to the last digit.

**State 1: book order through porosity.** Prep, Condition, then VSH and porosity.

- `gr_hole_corr` before `vsh_gr`: the gamma-ray VSH reads the hole-corrected curve once it
  exists (median 0.5415; 0.535 on the raw curve).
- `vsh_dn` before `vsh_gr`, so the gamma-ray VSH is the one standing for what follows.
- The four porosity chapters (`phi_den`, `phi_dn`, `phi_dnbk`, `phi_son`) quote a run with **no
  exclusion flags**: density porosity on all 1185 samples, median PHIE 0.0848, three wells
  degraded by the shale ceiling. Their flag fields are set to `(none)`. With the flags set the
  same run gives 573 samples and three clean wells.
- `fill_gaps` quotes PHIE **with** the exclusion (573 finite samples, 594 after filling), so
  density porosity is run once more with its flags (`phi_den_flags`, no picture) before it.

Run list: `ftemp_grad precalc badhole condflag nphimat gascorr gr_hole_corr nphi_env_corr
rhob_hole_corr log_predict depth_shift splice despike smooth clip flip bed_detect vsh_dn vsh_gr
phi_dn phi_dnbk phi_son phi_den ssc sspw phi_den_flags fill_gaps`

**State 2: permeability, rock typing, facies, unconventional.** The density-neutron VSH is the
one standing, and density porosity carries its exclusion flags (PHIE_DEN median 0.1627 on 573
samples).

Run list: `vsh_dn~ phi_den_flags perm_wyllie_rose perm_coates perm_transform rocktyping
lucia_rfn pittman_rx rt_cutoff electrofacies gmm_facies block toc_passey kerogen normalize!
normalize rt_cutoff! toc_passey! perm_coates!` (Normalize reads the gamma ray alone and fits
any state.)

A refused-run picture is checked against the refusal its chapter quotes. Three matched word
for word; the Coates chapter quoted the module's own refusal where the pane now stops a blank
required field first, and its text was brought up to the pane's line.

**State 3: the saturation equations.** The standing PHIE and PHIT are the SONIC module's,
computed with its exclusion flags while the density-neutron VSH stood (`phi_son_flags`, no
picture); the gamma-ray VSH is then restored for the saturation runs. Medians on 573 samples:
SWT_ARCH 0.3811, SWE_ARCH 0.0626, SWE_INDO 0.6615, SWE_SIM 0.7008, and Archie's wet sand
0.4549.

The Porosity Ceiling chapter belongs here too: on this porosity its ceiling of 0.27 caps
exactly the 12 samples the chapter quotes. On density porosity the same run also ends
"3 clean" and caps none, which is how it was first retaken in the wrong state: **an outcome
line that matches is the weakest check a picture can pass; the chapter's own count or median
is the check.**

Run list: `vsh_dn~ phi_son_flags vsh_gr~ sw_arch sw_indo sw_sim phimax phimax!`

It was found in SQL, not by running: Archie with a = 1 and m = n = 2 is
`sqrt(RW / (PHIT^2 * RT))` limited to the floor, computed against every stored porosity curve
in one query. One candidate gave the chapter's wet-sand median exactly and still carried the
wrong effective porosity, so a state is settled only when all of a chapter's numbers agree.

**Not yet identified.** `thin_bed_ts` and `gip` match their outcome lines in several states
but their quoted medians in none tried so far. They are not retaken until their state is found
the same way.

## Rules the driver keeps

- **A dropdown takes the option named exactly, before one that merely starts with the text.**
  Asked for `GR`, a first-match rule took a leftover curve whose name begins with GR; the run
  was refused only because that curve happened to be empty.
- **One module pane is open at a time**, the left column is set to its width, and Wells and
  Processing are the tabs in front.
- **A picture at a larger scale than 1:500 starts at the reservoir**, as the guide's do.
- **Sources is off**, and the page text is searched for a drive path before a result picture is
  taken: a guide picture must not show a path of the machine it was taken on.
- **A value is typed only where the chapter's text or its old picture shows it.** Three fields
  have no default and are read off the old picture; every other typed value is the module's
  default or is stated in the chapter.

## The first-hour chapter

Its ten pictures are taken on a project of their own, built the way the chapter has the reader
build it: a new project named SANDI-Field, the three example LAS files, the tops file, then one
run of VSH from Gamma Ray. The steps are the scripts in `first_hour/`, run through `page.mjs`
in their numbered order; each picture is taken with `--size --shot <name>` after its step.

- **The import dialog is pictured on an empty project with an empty job list.** The job list
  belongs to the running application, not to the project, so the application is restarted
  before that picture and again before the pane picture.
- **The chapter's numbers were read back from this project.** A fresh project has no
  hole-corrected gamma ray, so the run clamps 46, 44 and 39 samples, not the 72, 75 and 83 the
  VSH chapter quotes for its own state. The LAS export report (395 rows, 12 of 17 held curves,
  727 values reduced) is the chapter's to the digit.
- **The tops are the example file's** (TOP_SAND_A, TOP_SAND_B, TOP_SHALE_2). The module
  chapters' project carries other tops, set by `project.mjs`.

## The tool chapters

A tool chapter's picture is a pane in some state, not a module pane before and after its run,
so each is a short script in `tool_chapters/`, run through `page.mjs` on the module chapters'
project. Ten pictures of eight chapters are retaken so far (histogram, crossplot, Vega chart,
field map, log view, composite, flow units, equation editor).

- **A pane opens in the window that is active, and a script cannot make an empty window
  active.** `openRight` makes the Inspector's window on the right the landing place: open the
  Inspector, bring it to the front, open the pane, close the Inspector. A window's + menu opens
  its entry in that window.
- **The window size set by `--size` lasts for one call.** A call that takes a picture passes it.
- **A pane's tabs share one content box, and an inactive tab is not in the page.** Read or
  measure a pane with its own tab in front.
- **Changing the Equation Editor's language rebuilds its script editor**; wait before typing.
- **Each script's numbers were compared with its chapter's** (388 points, P5 43.51 and P95
  111.8, "3 located - UTM 50S", five units from 35 plugs with FZI 0.954 to 3.669, "3/3 well(s)
  succeeded, 1185 rows written.").

## The field wells A to D

From 2027-01-02 the chapters are being redone on four wells of a field study, renamed A to D
(field SANDI). Their project is built outside the repository and no file of it is here; a
recipe under `recipes/field/` can only be run by someone who holds that project.

- The project's imported logs are in the log set LQC, and a chapter's run writes to GUIDE.
  A recipe therefore sets `INPUT LOG SET`, `OUTPUT LOG SET`, the input curves by name and,
  where the study used one, the mask.
- A formation's parameters are its own zone parameters. The values a recipe types are the
  pane's whole-well fallback; check after a run whether the fallback reached any result.
- A field recipe names the top its pictures start at (`goto_top`): the driver chooses it in
  the Tops pane, which scrolls the log there. `top` (a wheel scroll in the example wells'
  units) is still read where a recipe gives no `goto_top`; it did not land on the same depth
  twice on these wells.
- A field the pane ships blank is typed with a fallback whose source the chapter states.
  After a run list, compare each chapter's outputs by hash with the study's own curves of the
  same step.
- No recipe reads an input called PHIE, PHIT, SWE or SWT: well A's delivered set holds
  curves under those names and a run that names the set as its input would read them. Each
  chapter names its limited outputs after its method (the labels of the Output curves box
  are recipe fields like any other).
- A top that is already chosen is released before it is chosen again; a click on a chosen
  top un-chooses it and the log stays where the new layout put it.
- After a run list, make one strip of the log-view top of every picture and look at it.
- The order matters as it does on the example wells: the density-neutron VSH writes the
  limited VSH too, so the gamma-ray VSH is run again after it (no picture), and density
  porosity is run last so that it is the standing PHIE and PHIT.
- Restart the application before a run list, so the Processing panel holds only the chapter's
  own job, and acknowledge the project's saved-equations notice once.
- Before any picture: every text column of the project is searched for the study's names.

- A track that is on a log axis is titled without "(log)": the application adds it.
- A recipe file may hold a refused run before the run itself (`perm_coates.json`): the
  refused entry leaves a required field blank and names its picture in `refused`.

Redone: `vsh_gr`, `vsh_dn`, `phi_den`, `phi_dn`, `phi_dnbk`, `phi_son`, `sspw`, `sw_arch`,
`sw_indo`, `sw_sim`, `perm_wyllie_rose`, `perm_coates`, `perm_transform`, `rocktyping`,
`lucia_rfn`, `pittman_rx`, `despike`, `smooth`, `clip`, `fill_gaps`, `flip`, `block`,
`bed_detect`, `electrofacies`, `gmm_facies`.

### Tool chapters on the field wells

Their scripts are in `tool_chapters/field/` and are run through `page.mjs` like the example
wells' scripts. A script reads constants that the caller writes in front of it (`WELL`,
`SCALE`, `GOTO`, `MD`, `DATUM`, `MIN`, `MAX`, `ZONE`, `PHI`, `M`, `ARW`); the first lines of
each script say which.

- `logview.js`: well D, `SCALE` 200 at `MD` 5728 (the cored sand) and `SCALE` 5000 from the
  top. Well A's cored sand has no neutron log, so it shows no crossover.
- `hist.js`, `xplot.js` then `xplot_apply.js`, `vega.js`: well D, the whole well. The
  histogram's numbers are P5 47.63, P50 84.07, P95 217.6, n 12674, and 9,966 of 12,674 shown;
  the crossplot's are 11,938 of 12,268 shown; the Vega chart says 12,268 points.
- `pickett.js` then `pickett_line.js`: well A, zone Lower TAF, porosity SM_PHIE, then M 1.84
  and a.Rw 0.162 typed. The box reads 349 of 380.
- `correlation.js`: GR on 0 to 300, on measured depth and flattened on the Upper TAF. It
  sets the pane, closes it and opens it again, and the picture is of the restored pane.
- `open.js` opens any pane from the + menu of the log view's window (`ITEM`, `TITLE`, `WELL`)
  and outlines its controls; it is the first step of a tool chapter that has no script yet.
- `map.js` is written and its chapter is not redone: the project holds a position for two
  of the four wells.
- `sandimin_1_open.js` to `sandimin_4_show.js`, in order: open the pane on well A; choose the
  parameter set `A - Upper TAF`, input set LQC, zone Upper TAF, and tick Reconstruction QC and
  Normalised volumes; type the output set GUIDE, pin the well and run; show the layout
  `Guide SandiMin` (four tracks cut from the project's saved twelve-track layout, a project
  document that is not in the repository) at the Upper TAF top. It reads 844 samples,
  incoherence 1.350, and 27 plugs in the core table.

- After `open.js`: `statistics.js` (Curve Summary of `CURVES` on every well, 25 rows),
  `dbinspector.js` (Computed Curves, then the integrity check: 5 wells, 7 classes, 0
  findings), `catalog.js` (the Curve Catalog tab, 427 curves on well A), `history.js` (the
  record scrolled to the entry that starts with `FROM`), `sql.js` (types `SQL` and runs it;
  the chapter's query returns 5 rows, an UPDATE is refused), `hfu.js` (`K` 5: five units from
  323 plugs, 767 skipped) and `lorenz.js` (well D, `PHI` PHIE_DEN_LIM, `PERM` PERM_XFM,
  `FROM` 5212 `TO` 5933: 7 units from 1400 samples, coefficient 0.857). The Zones and
  Versions pictures are `open.js` alone, on well A.
- `datasets.js`: the Data Sets dialog of well E.

A fifth well, E, was added to the project on 2027-01-03; pictures taken before that show four
wells in the Wells pane.

Redone: `tool_log_view`, `tool_histogram`, `tool_crossplot`, `tool_vega`, `tool_pickett`,
`tool_correlation`, `tool_sandimin`, `tool_statistics`, `tool_zones`, `tool_data_sets`,
`tool_inspector`, `tool_versions`, `tool_db_inspector`, `tool_sql_query`,
`tool_processing_history`, `tool_hfu`, `tool_lorenz`; and of the Prep book `ftemp_grad`,
`precalc`, `badhole`, `gr_hole_corr`, `rhob_hole_corr`, `nphi_env_corr`, `condflag` (well D,
from the Upper TAF top; run in that order, because the neutron correction reads the
temperature of Pre-Calculation and the conditioning flags read the bad-hole flag); then
`nphimat`, `gascorr`, `log_predict`, `depth_shift`, `splice`, `normalize` (a refused entry
with the reference pair blank, then the run) and `formation_code` (well A at 1:5000).
Depth Shift and Splice take their depth in metres: the recipes type 0.6096 and 1615.44 on
these feet wells. `phimax` (a refused entry in linear mode, then the constant ceiling 0.5 on
PHIE_DEN, well D at 1:1000) and `brittleness` (a refused mineral entry, then the elastic
route; pictures on well E, the only well with a shear sonic; the elastic entry sets the clay
input back to (none)).

Five more tool chapters (2027-01-03), each one script run after `open.js`:
`tool_thomeer_fit` (`thomeer.js`: RUN ON All, 19 plugs of wells A to D), `tool_equation_editor`
(`eq.js` with `INPUT_SET = "LQC"`: saves GR_INDEX, runs it on well A and then on all wells,
answering the custody prompt), `tool_composite` (`composite.js` with `SCALE`: the Standard
layout of well A; the picture is the 1:1000 render), `tool_sessions_layouts` (`sessions.js`
with `NAME`: saves a session with the Inspector open and leaves the Open Session dialog up for
the picture; close it afterwards) and `tool_diagnostics` (`diagnostics.js` with `HOW`: false
for the picture; true builds well A's curve history, 49 million characters, so build the
short report again before going on). `reframe.js` is kept for the Reframe chapter, which is
not retaken: on these wells the sampling check fails for a delivered set.

`tool_workflow_builder`: `workflow.js` builds the chain from `STEPS` (a module and the editor
rows to set, keyed by the start of the row's label), sets the scope (`SCOPE`: "All" or the
wells to tick under Custom), the input and output log sets and the custody fields, saves it as
`NAME` and runs it. The chapter's chain is three module recipes' values; run it on A to D
(well E lacks one input and the whole chain is refused). `workflow_show.js` takes the two
pictures: `MODE = "chain"` (editors closed, Sources off) and `MODE = "params"` (Sources on,
the editor of step `STEP` open, the catalogue of `PARAM` expanded). Run the chain mode again
afterwards: it switches Sources off. `tool_facies_tie`: `faciestie.js` with `PREDICTED` and
`REFERENCE`, RUN ON All.

`tool_depth_reg` and `tool_tops_editor` apply changes, so their applied steps run on a COPY
of the project (copy the project file, open the copy with the switch script, never the
project). `depthreg.js` (`LOG`, `CORE`) proposes a shift for the selected well and never
presses Apply; the pane keeps the well it was opened on, so close it and open it again for
each well. The chapter's staged run: Shift Core +3 ft on well A in the copy, `depthreg.js`
(the picture), then the proposal edited to -3.00 and applied by hand in the pane.
`topsauto.js` (`MARKERS`, `LOG`, `METHOD`, `WINDOW`, `SEARCH`) correlates the source well's
ticked tops to the other wells and never presses Apply; scroll the table to its top before
the picture.

`tool_ml`: `ml.js` (`INPUT_SET`, `INPUTS`, `TARGET`, `ALGO`, `BLIND`, `SEED`, `OUT`, `SOURCE`)
sets the Input and Model sections, holds whole wells blind, answers the custody dialog and
waits for the scores. The dialog opens several seconds after Run Model, so the script waits
for it. The chapter's run: LQC, GR + NPHI + RHOB -> DT, `regression:rf`, 30 % blind, seed 42,
output DT_RF; about four minutes on the five wells. The picture is the Results section
scrolled to its top.

Before a run list: no well pinned, no tool pane open in the log view's window, the
application restarted. A recipe's `well` is matched by the start of the well's row.

## Still to do

One refused-run picture (`gip!`, with its chapter), the crossplot pictures, `midplot` (its text says dolomite 2.85 and
its old picture 2.87; not retaken until that is settled), the calibration chapters (`sw_rtc`,
`sw_imts`, `sw_height`), `thin_bed_ts`, `gip`, and the tool chapters not listed above. Seven of those
(plates, core photographs, pore area, mineral classifier, photo log, plug QC, plate details)
need picture deliveries that are not in the example folder. (`brittleness` fits any
state: its run is refused for inputs the delivery does not carry.)
