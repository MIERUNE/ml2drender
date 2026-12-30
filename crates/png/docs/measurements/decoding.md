---
type: Measurement
title: PNG decoding
status: stable
---

# PNG decoding

The first experiment compares four decoders. The second isolates changes to DEFLATE and row filtering in ml2d-png. Exact commit IDs for the measured prototypes were not recorded.

## Running the current decoder

Run from the repository root. The example reads the file outside the timer, warms up six times and reports the median of 31 decodes to RGBA8, including checksum checks. Alternate builds on the same input when comparing revisions.

```sh
cargo run --locked -p ml2d-png --profile native --example png_decode -- crates/cli/tests/projected/eqearth-pacific.png
```

## Initial decoder comparison

Decode time in ms to RGBA8, minimum over repeated interleaved runs on a busy machine (Apple Silicon, Node 26.13.0 with SIMD128). Compare within a row only. With the settings used here, `png` skips Adler-32 by default and `zune-png` skips both checks in `new_fast`. `blazediff-png` used its Rust backend. "zlib" files come from Pillow at level 6 with adaptive filters. All four decoders produced identical pixels.

| Input | ml2d-png | png 0.18.1 | zune-png 0.5.4 | blazediff-png 6.1.3 |
| --- | ---: | ---: | ---: | ---: |
| Native, zlib Bright 512² | 1.54 | 2.69 | **1.50** | 1.85 |
| Native, zlib Bright 2048² | **13.2** | 40.9 | 19.9 | 21.7 |
| Native, zlib roads 2048² | **8.2** | 34.0 | 15.5 | 16.0 |
| Native, zlib satellite 256² | **0.42** | 0.85 | 0.47 | 0.58 |
| Native, zlib gradient 512² | 1.00 | 1.67 | **0.58** | 0.64 |
| Native, zlib noise 512² | 3.59 | 2.82 | **2.65** | 3.09 |
| Native, palette Bright 2048² | 4.78 | 4.82 | **4.33** | 5.32 |
| Native, ml2d-png Bright 2048² | **9.8** | 20.0 | 11.0 | 12.1 |
| Native, ml2d-png labels 2048² | 3.47 | 3.34 | **3.07** | 9.16 |
| Wasm, zlib Bright 512² | **2.02** | 3.61 | 3.95 | 2.30 |
| Wasm, zlib Bright 2048² | **16.7** | 52.8 | 67.3 | 26.1 |
| Wasm, zlib roads 2048² | **10.0** | 44.5 | 55.0 | 19.9 |
| Wasm, zlib satellite 256² | **0.57** | 1.16 | 1.31 | 0.77 |
| Wasm, zlib gradient 512² | 1.09 | 2.19 | 2.19 | **0.80** |
| Wasm, zlib noise 512² | 5.33 | **4.31** | 4.33 | 4.54 |
| Wasm, palette Bright 2048² | 5.77 | 5.77 | **5.05** | 5.80 |
| Wasm, ml2d-png Bright 2048² | **13.8** | 30.3 | 14.0 | 18.2 |
| Wasm, ml2d-png labels 2048² | 4.53 | 4.40 | **3.87** | 5.25 |

The gradient alternates Up and Paeth rows, which rules out grouping. The x86-64 build at the time used scalar paths and was not timed.

## DEFLATE and row filters

Median time in ms for PNG bytes in memory to RGBA8, before and after the DEFLATE and row filter changes. Apple Silicon, Rust 1.100.1 release with LTO, Node 26.13.0 for Wasm SIMD128. Each input had two runs of 12 timed rounds after warmup, rotating the order of the original decoder, the filter changes alone and the full changes. Both platforms produced identical RGBA bytes across all three versions. These runs are independent of the earlier table.

| Input | Native before | Native after | Wasm before | Wasm after |
| --- | ---: | ---: | ---: | ---: |
| zlib Bright 512² | 1.069 | 0.961 | 1.315 | 1.159 |
| zlib Bright 2048² | 8.836 | 8.532 | 10.767 | 9.751 |
| zlib roads 2048² | 5.430 | 5.221 | 6.558 | 6.082 |
| zlib labels 2048² | 3.526 | 3.194 | 4.255 | 3.799 |
| zlib satellite 256² | 0.285 | 0.277 | 0.359 | 0.350 |
| zlib gradient 512² | 0.688 | 0.503 | 0.752 | 0.520 |
| zlib solid color 2048² | 1.306 | 1.042 | 1.789 | 1.242 |
| Palette Bright 2048² | 3.220 | 3.218 | 3.808 | 3.772 |
| ml2d-png Bright 2048² | 6.558 | 6.238 | 8.770 | 8.289 |
| ml2d-png labels 2048² | 2.382 | 2.248 | 2.904 | 2.694 |
| LastPNG Bright 2048² | 9.010 | 8.123 | 11.276 | 10.127 |
