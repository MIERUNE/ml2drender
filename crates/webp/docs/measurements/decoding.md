---
type: Measurement
title: WebP decoding
status: stable
---

# WebP decoding

The measurements below cover lossless VP8L decoding to straight RGBA8. The [encoding report](encoding.md) describes the map images used for the round-trip checks.

## Running the current decoder

Run from the repository root with a local WebP file. The example verifies RGBA equality with `image-webp` before timing 48 alternating pairs after four warmup pairs. The checked-in synthetic DEM exercises the decoder without a download. Use the same local tiles for both implementations when comparing terrain timings.

```sh
cargo run --locked -p ml2d-webp --profile native --example webp_decode -- crates/webp/tests/data/dem.webp
```

## Mapterhorn Terrain

### Precomputed cache pairs and predictor 11

The integrated decoder keeps the short-copy and subtract-green paths from `9a97fb4b`. Predictor 11 still skips the distance calculation when a neighbor matches the top-left pixel. Against that revision, precomputing cache pairs and using signed 32-bit distances reduced the sum of the six terrain medians from 9.148 to 8.752 ms in Wasm (−4.3%) and from 8.019 to 7.803 ms on native (−2.7%). The native result for 12/3638/1612 rose by 2.3%.

Across the 29 map and synthetic inputs, time fell 0.6% in Wasm and 2.7% on native. Wasm noise decoding took 5.2% longer. All 188 inputs matched the baseline byte for byte on both platforms. These runs used the same timing method and pair counts as the standalone experiment below.

### Standalone experiment

The decoder precomputes the second cache slot and combined code length, handles the last pixel in each group separately and compares predictor 11 distances with signed 32-bit arithmetic. The baseline was the local decoder immediately before these changes.

Using the six tiles listed below, the sum of per-tile medians fell from 9.236 to 8.727 ms in Wasm (−5.5%). Reversing the starting order gave 9.179 to 8.646 ms (−5.8%). Native went from 8.048 to 7.718 ms (−4.1%). Both measurements used thread CPU time on Apple Silicon, Rust 1.100.1 with LTO and six warmup pairs. Wasm ran 48 alternating pairs in Node 26.13.0 with SIMD128 and `--no-liftoff`. Native ran 64 pairs.

The 29 map and synthetic inputs took 1.8% less time in Wasm and 3.7% less on native over 16 pairs. A 512² noise image took 5.3% longer in Wasm and 6.2% longer in a 48-pair repeat. The baseline and candidate produced identical RGBA bytes on each platform across all 188 inputs, including 153 additional fixtures.

### Earlier decoder comparison

[Mapterhorn Terrain](https://mapterhorn.com/data-access/) serves 512 px Terrarium tiles. The table compares `ml2d-webp` at `e8b34b38` with the optimized decoder on six tiles from [© Mapterhorn](https://mapterhorn.com/attribution), retrieved 2026-12-30. Each number is the median in milliseconds of 48 alternating pairs after four warmup pairs. Native measures elapsed time on Apple Silicon. Wasm measures thread CPU time in Node with SIMD128. Both exclude I/O, transfer across the Wasm boundary, DEM padding and rendering.

| Tile z/x/y | Native ms | Wasm ms |
| --- | ---: | ---: |
| 3/7/3 | 0.0500 → 0.0482 | 0.056 → 0.054 |
| 6/56/25 | 1.2811 → 1.1668 | 1.446 → 1.284 |
| 9/454/201 | 2.1911 → 1.6365 | 2.510 → 2.051 |
| 12/2135/1458 | 2.1959 → 1.6128 | 2.400 → 1.817 |
| 12/3620/1618 | 2.2535 → 1.8882 | 2.545 → 2.254 |
| 12/3638/1612 | 2.0078 → 1.5450 | 2.039 → 1.641 |
| Sum of medians | 9.9794 → 7.8975 | 10.996 → 9.101 |

The sum fell by 20.9% on native and 17.2% on Wasm. A separate run of the same 48-pair comparison against the renderer's original `image-webp` 0.2.4 RGBA conversion gave 12.542 → 8.763 ms on native and 13.083 → 9.200 ms on Wasm. All six native decodes matched both baselines byte for byte.

## Pixel comparisons

The 29 benchmark images were also encoded with `ml2d-webp` and decoded in 16 alternating pairs per image. Relative to `e8b34b38`, the sum of medians fell by 4.6% on native and 8.4% on Wasm. The empty 2048² Wasm image measured 2.045 → 2.047 ms. The Wasm outputs matched `dwebp` on all 29 images, the six terrain tiles and 152 additional synthetic lossless streams. CI uses local synthetic fixtures only.

In a separate check, `dwebp` 1.6.0 decoded 630 Wasm-generated cases, including both maximum dimensions tested individually, with exact RGBA. Native and Wasm produced identical bytes on 29 benchmark images, all checked with `dwebp`.
