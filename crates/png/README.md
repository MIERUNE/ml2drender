# ml2d-png

Experimental single-threaded PNG codec for RGBA8 map renderings. This library
works independently of the renderer. The renderer still uses its existing PNG
encoder by default. The `ml2d-png` encoder implements PNG filtering, DEFLATE
and Adler-32 in safe Rust. Both `decode` and `simd` are enabled by default.
Its only runtime dependencies are `crc32fast` and, for SIMD, `fearless_simd`.

For an encoder-only build with SIMD from a sibling crate in this workspace, use

```toml
[dependencies]
ml2d-png = { path = "../png", default-features = false, features = ["simd"] }
```

```rust
use ml2d_png::encode_rgba8;

fn main() -> Result<(), ml2d_png::Error> {
    let rgba = [1, 2, 3, 0, 4, 5, 6, 255];
    let png = encode_rgba8(&rgba, 2, 1)?;
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    #[cfg(feature = "decode")]
    assert_eq!(ml2d_png::decode_rgba8(&png, 2)?.pixels.as_flattened(), rgba);
    Ok(())
}
```

## Tests

From this directory, run `cargo test --locked` for the native suite and
`node tests/wasm/run.ts` for dimension checks and recovery after allocation
failures. The latter needs Node.js with TypeScript support and Rust's
`wasm32-unknown-unknown` target. It enables overflow checks and limits
WebAssembly memory to 8 MiB.

## Encoding

* Input is tightly packed, row-major RGBA8 with straight alpha. All four bytes
  are preserved even under zero alpha. Output is non-interlaced with one IDAT.
* Opaque images are written as RGB, others as RGBA. The encoder checks the
  first and last rows for transparency before attempting RGB. If it encounters
  a translucent pixel in the interior, it restarts as RGBA. This can still
  take up to twice as long when transparency starts late.
* PNG Sub turns horizontal spans into zeroes on the first row. PNG Up does
  the same for vertical spans on subsequent rows. A run starts with
  a literal zero followed by DEFLATE matches at distance one. No dictionary
  search is needed. Short runs use a lookup table and long runs batch up to
  eight full-length DEFLATE matches per write.
* Each row is reduced to one bit per changed pixel. The encoder visits only the
  set bits and writes each pixel together with the possibly empty zero run
  before it. Only the first set bit per 64-pixel mask can follow a run longer
  than the lookup table covers.
* The canonical Huffman tree favors small signed differences. Four literals
  fit in one 64-bit write with room for the preceding partial byte. When alpha
  is unchanged or omitted, the preceding short run fits as well. On AArch64
  with NEON, RGB rows and dense RGBA rows use a 256 KiB read-only table for
  channel pairs. Other paths use a 1 KiB table of individual channel codes.
  The DEFLATE header uses repeat code 16 for runs of equal Huffman lengths.
* On sparse rows the encoder computes Adler-32 from the weighted contributions of nonzero
  pixels during encoding. PNG chunk checksums use
  `crc32fast`, except on Wasm with SIMD128. Wasm has no CRC or carry-less
  multiply instruction, so `src/crc.rs` folds the data with byte XORs from a
  sparse multiple of the CRC-32 polynomial (about 27 GB/s versus 4.4 GB/s on
  Apple Silicon with Node, for 64 KiB or more). When the
  stream would exceed the stored size, the encoder writes stored DEFLATE blocks
  of up to 65,535 bytes into the same buffer. It repeats the same filters to
  reuse the original Adler-32 checksum.
* The image is one IDAT chunk, which can hold at most 2³¹ − 1 bytes. Encoding
  returns `Error::TooLarge` beyond that. Memory includes the
  input, a scanline and the output allocation, which can exceed the final size.
  The codec does not preserve metadata, apply color management or support APNG.

## Filter and DEFLATE measurements

The baseline already used changed-pixel masks, RGB output for opaque images,
and NEON or Wasm SIMD128. Each cell shows the median percentage change in
thread CPU time and the number of rounds in which the new encoder was faster.
Negative values mean less time. The last column compares output sizes in bytes.

