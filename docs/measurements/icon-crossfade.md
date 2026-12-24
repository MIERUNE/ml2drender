---
type: Measurement
title: "Coverage during symbol transitions"
status: stable
---

# Coverage during symbol transitions

## Bitmap icons (#173)

A placement can replace an icon with another one over the same pixels. With independent source-over draws, two fully opaque sprites weighted by 1−t and t cover only 1−t(1−t) at a shared pixel. The background shows through at mid-fade.

The renderer keeps both placements and the current camera. For complementary transitions within a bitmap icon pass it blends the two premultiplied contributions against the same backdrop. If the first weighted fragment is A and the second B, the output is A + B + (1 − A.a − B.a) × backdrop, subject to RGBA8 rounding. This is a per-pixel rule. It does not pair feature IDs or move anchors.

A survey marks 8×8 blocks touched in both directions. The index costs two bytes per block. Above 2,048 shared blocks the entire pass uses ordinary compositing, limiting extra pixel history to 1.5 MiB. In #173, text, SDF icons, layers allowing overlap or ignoring placement, unrelated fade weights and intervening color changes keep normal compositing. The cutoff below changed in the follow-up.

## Reproduction

Run the offline cases with `cargo test -p ml2drender --lib changing_icons` and `cargo test -p ml2drender --lib crossfade`. These cover a red to blue sprite switch, reversal, a partially transparent backdrop, intervening draws and the scratch limit.

For the real-world comparison build the parent (93cc891) and the change with `cargo build --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm`. Use the Node MapRenderer with the same cached OpenFreeMap Liberty (111 layers, planet 20261214_190122_pt) responses for both modules, an infinite tile TTL, onInvalidate enabled, symbolFadeDuration 180 ms, DPR 1 and a 768×512 view centered at [139.7671, 35.6812]. Advance the clock by 50 ms per renderView, delivering requested resources between frames. Wait for loading and fading to stop at each camera. For each integer z, use A = z − 0.0001 and B = z, then A → B → A → B → A. Measure the last two transitions.

For a transparent background keep only layers whose IDs start with `highway-shield`. Count pixels with alpha ≥240 at both endpoints and <210 in any intermediate sample. Also compare settled RGBA with all layers enabled. The GL JS column uses 6.23.0 in headless Chrome with the same assets, camera and fade duration. Use setNow and jumpTo every 500 ms, sampling at 0, 50, 100, 150, 200 and 400 ms via readPixels. GL JS can commit placement later, so the sample times relative to the fade and the endpoint masks can differ. These counts measure transient loss of coverage, not overall visual quality.

| Transition | GL JS | Parent | Crossfade |
| --- | ---: | ---: | ---: |
| Into z15 | 409 | 775 | 0 |
| Out of z15 | 371 | 786 | 0 |
| Into z16 | 403 | 423 | 0 |
| Out of z16 | 407 | 433 | 0 |

All four settled frames matched the parent byte for byte with all layers. At DPR 2 and bearing 27°, using the 1x sprite for both modules, the final frame also matched after interrupting fades at 30 ms intervals. Settle at 14.96 and 15.04, step through 14.99, 14.98, 15, 15.02, 15.01, 14.999, 15 and settle at 14.96. All 32 frames had opaque backgrounds. Peak linear memory was 44.4375 MiB for both modules in this run.

## Cost

For the z15 sequence with all layers, run both modules in one Node process at each timestamp and alternate their order every two zoom steps. Discard six warmup steps and measure 30 five-frame transitions with process.hrtime.bigint around renderView. The median paired ratio for total rendering time per transition was 1.0115. Median paired extra time at 100 and 150 ms was 0.14 and 0.15 ms respectively. Separate process runs were noisy and are unsuitable for estimating small timing differences. Peak WASM linear memory in four runs per module was 22.375 MiB for each. This measures the high-water mark, not live allocations. The uncompressed module grew by 7,136 bytes.

The tests do not establish visual parity for every frame. The GL JS placement cadence is unchanged by this work, and this measurement does not cover text fades or the browser compositor.

## Text and SDF icons after #173

A glyph can draw a halo and a fill over the same pixel. For matching fade phases, composite each endpoint at its style opacity on the same background, then interpolate the completed premultiplied colors once. A change of phase or background restarts the pixel history. The scratch budget allows 1,536 shared blocks for this path. Overlap-enabled passes and passes exceeding the budget use ordinary compositing. The 0.1 cutoff applies to style opacity before fade weighting across all symbol types. This keeps the first and last few percent of a transition visible.

Build the package WASM and run `node --test examples/browser/tests/symbol-fade.ts`. The test switches keys at z4 with identical artwork and a 200 ms fade. At 100 ms on 7b389bd, 98, 120 and 100 text pixels with endpoint alpha ≥240 fell below 210 for halo widths 0, 1 and 2 px respectively. For the solid SDF icon the count was 256 at each width. All six counts fell to zero. At 16, 50, 100, 150, 184 and 200 ms each RGBA channel stayed within one level of the starting frame.

Repeat the Liberty replay above against 7b389bd with only `highway-name*` layers. The opaque-pixel test already passed on both versions. To include partially covered edges, subtract the minimum sampled alpha from the lower endpoint alpha at each pixel, including both endpoints among the samples. Sum the deficits and divide by 255 to express the loss in opaque pixels.

| Transition | Parent loss | New loss | Pixels losing >16 levels, parent → new |
| --- | ---: | ---: | ---: |
| Into z15 | 21.82 | 0 | 144 → 0 |
| Out of z15 | 21.87 | 0 | 146 → 0 |
| Into z16 | 107.53 | 0 | 876 → 0 |
| Out of z16 | 90.23 | 0 | 727 → 0 |

With all layers enabled, all four settled images matched 7b389bd exactly. Using the paired timing protocol above, five-frame totals increased by 0.87% at z15 and 3.48% at z16 (median paired differences of 0.305 and 0.973 ms). Peak WASM linear memory stayed at 22.375 and 18.625 MiB respectively. The uncompressed WASM grew by 1,551 bytes. These Node results cover the sampled transitions only. Browser presentation and comparison against GL JS for text remain unmeasured.
