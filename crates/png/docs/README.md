---
type: Guide
title: How ml2d-png works
---

# How ml2d-png works

See the [crate README](../README.md) for the public API. This guide describes the implementation. See [encoding](measurements/encoding.md), [earlier experiments](measurements/encoder-history.md) and [decoding](measurements/decoding.md) for the measurements.

## Encoding map pixels

The [encoder](../src/lib.rs) exploits flat colors in maps. PNG filters turn repeated pixels into zeroes, so the compressor can encode runs without searching a dictionary.

* Opaque images are written as RGB, others as RGBA. Before attempting RGB, the encoder checks the top and bottom bands for transparency. Each band spans one row per 256 rows of height, rounded up. If it encounters a translucent pixel in the interior, it restarts as RGBA. This can still take up to twice as long when transparency starts late.
* PNG Sub turns horizontal spans into zeroes on the first row. PNG Up does the same for vertical spans on subsequent rows. A run starts with a literal zero followed by DEFLATE matches at distance one. No dictionary search is needed. Short runs use a lookup table and long runs batch up to eight full-length DEFLATE matches per write.
* Each row is reduced to one bit per changed pixel. The encoder visits only the set bits and writes each pixel together with the possibly empty zero run before it. Only the first set bit per 64-pixel mask can follow a run longer than the lookup table covers.
* The canonical Huffman tree favors small signed differences. Four literals fit in one 64-bit write with room for the preceding partial byte. When alpha is unchanged or omitted, the preceding short run fits as well. On AArch64 with NEON and x86-64, RGB rows and dense RGBA rows use a 256 KiB read-only table for channel pairs. Other paths use a 1 KiB table of individual channel codes. The DEFLATE header uses repeat code 16 for runs of equal Huffman lengths.
* On sparse rows the encoder computes Adler-32 from the weighted contributions of nonzero pixels during encoding. PNG chunk checksums use `crc32fast`, except on Wasm with SIMD128. Wasm has no CRC or carry-less multiply instruction, so [the Wasm CRC implementation](../src/crc.rs) folds the data with byte XORs from a sparse multiple of the CRC-32 polynomial. When the stream would exceed the stored size, the encoder writes stored DEFLATE blocks of up to 65,535 bytes into the same buffer. It repeats the same filters to reuse the original Adler-32 checksum.
* The single-IDAT size check is conservative. Encoding rejects images where `6 × width × height + height + 32768` exceeds 2³¹ − 1. Memory includes the input, a scanline and the output allocation, which can exceed the final size. The codec does not preserve metadata, apply color management or support APNG.

## SIMD

The `simd` feature uses `fearless_simd` for [row filtering](../src/simd.rs) on Wasm with SIMD128, little-endian AArch64 with NEON and x86-64 with runtime dispatch. Other targets use scalar code. On rows at least 128 bytes wide, one pass applies the Up filter and builds the changed-pixel masks in 16-byte vectors. The previous row's compressed size predicts whether that pass should also sum Adler-32, which pays off on dense rows. After a highly compressible row, a vector comparison checks for an exact repeat before emitting a run of zeroes. All paths emit the same PNG bytes, including across 64 KiB match boundaries.

The dense Adler-32 pass groups four vectors on NEON and one on Wasm. For each group it adds the sum of all earlier bytes to the prefix accumulator once, then accounts for the positions within the group at the end of each 2 KiB chunk. The column sums fit signed 16-bit lanes, which lets Wasm use `i32x4.dot_i16x8_s`. Wasm checks for a repeated row with `v128.any_true` and keeps the long-run writer outside the per-pixel loop.

## Decoding and limits

The decoder applies these limits to each image. `decode_rgba8(bytes, max_pixels)` overrides just the pixel count. For other changes pass a `DecodeLimits` value to `decode_rgba8_with_limits` or `decode_pixels`. Large images may require raising more than one limit.

