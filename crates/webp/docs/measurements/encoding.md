---
type: Measurement
title: WebP encoding
status: stable
---

# WebP encoding

The latest comparisons cover lossy VP8. An [earlier comparison](#reusing-transformed-colors-and-reducing-vp8-work) covers both VP8 and lossless VP8L.

## Running the current encoders

From the repository root, pass the width, height and one or more tightly packed RGBA8 files to `webp_encode`. It alternates the two lossless encoders and reports the median of 16 timed pairs after four warmups. The separate `time_lossy` example measures VP8 encoding and decoding at quality 80 on four synthetic 512² images. It reports the median of 15 runs after three warmups.

```sh
cargo run --locked -p ml2d-webp --profile native --example webp_encode -- 512 512 tile.raw
cargo run --locked -p ml2d-webp --profile native --example time_lossy
```

## Counting VP8 levels by class

The baseline is `d416805d`, which counted every decision of a level as it went. The encoder now counts each level once, by size class, and derives the decisions when it writes the probabilities. The files are identical.

The inputs are twelve 1024² vector map tiles (OpenFreeMap Liberty, zoom 14, Tokyo, Berlin and Seoul). Times are thread CPU times in Node 26 with Wasm SIMD128 on Apple Silicon, taking the fastest of 10 alternating runs per tile and averaging the tiles.

| Quality | Mean bytes | Wasm ms before | Wasm ms after | Change |
| ---: | ---: | ---: | ---: | ---: |
| 50 | 87 KB | 8.01 | 7.08 | −12% |
| 80 | 136 KB | 10.22 | 8.66 | −15% |
| 95 | 258 KB | 15.61 | 12.61 | −19% |

Images of a single macroblock row take the same time as before. The counts take 16 KB instead of 8 KB, plus 8 KB while the decisions are derived.

Building the zigzag copy and its end without branches as well was 1 to 2% slower than this version, so it did not ship.

## VP8 probabilities fitted to each image

The baseline is `49db39e1`, which always used the default coefficient probabilities, a linear quality scale and rounding to the nearest level. The inputs are five 256² satellite tiles from the MapLibre GL JS render tests and one 512² vector map tile. Bytes and times are totals and PSNR is the mean over RGB. Times are medians of 15 encodes in Node 26.13.0 with Wasm SIMD128 on Apple Silicon. `cwebp` is version 1.6.0 with `-m 0`.

| Quality | Bytes before | Bytes after | `cwebp -m 0` bytes | PSNR before | PSNR after | Wasm ms before | Wasm ms after |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 50 | 68,034 | 90,492 | 93,496 | 31.0 dB | 34.2 dB | 5.79 | 8.77 |
| 80 | 175,242 | 135,626 | 137,968 | 36.5 dB | 37.3 dB | 9.04 | 11.96 |
| 95 | 399,710 | 239,792 | 234,618 | 41.2 dB | 41.8 dB | 14.79 | 18.92 |

At quality 50 the file grows because libwebp's scale picks a finer quantizer there. The default `cwebp -m 4` makes the five satellite tiles about 15% smaller than this encoder at quality 80.

Logging every decision instead of walking the levels twice took about 16% less time in Wasm. It did not ship because its memory use grows with the coded detail instead of staying within a fixed bound per pixel.

## VP8 with Wasm SIMD128 dot products

The baseline includes the VP8 changes in the next section. Both builds enabled SIMD128. The new Wasm code uses explicit dot products for prediction errors and RGB conversion. Both Wasm and native builds also increased arithmetic output batches from four to six bytes.

The same 37 inputs ran at quality 80 on Apple Silicon with Rust 1.100.1, optimization level 3, one codegen unit and LTO. Wasm timings are thread CPU times in Node 26.13.0 with `--no-liftoff`. Each input ran six warmup pairs and 16 alternating timed pairs. Times are per-image medians in milliseconds, averaged within each group. They exclude rendering, file I/O and input transfer.

| Input | Wasm before | Wasm after | Change |
| --- | ---: | ---: | ---: |
| Tokyo 512² | 4.36 | 3.80 | −12.9% |
| Tokyo 1024² | 14.84 | 12.65 | −14.7% |
| Bright 2048² | 36.26 | 28.03 | −22.7% |
| Roads 2048² | 26.44 | 18.53 | −29.9% |
| Labels 2048² | 23.59 | 15.72 | −33.4% |
| Noise 512² | 11.59 | 10.80 | −6.8% |
| All 37 inputs | 11.34 | 9.09 | −19.8% |

Native elapsed time fell from 9.60 to 9.41 ms across all 37 inputs (−1.9%). Encoded bytes matched the baseline on both platforms. In a separate Wasm comparison, the baseline, SIMD implementation and fallback agreed on all 4,040 combinations of ten dimensions, four pixel patterns and 101 quality values.

In a follow-up experiment, explicit SIMD128 for the 4×4 forward DCT and Walsh transform reduced the standalone Wasm encoder by 919 bytes. The sum of per-image medians rose by 0.5% over 18 alternating pairs on the same 37 inputs. Explicit vector quantization also showed mixed results on a smaller sample. Neither change shipped.

## Reusing transformed colors and reducing VP8 work

Measured on Apple Silicon with Rust 1.100.1, optimization level 3, one codegen unit and LTO. The baseline was the local codec before sharing ARGB values between the VP8L cache and run log, skipping redundant VP8 reconstruction and batching arithmetic output. Both builds encoded the same in-memory RGBA8 buffers. Native measures elapsed time. Wasm SIMD128 measures thread CPU time in Node 26.13.0 with `--no-liftoff`. Timings exclude rendering, file I/O and input transfer.

Each cell shows the change in encoding time. Negative values mean less time. Each input ran six warmup pairs followed by 24 alternating pairs for VP8L or 16 for VP8 at quality 80. For groups, compare the sums of per-image medians. The Tokyo rows use the eight tiles listed in the [earlier renderer comparison](#comparison-with-the-earlier-renderer).

| Input | Native VP8L | Wasm VP8L | Native VP8 | Wasm VP8 |
| --- | ---: | ---: | ---: | ---: |
| Tokyo 512² | −2.3% | −5.4% | −15.4% | −18.9% |
| Tokyo 1024² | −2.4% | −8.1% | −16.0% | −19.1% |
| Bright 2048² | −0.7% | −7.0% | −15.0% | −15.7% |
| Roads 2048² | −0.9% | −7.1% | −19.5% | −21.2% |
| Labels 2048² | −0.9% | −8.5% | −26.4% | −28.0% |
| All 37 inputs | −1.8% | −7.5% | −16.2% | −18.3% |

The two builds produced identical encoded bytes for every input on each platform. The 37 inputs included 29 map and synthetic images plus eight smaller fixtures. Changes close to 1% can be timing noise. For example, the blank 2048² VP8L image took 0.463 → 0.467 ms in Wasm. A separate native comparison for each codec covered 1,616 generated cases, including odd dimensions, transparent pixels and all VP8 quality settings from 0 through 100. All encoded bytes matched the baseline.

## Larger color caches

The comparison uses the encoder at `e8b34b38`, with 256 slots and 12-bit codes for every image. Each cell is the median change over 24 pairs in one process. Differences of up to about 2% are within the noise.

| Input | Native time | Wasm time | Bytes |
| --- | ---: | ---: | ---: |
| 64 map tiles 256² | −6% | −1% | +0.1% |
| 16 map tiles 512² | +2% | +4% | −6.0% |
| 13 map tiles 1024² | +2% | +5% | −9.3% |
| Bright 2048² | −2% | +6% | −9.1% |
| Roads 2048² | 0% | +3% | −10.1% |
| Labels 2048² | −6% | +5% | −16.8% |
| Gradient 512² | −12% | +4% | −10.4% |
| Noise 512² | −6% | −25% | 0.0% |

The tables below predate this change.

## Speedup over the first ml2d-webp encoder

The comparison uses the original two-pass encoder at `f13c2a4b` and the same inputs and environment as below. Each process ran four warmup pairs followed by 16 timed pairs, alternating the order. Each time is the median over 48 samples from three processes, averaged across tiles for Tokyo.

| Input | Native ms | Wasm ms |
| --- | ---: | ---: |
| Tokyo tiles 512² | 1.050 → 0.821 | 1.696 → 1.153 |
| Tokyo tiles 1024² | 3.368 → 2.536 | 5.376 → 3.450 |
| Bright 2048² | 7.072 → 3.448 | 10.421 → 4.690 |
| Roads 2048² | 3.354 → 2.115 | 5.002 → 2.865 |
| Labels 2048² | 1.432 → 1.105 | 2.256 → 1.536 |
| Gradient 512² | 1.032 → 0.889 | 1.582 → 1.179 |
| Noise 512² | 0.896 → 0.837 | 1.511 → 1.576 |

All 29 images produced identical WebP bytes across the two encoders and both targets. Wasm noise encoding took 4.3% longer. In fresh Wasm instances, linear memory after one encode grew by an additional 0.44–0.88 MiB on the 512² Tokyo tiles, 1.25–2.56 MiB on the 1024² tiles and 2.63 MiB on Bright 2048². These are page counts converted to MiB, measured with input already in Wasm memory. They do not include a running renderer.

## Comparison with the earlier renderer

The baseline is `image-webp` 0.2.4 with predictor transform disabled, as used by the renderer at the time. Each cell shows baseline → ml2d-webp. These are encoder timings only. Rendering, network requests, file I/O and transfers across the JS/Wasm boundary are excluded.

| Input | Native ms | Wasm ms | Bytes |
| --- | ---: | ---: | ---: |
| Tokyo tiles 512² | 1.313 → 0.884 | 2.020 → 1.198 | 348,545 → 303,107 |
| Tokyo tiles 1024² | 4.804 → 2.654 | 6.789 → 3.533 | 1,047,158 → 885,988 |
| Bright 2048² | 11.679 → 3.475 | 15.050 → 4.800 | 1,166,366 → 904,068 |
| Roads 2048² | 8.338 → 2.149 | 9.974 → 2.993 | 518,162 → 398,770 |
| Labels 2048² | 7.030 → 1.173 | 8.016 → 1.750 | 233,622 → 173,936 |
| Gradient 512² | 0.809 → 0.924 | 1.472 → 1.209 | 519,340 → 521,500 |
| Noise 512² | 0.870 → 0.831 | 1.732 → 1.581 | 1,048,674 → 1,048,692 |

Apple Silicon, Rust 1.100.1 with LTO and Node 26.13.0 with Wasm SIMD128. Median of 16 samples after four warmups, alternating order. Native measures elapsed time and Wasm measures thread CPU time. The Tokyo rows average the per-tile medians and byte counts for eight OpenFreeMap Bright z14 tiles at 512 CSS pixels and DPR 1 or 2. The OpenStreetMap snapshot was `20261227_080001_pt`. Tile x/y pairs were 14552/6451, 14553/6450, 14549/6451, 14549/6452, 14553/6454, 14554/6449, 14552/6450 and 14553/6451.

For a separate size reference, `cwebp` 1.6.0 with `-lossless -exact -m 0` averaged 330,705 and 898,619 bytes on the same tiles. Other compression settings can produce smaller files.

## Earlier experiment with vertical copies

An earlier experiment copied matching spans from the row above. On the Tokyo tiles it saved 8–11% in size versus the renderer but slowed native encoding. Using the color cache with previous-pixel copies improved both metrics.
