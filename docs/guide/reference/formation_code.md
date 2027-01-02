<!-- GENERATED — do not hand-edit. Regenerate with `node tools/gen-module-reference.mjs` (source: `docs/generated/module_manifests.json`, kept fresh by `manifest_reference_test.rs`). Hand-written prose belongs in `notes/<module>.md`. -->

# Formation Code

Module id `formation_code` · category **Prep** · [reference index](README.md)

Writes FORMATION, a class curve: at each depth, the number of the formation the depth lies in, taken from the well's zones. The numbers follow one order for the whole project, shallow to deep, so a formation has the same number in every well whatever depth it lies at there. The order is read from the wells' own sequences: a formation comes before another when it is the shallower of the two in most of the wells that hold both. Use it as an input curve of a prediction, so the model is told which formation a sample is in and does not have to guess it from depth; as a class track in the log view; or to colour a crossplot. A number, once given, stays: a formation that appears later is added after the last one. Choose REBUILD to order every formation again from the zones as they are now, then run this on every well again and refit any model that read FORMATION, because the numbers may have moved. A depth in no zone gets no value. Build zones first (Zones pane, From Tops).

## Input curves

| Role | Description | Resolves to | Required | Notes |
|---|---|---|---|---|
| REF | A curve of the log set to write on | `GR` | yes | — |

## Options

### OPT_ORDER

Formation order (KEEP the stored numbers, or REBUILD them from the zones)

- **Choices:**
  - `KEEP`
  - `REBUILD`
- **Default:** `KEEP`

## Output curves

| Name | Description |
|---|---|
| FORMATION | Formation number (one order for the project, shallow to deep) |
