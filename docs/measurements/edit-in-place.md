---
type: Measurement
title: Editing one point of a large collection
status: stable
---

# Editing one point of a large collection

[Partial redraws](../issues/spatial-invalidation.md) make a small edit cheap at a fixed camera. This replay moves one point and asks what happens when it shares a source with 100,000 others, and whether the shape of the declaration matters.

## Results

These timings describe `b9534c9` with `immutable: true`. The [earlier replay](#before-the-changes) used `7167192`.

All points are circles of radius 4 px in a 512 × 512 view at z14 and DPR 1. The moving point is declared in one of three ways. **Shared** puts it in the same `FeatureCollection` as the other points. **Own** gives it a separate source holding a `FeatureCollection` with one feature. **Bare** gives it a separate source whose `data` is the `Feature` itself. Times are medians in milliseconds with queries enabled.

| Points | In view | Shared, submit / render | Own, submit / render | Bare, submit / render |
| ---: | --- | ---: | ---: | ---: |
| 1,000 | All | 0.05 / 0.07 | 0.03 / 0.07 | 0.02 / 0.08 |
| 10,000 | All | 0.77 / 0.24 | 0.05 / 0.15 | 0.10 / 0.20 |
| 100,000 | All | 6.10 / 0.90 | 0.11 / 0.84 | 0.15 / 0.96 |
| 100,000 | About 1 in 400 | 5.47 / 0.16 | 0.03 / 0.07 | 0.03 / 0.07 |

**Submission still grows with the collection.** The session scans all features to find the change, even though the unchanged objects are reused. The time does not depend on how many points are visible. [Earlier measurements](structural-edits/geojson-submit.md) saw the same scan at 10,000 points.

**Rendering no longer depends on where the point is declared.** The three declarations now differ by about the noise of a run. The remaining time grows with the points in view, since every draw visits the circles of a tile to find those inside the dirty rectangles.

## Before the changes

The same replay at `7167192` gave these times for 100,000 points in view.

| Source | Submit / render before | Submit / render after | What changed |
| --- | ---: | ---: | --- |
| Shared | 31.45 / 16.24 | 6.10 / 0.90 | [#409](https://github.com/MIERUNE/ml2drender/pull/409) stopped building a table of all IDs. [#408](https://github.com/MIERUNE/ml2drender/pull/408) updates the tile and query records in place. |
| Own | 0.08 / 0.85 | 0.11 / 0.84 | |
| Bare | 0.12 / 58.40 | 0.15 / 0.96 | [#410](https://github.com/MIERUNE/ml2drender/pull/410) redraws only the old and new positions when a small source is replaced. |

The moving point stays inside one tile here. This replay does not cover changes to the number of clipped features in a tile, which force a rebuild. The [original results](https://github.com/MIERUNE/ml2drender/blob/8b71c44/docs/measurements/edit-in-place.md#results) include smaller collections and a sparse view.

At `7167192`, replacing a bare marker discarded the retained frame. The session still replaces the whole source because `featureDiff` only patches pairs of `FeatureCollection` values. The renderer can now [repaint just the affected regions](../issues/spatial-invalidation.md#replacing-a-small-geojson-source) even without an ID. A separate [#410 benchmark](https://github.com/MIERUNE/ml2drender/pull/410) measured 58.5 to 0.79 ms per render for a bare marker over 100,000 visible points.

## Reproduction

[The replay](edit-in-place.ts) ran at `b9534c9` with Node 26.13.0 and Rust 1.100 on macOS arm64. From the repository root with dependencies installed, run

```sh
cargo build --locked -p ml2drender-wasm --profile wasm --target wasm32-unknown-unknown
node docs/measurements/edit-in-place.ts 100000
```

Each case discards eight moves and reports the median of the next 40. `submit` covers the session call after the style object has been built. `render` covers the call through RGBA delivery. Presentation is excluded. Every eighth frame matched a fresh session byte for byte and returned the same query results in a box around the moving point. The 100,000-point rows show the second of two runs. The first gave 6.96 / 1.09, 0.16 / 0.99 and 0.13 / 0.92 ms with all points in view. The smaller counts ran once. Treat small differences as noise.

## First edit

The [first-edit replay](first-edit.ts) compares `671f41c` with sparse row replacements. All points are visible in one immutable, queryable collection. The moving point draws last in a contrasting color. Each session opens the map, moves the point once, then moves it eleven more times. Every frame matched the control in RGBA and ordered query IDs at both the old and new positions. The first move also matched a fresh draw.

| Points | Build | Open | First submit | First render and present | First total | Repeat |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 10,000 | Control | 39.71 | 5.38 | 8.65 | 13.94 | 0.86 |
| 10,000 | Sparse | 39.50 | 2.23 | 8.74 | 11.00 | 0.88 |
| 100,000 | Control | 500.36 | 42.18 | 75.62 | 117.81 | 2.20 |
| 100,000 | Sparse | 506.12 | 7.98 | 76.37 | 84.16 | 2.22 |

With 100,000 points the first submission saved about 34 ms. For same-position replacements the session checks ID uniqueness once with a set. Both sides keep numeric IDs as numbers. The renderer builds the ID lookup on demand and [stores changes separately](geojson-updates.md#how-the-index-changes). The first edit still requires a full render. Small differences at open and on subsequent moves are inconclusive.

Wasm linear memory grew from 16.25 to 18.31 MiB on the first edit at 10,000 points in both builds. At 100,000 points both already used 141.19 MiB at publication, above a 128 MB isolate budget. These are allocated pages at frame boundaries, excluding the JS heap. The module grew by 9,263 bytes, or 2,866 with `gzip -9n`.

Measurements used macOS arm64, Node 26.13.0, Rust 1.100.1, a 512 × 512 view at z14 and DPR 1. Values are independent medians in milliseconds over eleven pairs with alternating order after one warm-up per build. Repeat uses each session's median of eleven moves. Timing includes assembling the declaration from prebuilt features through presentation, excluding Wasm compilation and queries. The table uses the run after concurrent builds finished.

Build both checkouts with the Cargo command above. From the candidate checkout, set `control` to the path of the checkout at `671f41c` and run

```sh
wasm=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
for count in 10000 100000; do
  node --expose-gc docs/measurements/first-edit.ts "$control" "$control/$wasm" "$wasm" 11 "$count"
done
```
