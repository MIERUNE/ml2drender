---
type: Measurement
title: Editing one point of a large collection
status: stable
---

# Editing one point of a large collection

[Partial redraws](../issues/spatial-invalidation.md) make a small edit cheap when the edited feature has a source of its own. This replay moves one point at a fixed camera and asks what happens when it shares a source with 100,000 others, and whether the shape of the declaration matters.

## Results

These timings describe `7167192`, before the renderer could reuse a frame across a small source replacement.

All points are circles of radius 4 px in a 512 × 512 view at z14 and DPR 1. The moving point is declared in one of three ways. **Shared** puts it in the same `FeatureCollection` as the other points. **Own** gives it a separate source holding a `FeatureCollection` with one feature. **Bare** gives it a separate source whose `data` is the `Feature` itself. Times are medians in milliseconds with queries enabled.

| Points | In view | Shared, submit / render | Own, submit / render | Bare, submit / render |
| ---: | --- | ---: | ---: | ---: |
| 1,000 | All | 0.16 / 0.28 | 0.04 / 0.09 | 0.05 / 0.85 |
| 10,000 | All | 2.09 / 1.76 | 0.03 / 0.15 | 0.09 / 6.22 |
| 100,000 | All | 31.45 / 16.24 | 0.08 / 0.85 | 0.12 / 58.40 |
| 100,000 | About 1 in 400 | 33.23 / 2.72 | 0.02 / 0.07 | 0.03 / 0.26 |

Without queries, rendering the shared collection of 100,000 points in view took 5.53 ms. Submission was similar.

**The session finds the change by scanning the collection.** With 100,000 points, `submit` costs more than drawing, even though the unchanged feature objects are reused. The time does not depend on how many points are visible. [Earlier measurements](structural-edits/geojson-submit.md) saw the same scan at 10,000 points.

**The edited layer is still processed as a whole.** Only the dirty pixels are repainted, but the query records of the edited source are rebuilt for the entire view. That accounts for most of the difference between 5.53 and 16.24 ms. The replay does not divide the remaining time.

**A bare feature caused a full redraw in this replay.** `featureDiff` in `packages/ml2drender/src/snapshot.ts` only patches pairs of `FeatureCollection` values. At the measured revision, replacing the source data also discarded the retained frame.

In a later [#410 benchmark](https://github.com/MIERUNE/ml2drender/pull/410), the median render time for a bare marker over 100,000 visible points fell from 58.5 to 0.79 ms. The marker had its own source. [Small source replacements](../issues/spatial-invalidation.md#replacing-a-small-geojson-source) can now repaint just the affected regions, even without a feature ID.

## Reproduction

[The replay](edit-in-place.ts) ran at `7167192` with Node 26.13.0 and Rust 1.100 on macOS arm64. From the repository root with dependencies installed, run

```sh
cargo build --locked -p ml2drender-wasm --profile wasm --target wasm32-unknown-unknown
node docs/measurements/edit-in-place.ts 100000
```

Each case discards eight moves and reports the median of the next 40. `submit` covers the session call after the style object has been built. `render` covers the call through RGBA delivery. Presentation is excluded. Every eighth frame matched a fresh session byte for byte and returned the same query results in a box around the moving point. The table shows the second of two runs on a machine that was also doing other work. The first run gave 33.92 / 17.22, 0.11 / 0.87 and 0.11 / 59.39 ms for 100,000 points in view, and one 10,000-point submission reached 6.80 ms. Treat small differences as noise.
