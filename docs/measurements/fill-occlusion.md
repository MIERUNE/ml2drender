---
type: Measurement
title: "Skipping redundant fill work"
status: stable
---

# Skipping redundant fill work

Compare 27a7fbb and the initial candidate (625c2ce) on macOS arm64, Rust 1.100 and Node 26.13.0. In each checkout build the SIMD module with `cargo build --locked -p ml2drender-wasm --no-default-features --target wasm32-unknown-unknown --profile wasm`. From the candidate checkout with the render fixtures and package dependencies installed, run

```sh
node scripts/bench.ts base=../base candidate=. --paired --thread-cpu --filter 'bright z14–17' --samples 9
node scripts/bench.ts base=../base candidate=. --paired --thread-cpu --filter 'bright z18' --tiles 340 --pixels --samples 5
```

| Bright series | Median paired CPU time change | Faster pairs | RGBA |
| --- | ---: | ---: | --- |
| z14–17, 340 tiles | −1.6% | 9/9 | Identical |
| z18, first 340 tiles | −2.1% | 5/5 | Zero changed pixels |

These series measure throughput across tiles. Single-view results were noisier. For example, z16.5 at a bearing of 17 degrees changed by +3.2% over 31 pairs and −4.5% over 61 pairs. Neither run met the benchmark's 80% consistency threshold. The z18 time to first tile including initialization was 4.7 ms before and 5.2 ms after in the five-pair run.

## Native cross-check

Use a release driver with the same Bright style and grid as `scripts/bench.ts` (`streets("bright-v9.json")`, `pyramid(17)`). Start one renderer per process, call `set_view(View::tile(z,x,y,512))` for each tile, supply outstanding local resources from the fixtures, and hash all 340 rendered buffers in order. Measure process user CPU time including setup and hashing. Run the base, the lib.rs change alone, and both changes in all six orders twice after one warmup triplet. Compare ratios within each triplet. The digests matched throughout.

After builds finished, the combined change took 2.8% less time than base (12/12 faster) and 1.7% less than the lib.rs change alone (12/12). The lib.rs change alone measured −0.8% against base (8/12), too close to call independently.

## With rectangular tile clipping

Repeat the two commands above against 27a7fbb with all three changes (occlusion bounds, solid fills and rectangular clipping). The first series measured −3.2% (9/9 faster), the second −3.6% (5/5 faster). RGBA matched in both series, including zero changed pixels in the z18 pixel comparison. First tile time at z18 measured 6.0 ms vs 5.8 ms. Treat startup differences cautiously given the variation between runs.

To isolate clipping, use 625c2ce as the baseline and repeat the z14–17 command. The additional change was −1.0% (8/9 faster). For a fill-heavy case, use the same command with `--filter 'bright fill only z15'` and `--samples 61`. The median change was −2.1% (42/61 faster), below the benchmark's consistency threshold. These individual comparisons do not establish a speedup across all views.

For the native driver above, alternate 27a7fbb and the combined version for 12 pairs after a warmup pair. Median paired user CPU time changed by −3.4% (11/12 faster), with matching digests throughout.

## Solid outline coverage and redundant blends

On `f6cef4d8`, render the four Berlin Bright tiles at z14 (x 8802–8803, y 5374–5375) at 512 CSS pixels and pixel ratios 1, 2 and 4. Use the local Bright sprite sheet at all ratios. Count individual writes, including multiple writes to the same pixel. Native counters compare the destination with the result of `Blender::blend` inside `line_solid`, after clipping, mask and depth checks. For the interior, compare the incoming pixel with each destination in the contiguous opaque runs before the depth test.

| Output | Outline blends | Same RGBA after blend | Same RGBA in constant opaque runs | Same RGBA in other opaque runs |
| --- | ---: | ---: | ---: | ---: |
| 512 px | 157,342 | 56.16% | 5.48% | 0.65% |
| 1024 px | 314,809 | 56.02% | 5.49% | 0.65% |
| 2048 px | 629,967 | 55.60% | 5.49% | 0.65% |

For timing, use the SIMD Wasm build on macOS arm64 with Node 26.13.0. Keep the background and fill layers, including their references. Set `ttlMs: 0` and alternate the order of the two builds per tile and round. After six warmups, compare main-thread CPU time in `renderer_render` summed across each group of four tiles. The table gives median paired changes. Negative values indicate less CPU time.

| Experiment | Pairs | 512 px | 1024 px | 2048 px |
| --- | ---: | ---: | ---: | ---: |
| Turn off fill antialiasing (changes the image) | 31 | −14.7% | −12.9% | −12.8% |
| Skip exact matches with opaque source bytes | 51 | +8.3% | +6.2% | +1.8% |
| Clip the minor coordinate in floating point before converting to an unsigned index | 61 | +1.3% | +0.7% | +0.5% |
| Separate the rectangular path without depth or mask checks | 51 | +1.5% | +0.4% | −0.1% |
| Reuse the selected pixel boundary to calculate coverage | 61 | −1.0% | −0.9% | −0.7% |

The exact-match check could skip 350,035 of 629,967 blends at 2048 px. Testing the destination at every pixel cost more than the work saved. Disabling antialiasing also removes outline preparation, so that row measures more than the blend loop alone.

The last experiment uses the center `ceil(minor) - 0.5` in the original gesture coordinates. It avoids converting the chosen pixel index back to floating point and adding the pan offset again. The full style changed by less than 0.3% in either direction in this run. These small timing differences are inconclusive.

The boundary calculation also exposed a clipping discrepancy. With the clip ending at 10 and an 8 px scroll, a horizontal line at `10.0f64.next_up()` failed the old segment test. Adding the scroll offset rounds the coordinate to exactly 18. The per-pixel test therefore selects row 9 with half coverage. Applying both tests in the original gesture coordinates preserves all eight pixels in a clip from 2 to 10. The regression test checks both axes against the general GL line path.

With both the clipping fix and boundary reuse, the same fill-only probe measured −1.17%, −0.43% and −0.98% at 512, 1024 and 2048 px over 61 pairs. The candidate was faster in 36, 38 and 41 pairs respectively. The main reason to keep the change is consistent coverage at clip edges.
