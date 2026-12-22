# Progressive glyph previews in a Chrome worker

[Glyph discovery](glyph-preview.md) avoids rescanning completed buckets after
a pan. Here the camera stays still while glyph ranges arrive. Each delivery
can change text metrics and collision outcomes. It does not change the
geometry or paint under the first symbol layer.

The first preview consumes the prepared labels. Starting with the second,
keep eligible filtered labels until the final layout or invalidation.
Reuse the stationary fade background where safe, and reuse placement only
between deliveries. Advance fades every frame. Skip shaping a single text
section with no available PBF stack or applicable OpenType face.

## Results

Compared with 12c4507 on macOS 26.3 arm64, Chrome 159.0.8154.108 headless,
Rust 1.100.1. Times are wall milliseconds per frame in a dedicated worker,
from setting the view, empty state inputs and ticket through `needs()` and
`renderer_render_frame_ms`. Timings exclude delivery and bitmap transfer.
Each cell is the median of eight run means, with one warmup pair discarded
and the two builds alternating order. Changes use the median of the eight
paired ratios.

| DPR | Phase | Main (ms) | With reuse (ms) | Change | Faster pairs |
| --- | --- | ---: | ---: | ---: | ---: |
| 1 | Range arrivals | 21.59 | 9.79 | −54.8% | 8/8 |
| 1 | No delivery | 21.98 | 3.60 | −83.5% | 8/8 |
| 2 | Range arrivals | 46.02 | 16.94 | −62.9% | 8/8 |
| 2 | No delivery | 46.03 | 9.13 | −80.1% | 8/8 |

Including the RGBA copy, ImageBitmap creation, transfer to the main thread,
`transferFromImageBitmap` and acknowledgment, arrival frames took
23.03 → 11.40 ms at DPR 1 and 51.35 → 22.19 ms at DPR 2.
Across all 21 frames the mean round trip fell by 46.2% and 46.1% respectively.
These timings exclude network latency, frame scheduling and display refresh.

The controls showed little change. Across the entire moving-camera sequence
the worker time changed by −0.5% at DPR 1 and −1.6% at DPR 2. Supplying all
ranges up front gave −0.1% and −4.4%. Peak WASM linear memory in the
progressive run was 39.69 → 39.69 MiB and 61.94 → 60.06 MiB. The 16 MiB
limit applies only to the background. Retained label memory depends on the
features in view. The WASM grew by 1,343 bytes with gzip level 9.

## Reproduction

1. Build each revision separately with
   `cargo build --locked -p ml2drender-wasm --no-default-features --target wasm32-unknown-unknown --profile wasm`.
   Use the repository SIMD settings. Create a fresh WASM instance per run.
2. Use the same cached OpenFreeMap Liberty data as the glyph discovery
   measurement, 25 symbol layers, z14 centered on XYZ 14/14552/6451,
   1024 × 768 CSS pixels, zero bearing and margin. Set both browser and
   renderer DPR to 1 or 2. The local replay used the 1× sprite at both
   resolutions and the GL JS NotoCJK fixture for the missing Noto Sans
   Regular 24832–25087 range. Both builds used the same inputs.
3. Supply all tiles and sprites. Order the 154 pending glyph URLs by
   taking index `i * 37 % 154` in the returned list. Draw once before each
   of 12 batches, delivering through `ceil((i + 1) * 154 / 12)` cumulative
   ranges after frame `i`. Before delivering batch seven, draw three extra
   frames without delivery. Advance the clock 32 ms per frame from zero
   with a 180 ms symbol fade. The arrival group is the 11 partial frames.
4. Draw once after completion, then at eastward offsets 0, 16, 32, 16, 0
   CSS pixels. In the pan control use six batches at offsets 0, 16, 32,
   48, 32, 16 with no extra frames. In the complete control start at the
   first resolved frame. Both controls use the same five final offsets.
5. In a separate untimed pass, advance both builds in lockstep and compare
   RGBA bytes, request sequences and animation flags. All 78 frames matched
   across the three sequences and two DPRs.

## Memory when the host drops tile buckets

The static Bright z16.5 benchmark started using an extra 65 WASM pages on
the third draw after #247. This path renders complete frames with bucket
retention disabled. It never uses preview placement or label retention.
The 1024 × 1024 RGBA output moved to another region of linear memory.

Release the collision grid as soon as placement returns when
`set_keep_buckets(false)` is in effect. Drawing only needs the placements.
This makes the grid storage available to subsequent allocations in the
same frame. Renderers that retain buckets keep reusing their grid.

| WASM peak in pages | Before #247 | 60833b1 | Release after placement |
| --- | ---: | ---: | ---: |
| Bright z15 | 168 | 168 | 168 |
| Bright z16.5 bearing 17° | 167 | 232 | 150 |
| Bright LAEA Europe z15, margin 64 | 119 | 102 | 101 |
| Tokyo 512 Japanese labels | 140 | 91 | 89 |

Measured on macOS arm64 with Rust 1.100.1, default WASM features and
Node 26.13.0. Page counts depend on the allocator and the build. Run
individual cases to see changes hidden by the suite peak. With fixtures,
TypeScript and both builds available, run from the candidate checkout.

```sh
node scripts/bench.ts base=../base:../base.wasm pr=.:../pr.wasm \
  --filter 'bright z16[.]5' --paired --thread-cpu --samples 15
```

To inspect individual draws, record `memory.buffer.byteLength / 65536`
and `out_ptr()` when `renderer_render` returns the RGBA buffer.