| Input | Apple Silicon | Wasm SIMD128 | Before → after |
| --- | ---: | ---: | ---: |
| Bright 512² view | −9.7% (35/36) | −0.9% (26/36) | 300,053 → 299,022 |
| Bright 512² XYZ | −9.1% (35/36) | −1.5% (26/36) | 311,754 → 310,840 |
| Bright 1024² | −7.8% (33/36) | −0.5% (23/36) | 793,560 → 791,196 |
| Bright 2048² | −8.0% (35/36) | −2.6% (35/36) | 1,835,200 → 1,829,951 |
| Roads 2048² | −8.9% (36/36) | −4.4% (35/36) | 984,560 → 979,605 |
| Labels 2048² | −0.1% (19/36) | −2.1% (26/36) | 425,482 → 424,941 |
| Random noise 512² | +1.0% (15/36) | +1.4% (6/36) | 1,049,236 → 1,049,236 |

The edge check saved 49% native and 45% Wasm on Bright 1024² with the last
pixel made translucent. Moving that pixel one row up still triggered an
RGBA restart, with 4% saved on native and no measurable change on Wasm.

Three processes per platform ran 12 timed rounds each, rotating through
all six orders of the baseline, the new encoder and LastPNG 0.6.0 Ultrafast
with exact pixels. Rust 1.100.1 release builds with LTO and Node 26.13.0 on
Apple Silicon. Input bytes were in memory. Timings exclude warmup, rendering,
I/O and copying the input into Wasm. All 17 inputs decoded to the original
pixels, with byte-identical output from native and Wasm for the new encoder.

On Bright 2048², LastPNG took 4.835 ms native and 17.226 ms Wasm versus
1.847 ms and 3.200 ms for ml2d-png (medians). LastPNG produced 1,819,306
bytes, about 0.6% smaller. On the 256² satellite image, native times were
similar and LastPNG produced 102,194 bytes versus 113,960 for ml2d-png.

## Earlier RGB output measurements

PNG size in KiB, and the change in encode time from always writing RGBA. Times
compare the minimum of 30 interleaved runs per image across two processes per
platform on a busy machine (Apple Silicon, Node 26.13.0 with SIMD128).
LastPNG 0.6.0 used Ultrafast with exact pixels.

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

Two further ideas were rejected. Matching repeats of the previous pixel's
difference saved another 1 to 4% on opaque maps, but a prototype took about
25 to 30% longer. A Huffman table fitted to these maps saved about 2% by
estimate on the maps it was fitted to and nothing on held-out ones.

## Earlier architecture-specific encoding measurements

These predate RGB output.

Median change in thread CPU time per encode relative to the preceding
changed-pixel mask implementation. Negative values mean less time. Counts
show how often the new encoder was faster in 36 paired rounds.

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

Rust 1.100.1 release builds with LTO on Apple Silicon, Node 26.13.0 for
Wasm. Each of three processes rotated through all six orders of the old
encoder, new encoder and LastPNG 0.6.0 Ultrafast with exact pixels. The
comparison uses the median of per-round ratios because system load varied.
It excludes warmup, rendering, I/O and copying input into Wasm.

For the three Bright view sizes, the new encoder used 47–59% less CPU
time than LastPNG on native and 78–81% less on Wasm. The 2048² map took
1,985,140 bytes versus 1,819,306 with LastPNG. The two ml2d-png versions
produced identical PNG bytes across native and Wasm for all 15 inputs.

## Earlier changed-pixel mask measurements

Change in PNG encode time relative to the paired Huffman table version that the
masks replaced. The machine was busy with other builds, so these compare the
minimum of 60 interleaved runs per image across two processes per platform.
Absolute times were about twice those on an idle machine and are omitted. The
comparison used Apple Silicon, release builds with LTO and Node 26.13.0 with SIMD128.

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

All outputs are byte-identical. Repeating one small satellite tile lets the CPU
learn its branches, which favors the older encoder. Cycling through 48 variants
of that tile gave −7% native and −9% Wasm. Without SIMD, an earlier build of the
masks was faster on maps but slower on sparse images, with labels about 25% and
solid color about 50% slower on Wasm than the encoder before the paired table.

## Earlier paired Huffman encoding measurements

These predate the changed-pixel masks, which replaced the paired Huffman table.
They are median encode times in milliseconds from 54 rounds per image
and platform, after warmup. Three processes ran all six orders of the three
encoders on identical in-memory RGBA8 input. The comparison used Apple
Silicon, Rust 1.100.1 release builds with LTO and Node 26.13.0 with SIMD128.
LastPNG 0.6.0 used Ultrafast with exact pixels. The previous version includes
SIMD and predates the paired Huffman table and run batching.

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

