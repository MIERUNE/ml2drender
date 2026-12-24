---
type: Measurement
title: "Empty fill groups"
status: stable
---

# Empty fill groups

On a repeated Bright view at z15.25 (512 × 512, DPR 1), 31 of 68 fill passes prepared a tile whose draw groups were empty. In 11 of 37 tiles passed to the outline pass, the outline was empty too. `draw_fill` now skips a tile with no groups before it borrows its scratch buffers. It also keeps a tile out of the outline pass when it has no outlines.

The off-screen test for each polygon projected all four corners of its bounds. With north up and no projection warp, `world_to_screen` scales and translates each axis independently. Two opposite corners then give the same four extrema with the same rounding. Rotated views still project four corners. Projected views keep their own test.

## Results

Main-thread CPU time of `renderView` until the RGBA buffer is available. The setup is Wasm SIMD on Node.js 26.13.0 (V8, macOS arm64), base `6c6f655`. The method matches [empty-line-buckets.md](empty-line-buckets.md). Every rendered frame was byte-identical between the builds.

| Scenario | Base CPU p50 | Saving | Per process |
| --- | ---: | ---: | --- |
| Bright still | 2.353 ms | 3.12% | 4.49, 3.12, 2.39 |
| Bright pan | 2.290 ms | 4.61% | 4.61, 4.73, 2.34 |
| Bright zoom | 2.701 ms | 3.48% | 4.97, 2.22, 3.48 |
| Bright rotate | 2.572 ms | −0.65% | −0.38, −1.05, −0.65 |
| Bright, 4 tiles refetched every frame | 6.051 ms | 0.22% | 0.22, −0.49, 2.45 |
| Bright, one tile switched each frame | 4.601 ms | 0.43% | 0.37, 0.43, 1.30 |
| Bright, 4 tiles revisited | 4.194 ms | 1.93% | 1.93, 3.62, 0.99 |
| Basic pan | 0.804 ms | 5.90% | 5.90, 5.78, 6.21 |

A same-binary run gave −0.90% to 3.53% across scenarios (3.53% for Basic pan). The gains are small and close to that range. They were positive in every process for still, pan, zoom and Basic pan. Rotation does not use the two-corner test and shows no gain.

`ml2drender_wasm.wasm` (`--profile wasm`) grows from 4,102,370 to 4,103,095 bytes, and from 1,526,301 to 1,526,508 bytes with `gzip -n -4`.

The counts come from a test-only counter patch at `a2ed69a`. They were not measured again at `6c6f655`.

## Reproduce

```sh
cd docs/measurements
mkdir pairs
scenarios=still,pan,zoom,rotate,fresh,switch,revisit,basic/pan
for i in 1 2 3; do
  node --no-liftoff --no-wasm-lazy-compilation empty-line-buckets/frame-cost.mjs pair "$BASE" "$HEAD" $scenarios > pairs/fill-$i.ndjson
done
node --no-liftoff --no-wasm-lazy-compilation empty-line-buckets/frame-cost.mjs pair "$BASE" "$BASE" $scenarios > pairs/aa-1.ndjson
node fill-empty-groups/report.mjs pairs > fill-empty-groups/summary.csv
```

Build both Wasm modules first, as in [empty-line-buckets.md](empty-line-buckets.md).
