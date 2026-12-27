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
| 100,000 points | Off | 81.908 / 82.729 | 0.721 / 0.799 | 87.215 / 87.958 | 5.906 / 5.896 |
| 100,000 points | On | 89.733 / 89.550 | 0.774 / 0.736 | 94.706 / 95.063 | 5.625 / 5.776 |
| 20,000 lines | Off | 9.234 / 9.234 | 1.505 / 1.503 | 11.158 / 10.681 | 2.978 / 2.882 |
| 20,000 lines | On | 20.604 / 19.768 | 2.591 / 2.246 | 22.714 / 21.806 | 4.393 / 3.801 |

The replay confirmed that each submission was applied and each frame presented. All 112 frame pairs including warm-ups matched byte for byte. With picking enabled, the ordered feature and layer IDs in a 72 × 72 box around the edit matched in all 56 pairs. For points with picking enabled, submit alone still took 4.976 / 4.979 ms in the candidate. These results cover a single edit at a fixed camera. They do not predict pan, label placement, or bulk replacement performance.

With separate clean build directories, the Wasm module grew from 5,324,785 to 5,333,617 bytes (+8,832), or from 1,870,805 to 1,873,936 bytes (+3,131) with `gzip -9n`.

## Reproduction

Run from the repository root with both revisions available. The measurement used Rust 1.100.1 with the wasm32-unknown-unknown target and Node 26.13. The two modules share a fixed session implementation so changes to JavaScript diffing do not enter the comparison.

```sh
tmp=$(mktemp -d)
mkdir -p "$tmp/base" "$tmp/docs/measurements"
git archive 5dd0eef | tar xf - -C "$tmp/base"
git archive 5dd0eef packages/ml2drender/src | tar xf - -C "$tmp"
cp docs/measurements/geojson-drag.ts "$tmp/docs/measurements/"
for build in base candidate; do
    tree="$PWD"
    if [ "$build" = base ]; then tree="$tmp/base"; fi
    cargo build --manifest-path "$tree/Cargo.toml" --target-dir "$tmp/$build-target" \
        --profile wasm --target wasm32-unknown-unknown --locked -p ml2drender-wasm
done
module=wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
for order in normal reverse; do
    node "$tmp/docs/measurements/geojson-drag.ts" "$tmp/base-target/$module" "$tmp/candidate-target/$module" "$order"
done
```
