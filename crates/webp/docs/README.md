---
type: Guide
title: How ml2d-webp works
---

# How ml2d-webp works

See the [crate README](../README.md) for the API and format limits. The [encoding](measurements/encoding.md) and [decoding](measurements/decoding.md) reports cover the versions measured in each experiment.

## Lossless encoding

The format follows [RFC 9649 §2.6](https://www.rfc-editor.org/rfc/rfc9649.html#section-2.6) and [§3](https://www.rfc-editor.org/rfc/rfc9649.html#section-3). The encoder borrows the RGBA slice without copying the whole input.

- A 64-pixel mask identifies color changes, including runs crossing row boundaries. Each run starts with a transformed color or a reference to the color cache. The encoder packs the result of subtracting green in ARGB order once, so the color cache and the run log share the same representation. Copies use a single distance symbol. Runs longer than 4,096 copies are split. Repeated pixels leave the cache unchanged.
- The color cache has 256 slots below 512² pixels, 1,024 below 1024² and 2,048 from there on. A larger cache makes the file smaller but needs a longer list of code lengths, which costs small tiles more time than it saves.
- The first pass counts symbols after subtracting green. A single group of canonical Huffman codes serves the image. The histogram gives the exact output size so the writer can reserve space before emitting pixels. Codes have at most 14 bits, so that the four channels of a pixel fit in one write.
- A sample of adjacent pixels estimates how many runs are worth saving. Each saved run uses one 32-bit word for the transformed RGB or cache slot and the number of copies. Counts of 64 or more take one additional word. The encoder limits this buffer to 4 MiB. If the sample predicts too many runs, the reservation fails or the buffer fills, the encoder rescans the input instead. The choice leaves the encoded bytes unchanged.
- The output pass reads the saved runs. It reads alpha from the input only for literals in transparent images, skipping cache hits on label overlays. It packs each prefix and its length into one word. A color and the short copy after it share one write when they fit. When the histogram contains only literals, a direct loop skips cache lookups.
- On continuous-tone images (hillshade, DEM tiles, gradients) with high color variety and smooth local gradients, the encoder switches automatically to a block-adaptive predictor transform followed by subtract-green. Five predictor modes (`1`, `2`, `7`, `12`, `13`) are scored and applied in 16-byte vectors (`fearless_simd` under the default `simd` feature, with a byte-identical scalar fallback). Flat vector maps, low-color palettes and random noise stay on the faster no-predictor path. Temporary transformed residuals are bounded at 4 MiB and fall back to single-row streaming under tight memory limits.

## Lossy encoding

The encoder picks a 16×16 luma predictor and an 8×8 chroma predictor for each macroblock by squared prediction error. A plane with zero prediction error already contains the exact samples needed by its neighbors. Otherwise, the encoder transforms residuals in 4×4 blocks and applies a second Walsh transform to the luma DC coefficients. Only blocks along the right and bottom edges need reconstruction for later predictions.

The frame uses one token partition. The encoder quantizes the whole frame first and counts each coding decision. The header then replaces the default VP8 probabilities where that saves more bits than it costs. The quantized levels take at most about 3.1 bytes per pixel until the tokens are written, and skipped macroblocks take none. Quality maps to the quantizer on libwebp's curve, and levels round toward zero like libwebp's luma AC. The arithmetic is integer only, so every platform writes the same bytes. The encoder handles zero and unit magnitudes directly and walks the rest of the probability tree for larger magnitudes. The arithmetic coder writes six bytes at a time and propagates carries across earlier bytes, including when flushing the last partial group.

Opaque output uses a single `VP8 ` chunk. With transparency, the encoder writes `VP8X`, `ALPH` and `VP8 `. Alpha is always exact. The encoder uses horizontal filtering and VP8L compression when that saves space, with a raw alpha plane as the fallback.

With Wasm SIMD128, the encoder uses 16-bit dot products to score four predictors eight pixels at a time. RGB conversion uses the same instruction for red and blue, which already occupy alternate 16-bit lanes in RGBA8. Green uses a 32-bit multiply because its luma coefficient exceeds 32767. Chroma rounds only after summing each 2×2 group.

## Decoding map tiles

The VP8 decoder implements [RFC 6386](https://www.rfc-editor.org/rfc/rfc6386.html) keyframes with segmentation, multiple token partitions, 4×4 and 16×16 luma prediction, both loop filters and bilinear chroma upsampling. It accepts raw and compressed [ALPH chunks](https://www.rfc-editor.org/rfc/rfc9649.html#section-2.7.1.2) with all four filters. The normative probability and quantization tables in [the VP8 tables](../src/vp8/tables.rs) use numeric data from `image-webp` 0.2.4 under its MIT license, reproduced in that file.

The VP8L decoder handles all four transforms, spatial prefix groups, overlapping copies and the color cache. Predictor modes 12 and 13 operate on four 16-bit lanes in one word. The decoder skips color transforms with zero coefficients, both for whole images and for individual blocks. It reverses the subtract-green transform by adding green to red and blue in two 16-bit lanes of the same word. Masking off both carries preserves green and alpha and lets the compiler vectorize consecutive pixels.

A 10-bit lookup decodes a complete literal, a short run or up to two color cache references. The table stores both cache slots and the combined code length. If only one reference fits, the second slot repeats the first and the decoder discards the duplicate pixel. At the last pixel of each block it reads and writes just one pixel because the next block can use different codes.

A short copy can write a full 16-pixel block and truncate it to the decoded length. The output buffer reserves space for these extra writes. When subtract-green is the first transform to undo, the decoder undoes it as it emits each literal and indexes the cache by the original coded value.

Reading an occupied cache slot leaves it unchanged. Copying an entire previous period also leaves the cache unchanged, so only the final partial period needs to update the cache. The decoder builds prefix tables by doubling the populated range for each additional bit.

The tile decoder returns `None` for unsupported or invalid inputs and when a buffer reservation fails. VP8L limits each image to 256 prefix groups and the full prefix tables to 1,048,576 entries in total. The prefix budget is shared by the main image, transforms and meta image. It excludes the separately bounded fast lookup tables, color cache and pixel storage. The caller owns the input slice and sets the download limit. These limits apply only to this codec.

## Local checks

Run these commands from the crate directory. The Wasm check requires Node.js with TypeScript support and Rust's `wasm32-unknown-unknown` target. It enables overflow checks and caps linear memory at 8 MiB to test invalid dimensions and recovery from allocation failures. It also compares the SIMD and fallback VP8 bitstreams at every quality from 0 through 100.

```sh
cargo test --locked -p ml2d-webp
cargo build --locked -p ml2d-webp --profile wasm --target wasm32-unknown-unknown
node tests/wasm/run.ts
```

The native tests compare lossy output with `image-webp` and check lossless interoperability in both directions. Generated cases cover color runs near the 4,096-copy boundary, transparent pixels, gradients and truncated files. Checked-in synthetic fixtures from cwebp and dwebp 1.6.0 exercise independent implementations, including compressed alpha. Neither tool is needed to run the tests.

Tests decode with the dev dependency `image-webp`. Version 0.2.4 reads a 16,384-pixel dimension as zero, so the boundary test checks the header and the local decoder.

The WebP fuzz target uses the crate's VP8 and VP8L fixtures plus synthetic RGBA pixels and color runs. From the repository root, set `LIBFUZZER` to the path of the LLVM libFuzzer runtime archive and run the same check as pull request CI.

```sh
FUZZ_TARGET=webp node scripts/fuzz.ts -seed=1 -runs=100000
```
