---
type: Measurement
title: PNG encoding
status: stable
---

# PNG encoding

These experiments compare changes to the encoder for map images. The initial prototype, SIMD, Huffman tables and changed-pixel masks have a [separate record](encoder-history.md). The historical timings describe the builds named in each section. The exact commits for the intermediate builds were not recorded.

## Running the current encoder

Run from the repository root with a local PNG. The example decodes the file outside the timer, verifies a lossless round trip and reports the median of 31 calls after six warmups. To compare revisions, alternate builds on the same input.

```sh
cargo run --locked -p ml2d-png --profile native --example png_encode -- crates/cli/tests/projected/eqearth-pacific.png
```

## PNG filters and DEFLATE

The baseline already used changed-pixel masks, RGB output for opaque images, and NEON or Wasm SIMD128. Each cell shows the median percentage change in thread CPU time and the number of rounds in which the new encoder was faster. Negative values mean less time. The last column compares output sizes in bytes.

| Input | Apple Silicon | Wasm SIMD128 | Before → after |
| --- | ---: | ---: | ---: |
| Bright 512² view | −9.7% (35/36) | −0.9% (26/36) | 300,053 → 299,022 |
| Bright 512² XYZ | −9.1% (35/36) | −1.5% (26/36) | 311,754 → 310,840 |
| Bright 1024² | −7.8% (33/36) | −0.5% (23/36) | 793,560 → 791,196 |
| Bright 2048² | −8.0% (35/36) | −2.6% (35/36) | 1,835,200 → 1,829,951 |
| Roads 2048² | −8.9% (36/36) | −4.4% (35/36) | 984,560 → 979,605 |
| Labels 2048² | −0.1% (19/36) | −2.1% (26/36) | 425,482 → 424,941 |
| Random noise 512² | +1.0% (15/36) | +1.4% (6/36) | 1,049,236 → 1,049,236 |

The edge check saved 49% native and 45% Wasm on Bright 1024² with the last pixel made translucent. Moving that pixel one row up still triggered an RGBA restart, with 4% saved on native and no measurable change on Wasm.

Three processes per platform ran 12 timed rounds each, rotating through all six orders of the baseline, the new encoder and LastPNG 0.6.0 Ultrafast with exact pixels. Rust 1.100.1 release builds with LTO and Node 26.13.0 on Apple Silicon. Input bytes were in memory. Timings exclude warmup, rendering, I/O and copying the input into Wasm. All 17 inputs decoded to the original pixels, with byte-identical output from native and Wasm for the new encoder.

On Bright 2048², LastPNG took 4.835 ms native and 17.226 ms Wasm versus 1.847 ms and 3.200 ms for ml2d-png (medians). LastPNG produced 1,819,306 bytes, about 0.6% smaller. On the 256² satellite image, native times were similar and LastPNG produced 102,194 bytes versus 113,960 for ml2d-png.

## Wasm CRC throughput

On Apple Silicon with Node, the Wasm SIMD128 implementation processed buffers of at least 64 KiB at about 27 GB/s versus 4.4 GB/s with `crc32fast`. This figure covers CRC alone.

## RGB output for opaque maps

PNG size in KiB, and the change in encode time from always writing RGBA. Times compare the minimum of 30 interleaved runs per image across two processes per platform on a busy machine (Apple Silicon, Node 26.13.0 with SIMD128). LastPNG 0.6.0 used Ultrafast with exact pixels.

| Input | RGBA only | ml2d-png | LastPNG | Native time | Wasm time |
| --- | ---: | ---: | ---: | ---: | ---: |
| Bright 512² | 319 | 293 | 288 | +1% | 0% |
| Bright 1024² | 842 | 775 | 768 | 0% | 0% |
| Bright 2048² | 1939 | 1792 | 1777 | −1% | +1% |
| Labels 2048² (translucent) | 416 | 416 | 393 | +3% | +6% |
| Roads 2048² | 1038 | 961 | 933 | −2% | +2% |
| Solid color 2048² | 48 | 37 | 35 | 0% | −1% |
| Satellite 256² | 123 | 112 | 100 | +1% | 0% |
| Gradient 512² | 282 | 241 | 93 | +5% | −10% |
| Random noise 512² (translucent) | 1025 | 1025 | 1025 | −4% | −1% |

Two further ideas were rejected. Matching repeats of the previous pixel's difference saved another 1 to 4% on opaque maps, but a prototype took about 25 to 30% longer. A Huffman table fitted to these maps saved about 2% by estimate on the maps it was fitted to and nothing on held-out ones.

## Architecture-specific changes before RGB output

Median change in thread CPU time per encode relative to the preceding changed-pixel mask implementation. Negative values mean less time. Counts show how often the new encoder was faster in 36 paired rounds.

| Input | Apple Silicon | Wasm SIMD128 |
| --- | ---: | ---: |
| Bright 512² view | −11.7% (36/36) | −2.4% (26/36) |
| Bright 512² XYZ | −11.8% (35/36) | −2.6% (33/36) |
| Bright 1024² | −10.8% (34/36) | −3.6% (33/36) |
| Bright 2048² | −3.4% (30/36) | −2.7% (27/36) |
| Labels 2048² | +0.7% (15/36) | −0.5% (21/36) |
| Roads 2048² | +1.1% (4/36) | −1.7% (29/36) |
| Satellite 256² | −11.6% (36/36) | −2.3% (33/36) |
| Random noise 512² | −0.7% (19/36) | +2.7% (8/36) |

Rust 1.100.1 release builds with LTO on Apple Silicon, Node 26.13.0 for Wasm. Each of three processes rotated through all six orders of the old encoder, new encoder and LastPNG 0.6.0 Ultrafast with exact pixels. The comparison uses the median of per-round ratios because system load varied. It excludes warmup, rendering, I/O and copying input into Wasm.

For the three Bright view sizes, the new encoder used 47–59% less CPU time than LastPNG on native and 78–81% less on Wasm. The 2048² map took 1,985,140 bytes versus 1,819,306 with LastPNG. The two ml2d-png versions produced identical PNG bytes across native and Wasm for all 15 inputs.