| Limit | Default | What it counts |
| --- | ---: | --- |
| `max_pixels` | 4,194,304 | Width times height |
| `max_input_bytes` | 32 MiB | Whole input slice |
| `max_chunks` | 8,192 | Every chunk through IEND, including metadata |
| `max_idat_chunks` | 4,096 | Image data chunks, including empty ones |
| `max_deflate_blocks` | 8,192 | Blocks, including empty blocks that rebuild Huffman tables |
| `max_scanline_bytes` | 40 MiB | Packed rows and filter bytes across all passes, even when streamed |
| `max_memory_bytes` | 64 MiB | Requested heap storage |

For example, a host that accepts tiles up to 512² pixels can also cap input at 2 MiB and requested heap storage at 8 MiB.

```rust
use ml2d_png::{DecodeLimits, Error, Image, decode_rgba8_with_limits};

fn decode_tile(bytes: &[u8]) -> Result<Image, Error> {
    let limits = DecodeLimits {
        max_pixels: 512 * 512,
        max_input_bytes: 2 << 20,
        max_scanline_bytes: 3 << 20,
        max_memory_bytes: 8 << 20,
        ..Default::default()
    };
    decode_rgba8_with_limits(bytes, limits)
}
```

The heap budget counts the RGBA result, row and inflation buffers, IDAT references, a joined copy for multi-chunk files and a conservative allowance for Huffman tables. It excludes the caller's input, the stack and allocator overhead. The host still needs to bound downloads and concurrent work. Exceeding a limit or failing a buffer reservation returns `Error::TooLarge`. The encoder also returns `Error::TooLarge` on allocation failure.

The decoder is written in safe Rust. The `png` crate is only a development dependency, which the tests use as the reference for valid and damaged files.

* The decoder checks critical chunk CRCs and ignores damaged ancillary chunks. It checks Adler-32 when the stream ends at the last pixel and the checksum is available. Once it has all pixels, it can accept a missing trailer or extra decompressed bytes without checking Adler-32.
* Non-interlaced images with 8-bit samples are decoded in steps, as described below. For the others the whole stream is inflated first, which takes up to eight bytes per pixel in addition to the output.
* DEFLATE decoding uses a 12-bit table whose entries hold up to three literals. The entries are packed in reverse order to avoid copying the 16 KiB table. When the only distance code is a single bit for distance one, the decoder checks that bit directly and repeats the preceding byte. It pauses every 64 KiB so that filters and Adler-32 run on bytes still in cache.
* SIMD builds reconstruct 8-bit RGB and RGBA Up rows in groups of 16 pixels using four independent vectors, then handle any remaining pixels. For RGB, an Up row of zero differences after the first row copies the preceding RGBA row, including its opaque alpha.
* A Paeth pixel depends on the one to its left, which leaves vector units idle. Four consecutive Paeth rows are decoded together, each one pixel behind the row above. NEON and Wasm SIMD128 check the interior row bounds once for eight steps. For shorter sequences they process the channels of a single pixel together.
* Where the left and upper-left pixels match and the differences are zero, Paeth always predicts the pixel above. Such blocks are copied.

## Local checks

The CI and weekly property tests vary the image dimensions, bit depth, interlacing, metadata count and IDAT boundaries. They check decoding at the exact limits and rejection one chunk or one scanline byte below them.

Run these commands from the crate directory. The Wasm check requires Node.js with TypeScript support and Rust's `wasm32-unknown-unknown` target. It enables overflow checks and caps linear memory at 8 MiB to test invalid dimensions and recovery from allocation failures.

```sh
cargo test --locked -p ml2d-png
cargo build --locked -p ml2d-png --profile wasm --target wasm32-unknown-unknown
node tests/wasm/run.ts
```

To check the feature combinations, dependencies and lints, run the following in the same directory.

```sh
cargo test --locked -p ml2d-png --no-default-features --features decode
cargo test --locked -p ml2d-png --no-default-features
cargo test --locked -p ml2d-png --no-default-features --features simd
cargo tree --locked -p ml2d-png --no-default-features -e normal
cargo clippy --locked -p ml2d-png --all-targets -- -D warnings
```
