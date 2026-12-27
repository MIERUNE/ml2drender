---
type: Measurement
title: Moving and resizing a single GeoJSON feature
status: stable
---

# Moving and resizing a single GeoJSON feature

[Editing a large collection](edit-in-place.md) measures the cost of changing a single row. Here the same edit also changes the paint extent. A point gets a new radius or a line gets a new width from its `size` property. The previous frame must be cleared out to the old extent and the new shape must fit inside the redraw region.

## Paired Wasm replay

Both builds used the TypeScript session from `2ce2640` with `immutable: true` and `progressive: false`. The baseline Wasm was `5dd0eef` (including #408 and #411 with the line query build fix). The candidate also tracks the maximum observed paint padding and updates the picking index for affected rows. The fixed 512 × 512 view at pixel ratio 1 shows a background and one GeoJSON layer. Each step replaces one feature in a new array and retains the other feature references.

Each cell gives the two run medians in milliseconds. The replay alternates which build runs first and reverses the initial order for the second run. Each run times 11 frames after three warm-up frames. Draw includes render and presentation with an empty callback. Total runs from the start of submit through presentation and excludes input construction and the query itself. Medians are computed independently.

| Layer | Picking | Baseline draw | Candidate draw | Baseline total | Candidate total |
| --- | --- | ---: | ---: | ---: | ---: |
| 100,000 points | Off | 81.82 / 82.40 | 0.69 / 0.72 | 87.28 / 88.55 | 5.65 / 5.64 |
| 100,000 points | On | 88.86 / 89.37 | 0.69 / 0.66 | 93.74 / 94.27 | 5.59 / 5.48 |
| 20,000 lines | Off | 8.86 / 9.11 | 1.45 / 1.54 | 10.29 / 10.53 | 2.83 / 2.91 |
| 20,000 lines | On | 19.64 / 19.58 | 2.45 / 2.23 | 21.38 / 21.16 | 3.92 / 4.09 |

The replay confirmed that each submission was applied and each frame presented. All 112 frame pairs including warm-ups matched byte for byte. With picking enabled, the ordered feature and layer IDs in a 72 × 72 box around the edit matched in all 56 pairs. For points with picking enabled, submit alone still took 4.76 / 4.76 ms in the candidate. These results cover a single edit at a fixed camera. They do not predict pan, label placement, or bulk replacement performance.

The Wasm module changed from 5,336,059 to 5,333,617 bytes (-2,442), or from 1,874,543 to 1,873,936 bytes (-607) with `gzip -9n`.

## Reproduction

Run from the repository root with both revisions available. The measurement used Rust 1.100.1 with the wasm32-unknown-unknown target and Node 26.13. The two modules share a fixed session implementation so changes to JavaScript diffing do not enter the comparison.

```sh
tmp=$(mktemp -d)
mkdir -p "$tmp/base" "$tmp/docs/measurements"
git archive 5dd0eef | tar xf - -C "$tmp/base"
git archive 5dd0eef packages/ml2drender/src | tar xf - -C "$tmp"
cp docs/measurements/geojson-drag.ts "$tmp/docs/measurements/"
for tree in "$tmp/base" "$PWD"; do
    cargo build --manifest-path "$tree/Cargo.toml" --target-dir "$tree/target" \
        --profile wasm --target wasm32-unknown-unknown --locked -p ml2drender-wasm
done
module=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
for order in normal reverse; do
    node "$tmp/docs/measurements/geojson-drag.ts" "$tmp/base/$module" "$PWD/$module" "$order"
done
```
