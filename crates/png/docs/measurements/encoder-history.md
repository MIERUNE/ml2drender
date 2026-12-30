---
type: Measurement
title: Earlier PNG encoder experiments
status: stable
---

# Earlier PNG encoder experiments

These measurements trace changes from the first prototype through changed-pixel masks. The prototype used renderer `b0179e8f` as a baseline. The intermediate builds were identified by feature, without commit IDs. Compare results within each experiment because the timing methods differ. See [PNG encoding](encoding.md) for the current benchmark command and later experiments.

## First prototype

These measurements predate the in-house stored-block writer and SIMD. They used Apple Silicon, Rust 1.100.1 release with LTO, Node 26.13.0 for Wasm SIMD128. Median PNG encode time in ms, four processes per platform and 12 timed rounds per process, rotating through all six orders after warmup. The input is Bright z14 drawn with local resources at pixel ratios 1 and 4. LastPNG used Ultrafast with exact pixels and could emit RGB on opaque input.

| Platform and input | ml2drender b0179e8f | LastPNG 0.6.0 | ml2d-png |
| --- | ---: | ---: | ---: |
| Wasm 512² | 1.239 | 2.217 | 0.874 |
| Wasm 2048² | 10.379 | 20.733 | 6.734 |
| Wasm labels 2048² | 4.492 | 12.550 | 1.662 |
| Native 512² | 0.825 | 0.529 | 0.603 |
| Native 2048² | 7.461 | 5.885 | 5.308 |

For the 2048² map, PNG sizes in the same order were 2,068,040, 1,819,306 and 1,985,140 bytes. Size depends on the input. A synthetic 512² gradient grew from 227,020 to 288,364 bytes compared with the original encoder.

With the prototype substituted in a temporary Wasm build, the median time for renderer initialization and PNG rendering of the 2048² map fell from 31.59 to 28.68 ms. The prototype was faster in 36 of 36 paired rounds. Both used precompiled modules, a fresh renderer for each image, local resources in memory, 1x sprites and Semibold glyphs for unavailable Regular and Italic ranges. Timings exclude downloads and module compilation. Results on other architectures and Wasm engines have yet to be measured.

## SIMD

These earlier measurements predate the paired Huffman table. The table gives median PNG encoding times in ms before and after adding SIMD on Apple Silicon and Node 26.13.0, with 54 paired measurements across three processes per platform. Input RGBA bytes were already in memory.

| Input | Native before | Native SIMD | Wasm before | Wasm SIMD |
| --- | ---: | ---: | ---: | ---: |
| Bright 512² | 0.549 | 0.519 | 0.736 | 0.711 |
| Bright 1024² | 1.675 | 1.594 | 2.222 | 2.146 |
| Bright 2048² | 4.458 | 4.386 | 5.794 | 5.803 |
| Labels 2048² | 1.086 | 1.076 | 1.449 | 1.437 |
| Roads 2048² | 2.103 | 2.043 | 2.741 | 2.773 |
| Solid color 2048² | 0.478 | 0.255 | 0.604 | 0.313 |
| Satellite 256² | 0.152 | 0.129 | 0.228 | 0.205 |

## Paired Huffman codes

These predate the changed-pixel masks, which replaced the paired Huffman table. They are median encode times in milliseconds from 54 rounds per image and platform, after warmup. Three processes ran all six orders of the three encoders on identical in-memory RGBA8 input. The comparison used Apple Silicon, Rust 1.100.1 release builds with LTO and Node 26.13.0 with SIMD128. LastPNG 0.6.0 used Ultrafast with exact pixels. The previous version includes SIMD and predates the paired Huffman table and run batching.

| Platform and input | Previous | LastPNG | ml2d-png | Faster than LastPNG |
| --- | ---: | ---: | ---: | ---: |
| Native Bright 512² XYZ | 0.553 | 0.527 | 0.498 | 47/54 |
| Native Bright 512² view | 0.516 | 0.516 | 0.481 | 49/54 |
| Native Bright 1024² | 1.724 | 1.760 | 1.570 | 52/54 |
| Native Bright 2048² | 4.872 | 5.549 | 4.669 | 53/54 |
| Wasm Bright 512² XYZ | 0.833 | 2.214 | 0.702 | 52/54 |
| Wasm Bright 512² view | 0.775 | 2.141 | 0.651 | 53/54 |
| Wasm Bright 1024² | 2.384 | 7.076 | 2.103 | 53/54 |
| Wasm Bright 2048² | 6.440 | 19.688 | 6.087 | 54/54 |

The two ml2d-png versions produced identical PNG bytes across all 15 inputs. The 512² XYZ output was 339,184 bytes versus 312,681 for LastPNG, which can emit RGB for opaque images. On the synthetic gradient, native LastPNG was slightly faster (0.327 versus 0.337 ms) and produced 95,189 bytes versus 288,364. Labels and random noise were slightly slower than the previous version on both platforms. The measurements exclude rendering, file I/O and input transfer to Wasm.

## Changed-pixel masks

Change in PNG encode time relative to the paired Huffman table version that the masks replaced. The machine was busy with other builds, so these compare the minimum of 60 interleaved runs per image across two processes per platform. Absolute times were about twice those on an idle machine and are omitted. The comparison used Apple Silicon, release builds with LTO and Node 26.13.0 with SIMD128.

| Input | Native | Wasm |
| --- | ---: | ---: |
| Bright 512² | −29% | −13% |
| Bright 1024² | −34% | −32% |
| Bright 2048² | −48% | −35% |
| Labels 2048² | −27% | −10% |
| Roads 2048² | −30% | −15% |
| Solid color 2048² | +2% | +1% |
| Satellite 256² | +35% | +14% |
| Gradient 512² | −1% | +3% |
| Random noise 512² | +9% | +3% |

All outputs are byte-identical. Repeating one small satellite tile lets the CPU learn its branches, which favors the older encoder. Cycling through 48 variants of that tile gave −7% native and −9% Wasm. Without SIMD, an earlier build of the masks was faster on maps but slower on sparse images, with labels about 25% and solid color about 50% slower on Wasm than the encoder before the paired table.
