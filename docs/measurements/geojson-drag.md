---
type: Measurement
title: Moving and resizing a single GeoJSON feature
status: stable
---

# Moving and resizing a single GeoJSON feature

[Editing a large collection](edit-in-place.md) measures the cost of changing a single row. Here the same edit also changes the paint extent. A point gets a new radius or a line gets a new width from its `size` property. The previous frame must be cleared out to the old extent and the new shape must fit inside the redraw region.

## Paired Wasm replay

Both builds used the TypeScript session from `b40b59c` with `immutable: true` and `progressive: false`. The baseline Wasm was `c9496f5` (#408). The candidate also tracks the maximum observed paint padding and updates the picking index for affected rows. The fixed 512 × 512 view at pixel ratio 1 shows a background and one GeoJSON layer. Each step replaces one feature in a new array and retains the other feature references.

Each cell gives the two run medians in milliseconds. The replay alternates which build runs first and reverses the initial order for the second run. Each run times 11 frames after three warm-up frames. Draw includes render and presentation with an empty callback. Total runs from the start of submit through presentation and excludes input construction and the query itself. Medians are computed independently.

| Layer | Picking | Baseline draw | Candidate draw | Baseline total | Candidate total |
| --- | --- | ---: | ---: | ---: | ---: |
| 100,000 points | Off | 122.78 / 123.59 | 1.08 / 1.08 | 129.46 / 129.43 | 6.72 / 7.28 |
| 100,000 points | On | 133.87 / 133.81 | 1.09 / 1.07 | 139.62 / 139.57 | 6.78 / 7.15 |
| 20,000 lines | Off | 13.84 / 13.63 | 2.17 / 2.14 | 15.42 / 15.24 | 3.85 / 3.98 |
| 20,000 lines | On | 28.23 / 28.61 | 3.26 / 3.12 | 30.47 / 30.43 | 5.19 / 4.87 |

All 112 frame pairs including warm-ups matched byte for byte. With picking enabled, the ordered feature and layer IDs in a 72 × 72 box around the edit matched in all 56 pairs. For points with picking enabled, submit alone still took 5.83 / 5.95 ms in the candidate. These results cover a single edit at a fixed camera. They do not predict pan, label placement, or bulk replacement performance.

The Wasm module grew from 5,322,255 to 5,342,605 bytes (+20,350), or from 1,869,304 to 1,875,947 bytes with `gzip -9n` (+6,643).

## Reproduction

Run from the repository root with both revisions available. The measurement used Rust 1.100.1 with the wasm32-unknown-unknown target and Node 26.13. The two modules share a fixed session implementation so changes to JavaScript diffing do not enter the comparison.

```sh
tmp=$(mktemp -d)
mkdir -p "$tmp/base" "$tmp/docs/measurements"
git archive c9496f5 | tar xf - -C "$tmp/base"
git archive b40b59c packages/ml2drender/src | tar xf - -C "$tmp"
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