The two ml2d-png versions produced identical PNG bytes across all 15 inputs.
The 512² XYZ output was 339,184 bytes versus 312,681 for LastPNG, which
can emit RGB for opaque images. On the synthetic gradient, native LastPNG
was slightly faster (0.327 versus 0.337 ms) and produced 95,189 bytes versus
288,364. Labels and random noise were slightly slower than the previous
version on both platforms. The measurements exclude rendering, file I/O
and input transfer to Wasm.

## SIMD

The `simd` feature uses `fearless_simd` on Wasm with SIMD128 and little-endian
AArch64 with NEON. Other targets, including x86-64, use the scalar encoder.
On rows at least 128 bytes wide, one pass applies the Up filter and builds the
changed-pixel masks in 16-byte vectors. The previous row's compressed size
predicts whether that pass should also sum Adler-32, which pays off on dense
rows. After a highly compressible row, a vector comparison checks for an exact
repeat before emitting a run of zeroes. All paths emit the same PNG bytes,
including across 64 KiB match boundaries.

The dense Adler-32 pass groups four vectors on NEON and one on Wasm. For
each group it adds the sum of all earlier bytes to the prefix accumulator
once, then accounts for the positions within the group at the end of each
2 KiB chunk. The column sums fit signed 16-bit lanes, which lets Wasm use
`i32x4.dot_i16x8_s`. Wasm checks for a repeated row with `v128.any_true`
and keeps the long-run writer outside the per-pixel loop.

These earlier measurements predate the paired Huffman table. The table
gives median PNG encoding times in ms before and after adding SIMD
on Apple Silicon and Node 26.13.0, with 54 paired measurements across three
processes per platform. Input RGBA bytes were already in memory.

| Input | Native before | Native SIMD | Wasm before | Wasm SIMD |
| --- | ---: | ---: | ---: | ---: |
| Bright 512² | 0.549 | 0.519 | 0.736 | 0.711 |
| Bright 1024² | 1.675 | 1.594 | 2.222 | 2.146 |
| Bright 2048² | 4.458 | 4.386 | 5.794 | 5.803 |
| Labels 2048² | 1.086 | 1.076 | 1.449 | 1.437 |
| Roads 2048² | 2.103 | 2.043 | 2.741 | 2.773 |
| Solid color 2048² | 0.478 | 0.255 | 0.604 | 0.313 |
| Satellite 256² | 0.152 | 0.129 | 0.228 | 0.205 |

## Decoding

`decode_rgba8` accepts PNGs of every color type and bit depth, interlaced
or not. It expands palettes, grayscale and transparency, and keeps the high byte
of 16-bit samples. Its second argument bounds the number of output pixels.
An animated PNG decodes to its static image.

The default limits for a single decode are 32 MiB of input, 4,096 IDAT chunks
(including empty chunks), 65,536 DEFLATE blocks and 64 MiB of requested heap
storage. `decode_rgba8(bytes, max_pixels)` uses the supplied pixel count with
these limits. `decode_rgba8_with_limits` accepts a `DecodeLimits` value whose
default pixel count is 4,194,304. Large images may require raising more than
one limit.

```rust
# #[cfg(feature = "decode")]
# fn example(bytes: &[u8]) -> Result<ml2d_png::Image, ml2d_png::Error> {
use ml2d_png::{DecodeLimits, decode_rgba8_with_limits};
let limits = DecodeLimits {
    max_pixels: 512 * 512,
    max_input_bytes: 2 << 20,
    max_memory_bytes: 8 << 20,
    ..Default::default()
};
decode_rgba8_with_limits(bytes, limits)
# }
# fn main() {}
```

The heap budget counts the RGBA result, row and inflation buffers, IDAT
references, a joined copy for multi-chunk files and a conservative allowance
for Huffman tables. It excludes the caller's input, the stack and allocator
overhead. The host still needs to bound downloads and concurrent work.
Exceeding a limit or failing a buffer reservation returns `Error::TooLarge`.
The encoder also returns `Error::TooLarge` on allocation failure.

The decoder is written in safe Rust. The `png` crate is only a development
dependency, which the tests use as the reference for valid and damaged files.

* The CRCs of critical chunks and the Adler-32 checksum must match. Ancillary
  chunks with a wrong CRC or invalid contents are ignored. An image whose stream
  is cut off or continues after the last pixel is accepted without comparing
  Adler-32.
* Non-interlaced images with 8-bit samples are decoded in steps, as described
  below. For the others the whole stream is inflated first, which takes up to
  eight bytes per pixel in addition to the output.
