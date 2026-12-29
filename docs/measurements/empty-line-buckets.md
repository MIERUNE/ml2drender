---
type: Measurement
title: "Empty line buckets"
status: stable
---

# Empty line buckets

`draw_line` used to evaluate translation, paint, dash textures and thin-line setup for every tile before asking the bucket cache for its geometry. Most line layers have nothing to draw in a given tile: on the second render of the same Bright view at z15.25 (512 × 512, DPR 1), 221 of 244 line buckets were empty, and 11 of 12 dash textures belonged to layers with no lines. Basic had 37 of 40 empty line buckets.

The renderer now looks up the cached bucket first and skips the tile when it is empty. A missing bucket is built as before. The cache key and its invalidation are unchanged, so an empty bucket is only reused where a non-empty one would be.

## Results

Main-thread CPU time of `renderView` until the RGBA buffer is available, Wasm SIMD on Node.js 26.13.0 (V8, macOS arm64), base `d137b3d`. Each frame renders both builds in alternating order. The saving is the median of per-pair savings within a process, then the median over three processes. Positive means faster. All rendered frames were byte-identical between the builds.

| Scenario | Base CPU p50 | Saving | Per process |
| --- | ---: | ---: | --- |
| Bright still | 3.314 ms | 5.47% | 4.88, 5.47, 5.54 |
| Bright pan | 3.151 ms | 4.79% | 3.26, 8.34, 4.79 |
| Bright zoom | 3.719 ms | 6.33% | 6.33, 6.04, 7.80 |
| Bright rotate | 3.361 ms | 4.99% | 6.90, 4.99, −0.16 |
| Bright, 4 tiles refetched every frame | 7.626 ms | −1.33% | −1.33, −0.77, −4.31 |
| Bright, one tile switched each frame | 5.556 ms | 0.55% | 2.45, −0.59, 0.55 |
| Bright, 4 tiles revisited | 5.131 ms | 3.03% | 4.16, 3.03, −1.88 |
| Basic pan | 1.046 ms | 2.10% | 2.10, 2.63, 0.97 |

A same-binary run (one process) gave −2.26% to 3.27% across the scenarios, so only the still, pan and zoom gains are clearly outside that range. Scenarios that rebuild their buckets every frame cannot benefit and show no measurable change. The saving is about 0.15 to 0.2 ms per Bright frame.

`ml2drender_wasm.wasm` (`--profile wasm`) grows from 4,076,515 to 4,076,671 bytes, and from 1,521,408 to 1,521,415 bytes with `gzip -n -4`.

The counts come from a test-only counter patch at `a2ed69a`. They were not measured again at `d137b3d`.

## Reproduce

Use two worktrees with `fixtures/render` present, one at the base and one with this change. Check the inputs, then build both and compare. The two Open Sans stacks that are not in the fixtures are replaced with Noto Sans Regular.

```sh
(cd "$HEAD/fixtures/render/assets" && shasum -a 256 -c "$PWD/docs/measurements/empty-line-buckets/assets.sha256")
for root in "$BASE" "$HEAD"; do
  (cd "$root" && cargo build --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm)
done
cd docs/measurements/empty-line-buckets
mkdir pairs
scenarios=still,pan,zoom,rotate,fresh,switch,revisit,basic/pan
for i in 1 2 3; do
  node --no-liftoff --no-wasm-lazy-compilation frame-cost.mjs pair "$BASE" "$HEAD" $scenarios > pairs/line-$i.ndjson
done
node --no-liftoff --no-wasm-lazy-compilation frame-cost.mjs pair "$BASE" "$BASE" $scenarios > pairs/aa-1.ndjson
node report.mjs pairs > summary.csv
```

[frame-cost.mjs](empty-line-buckets/frame-cost.mjs) loads the Berlin tiles and styles used by `scripts/bench-continuous.ts`. It replays the trajectory in `examples/browser/replay/trajectory.ts` for pan, zoom and rotate (60 frames each), and uses a fixed 60 Hz renderer clock with 180 ms fades. Warm-up and measured frame counts are in the script. It asserts that both builds produce the same RGBA for every measured frame. [report.mjs](empty-line-buckets/report.mjs) writes [summary.csv](empty-line-buckets/summary.csv). Absolute times vary with machine load, so compare only within a process.
