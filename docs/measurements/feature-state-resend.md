---
type: Measurement
title: "Unchanged feature state"
status: stable
---

# Unchanged feature state

The Wasm package sends the caller's whole `featureState` array to the renderer for every render. It sends it again whenever a render resumes after a tile or glyph request. `set_feature_states_json` used to parse that JSON and build a table for each ID before finding out that nothing had changed. With 1,000 selected buildings this took about 1.3 ms per frame in Bright.

The renderer now keeps the JSON it last applied. Identical input returns before parsing. Any other change to the feature state clears the stored JSON: `set_feature_state`, `remove_feature_state`, `clear_feature_states`, and a style replacement that drops sources. The next call then parses again. The stored copy is as large as the last input. Hosts pass that input on every render anyway.

## Results

Main-thread CPU time of `renderView` until the RGBA buffer is available. The setup is Wasm SIMD on Node.js 26.13.0 (V8, macOS arm64), base `6c6f655`. The Bright style sets building colors from `["feature-state", "selected"]`. Each frame renders both builds in alternating order. The saving is the median of the per-pair savings within a process, then the median over three processes. Every rendered frame was byte-identical between the builds.

| Scenario | Base CPU p50 | Saving | Per process |
| --- | ---: | ---: | --- |
| No state, still | 2.441 ms | 0.89% | 0.89, 1.44, 0.16 |
| 1 selected, still | 2.606 ms | −1.12% | −0.08, −2.41, −1.12 |
| 100 selected, still | 2.784 ms | 1.20% | 0.91, 5.28, 1.20 |
| 1,000 selected, still | 3.722 ms | 22.60% | 21.25, 22.60, 23.17 |
| 1,000 selected, pan | 3.775 ms | 24.11% | 25.20, 24.11, 22.93 |
| 1,000 selected, 4 tiles refetched every frame | 8.606 ms | 19.41% | 24.10, 19.41, 18.23 |
| 1 of 1,000 toggled every frame | 3.691 ms | −1.60% | −0.58, −1.60, −2.46 |

A same-binary run gave −0.90% to 3.53% across scenarios with the same harness. Toggling one building changes the JSON, so every frame still parses all 1,000 entries. Only an unchanged selection benefits.

`ml2drender_wasm.wasm` (`--profile wasm`) grows from 4,102,370 to 4,102,740 bytes, and from 1,526,301 to 1,526,573 bytes with `gzip -n -4`.

## Reproduce

Build the Wasm module in a base checkout and in this one, as in [empty-line-buckets.md](empty-line-buckets.md), then run its harness with the selection scenarios:

```sh
cd docs/measurements
mkdir pairs
scenarios=still,state1,state100,state1000,pan1000,toggle1000,fresh1000
for i in 1 2 3; do
  node --no-liftoff --no-wasm-lazy-compilation empty-line-buckets/frame-cost.mjs pair "$BASE" "$HEAD" $scenarios > pairs/state-$i.ndjson
done
node --no-liftoff --no-wasm-lazy-compilation empty-line-buckets/frame-cost.mjs pair "$BASE" "$BASE" still,pan,zoom,rotate,fresh,switch,revisit,basic/pan > pairs/aa-1.ndjson
node feature-state-resend/report.mjs pairs > feature-state-resend/summary.csv
```

The harness selects building IDs that exist in the Berlin tiles. For the toggle scenario it checks, outside the timing, that the toggled building visibly changes the view.