* DEFLATE decoding uses a 12-bit table whose entries hold up to three literals.
  The entries are packed in reverse order to avoid copying the 16 KiB table.
  When the only distance code is a single bit for distance one, the decoder
  checks that bit directly and repeats the preceding byte. It pauses every
  64 KiB so that filters and Adler-32 run on bytes still in cache.
* For 8-bit RGB, an Up row of zero differences after the first row copies
  the preceding RGBA row, including its opaque alpha.
* A Paeth pixel depends on the one to its left, which leaves vector units idle.
  Four consecutive Paeth rows are decoded together, each one pixel behind the
  row above. NEON and Wasm SIMD128 check the interior row bounds once for
  eight steps. For shorter sequences they process the channels of a single
  pixel together.
* Where the left and upper-left pixels match and the differences are zero, Paeth
  always predicts the pixel above. Such blocks are copied.

### Initial decoding measurements

Decode time in ms to RGBA8, minimum over repeated interleaved runs on a busy
machine (Apple Silicon, Node 26.13.0 with SIMD128). Compare within a row only.
Rivals used their default checksum settings, or `new_fast` for `zune-png`:
`png` skips Adler-32 and `zune-png` skips both checks. `blazediff-png` used its
Rust backend. "zlib" files come from Pillow at level 6 with adaptive filters.
All four decoders produced identical pixels.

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

The gradient alternates Up and Paeth rows, which rules out grouping. x86-64 uses
the scalar paths, whose speed has not been compared.

### Decoder optimization measurements

Median time in ms for PNG bytes in memory to RGBA8, before and after the
DEFLATE and row filter changes. Apple Silicon, Rust 1.100.1 release with LTO,
Node 26.13.0 for Wasm SIMD128. Each input had two runs of 12 timed rounds
after warmup, rotating the order of the original decoder, the filter changes
alone and the full changes. Both platforms produced identical RGBA bytes
across all three versions. These runs are independent of the earlier table.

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

## Local checks

Run these checks from the repository root with the project's Rust toolchain.

```sh
cargo test --locked -p ml2d-png
cargo test --locked -p ml2d-png --no-default-features --features decode
cargo test --locked -p ml2d-png --no-default-features
cargo test --locked -p ml2d-png --no-default-features --features simd
cargo tree --locked -p ml2d-png --no-default-features -e normal
cargo clippy --locked -p ml2d-png --all-targets -- -D warnings
cargo build --locked -p ml2d-png --profile wasm --target wasm32-unknown-unknown
cargo run --locked -p ml2d-png --profile native --example png_encode -- /path/to/tile.png
cargo run --locked -p ml2d-png --profile native --example png_decode -- crates/cli/tests/projected/eqearth-pacific.png
```

Both examples read each file outside the timer, warm up six times and report
the median of 31 calls. `png_encode` checks an RGBA round trip before timing
the encoder. `png_decode` measures decoding the PNG bytes to RGBA8, including
the checksum checks. For comparisons, alternate implementations on identical
inputs.

## First measurements

These measurements predate the in-house stored-block writer and SIMD. They used
Apple Silicon, Rust 1.100.1 release with LTO, Node 26.13.0 for Wasm SIMD128.
Median PNG encode time in ms, four processes per platform and 12 timed rounds
per process, rotating through all six orders after warmup. The input is
Bright z14 drawn with local resources at pixel ratios 1 and 4. LastPNG used
Ultrafast with exact pixels and could emit RGB on opaque input.

| Platform and input | ml2drender b0179e8f | LastPNG 0.6.0 | ml2d-png |
| --- | ---: | ---: | ---: |
| Wasm 512² | 1.239 | 2.217 | 0.874 |
| Wasm 2048² | 10.379 | 20.733 | 6.734 |
| Wasm labels 2048² | 4.492 | 12.550 | 1.662 |
| Native 512² | 0.825 | 0.529 | 0.603 |
| Native 2048² | 7.461 | 5.885 | 5.308 |

For the 2048² map, PNG sizes in the same order were 2,068,040, 1,819,306 and
1,985,140 bytes. Size depends on the input. A synthetic 512² gradient grew
from 227,020 to 288,364 bytes compared with the original encoder.

With the prototype substituted in a temporary Wasm build, the median time
for renderer initialization and PNG rendering of the 2048² map fell from
31.59 to 28.68 ms. The prototype was faster in 36 of 36 paired rounds.
Both used precompiled modules, a fresh renderer for each image, local resources
in memory, 1x sprites and Semibold glyphs for unavailable Regular and Italic
ranges. Timings exclude downloads and module compilation. Results on other
architectures and Wasm engines have yet to be measured.
