# ml2d-webp

A single-threaded lossless WebP codec for map tiles, written in safe Rust
with no runtime dependencies. The renderer encodes with this crate and uses
its decoder for simple VP8L tiles. It uses `image-webp` for other WebP inputs.

```rust
let rgba = [23, 45, 67, 255, 89, 10, 11, 0];
let bytes = ml2d_webp::encode_rgba8(&rgba, 2, 1).unwrap();
let image = ml2d_webp::decode_rgba8(&bytes).unwrap();
assert_eq!(image.pixels.as_flattened(), rgba);
```

Input is tightly packed, unpremultiplied RGBA8 in row order. RGB values under
zero alpha survive a round trip. Each dimension must be between 1 and 16,384.
A length mismatch or invalid dimension returns `Error::Dimensions`. A failed
output reservation returns `Error::TooLarge`. The output
contains one VP8L chunk. The encoder writes no metadata, animation or lossy data.

## Tests

From this directory, run `cargo test --locked` for the native suite and
`node tests/wasm/run.ts` for dimension checks and recovery after allocation
failures. The latter needs Node.js with TypeScript support and Rust's
`wasm32-unknown-unknown` target. It enables overflow checks and limits
WebAssembly memory to 8 MiB.

## Decoding map tiles

`decode_rgba8` takes a complete WebP file and returns an optional
`DecodedImage` with width, height and straight RGBA8 pixels. The renderer
passes those bytes directly to the DEM loader. For a regular raster texture
it premultiplies the pixels on upload. An alpha of zero never erases elevation
data in the DEM path.

The decoder accepts a single VP8L chunk. It handles all four transforms,
spatial prefix groups, overlapping copies and the color cache.
Subtract-green is undone while decoding when it is the first transform to
undo, without another pass over the image. Predictor mode 11 skips the
distances when a neighbor equals the top-left pixel.
Predictor modes 12 and 13 operate on four 16-bit lanes in one word. The
decoder skips color transforms with zero coefficients, both for whole
images and for individual blocks.

A 10-bit lookup can decode one literal or up to two color cache references.
At a block boundary it consumes only the first reference, since the next
block may use a different code. When every copy repeats the previous pixel,
as in files from this encoder, the same lookup also decodes the copy length.
Copies of up to 16 pixels are written with a fixed length and then cut off,
so the output buffer reserves 16 spare pixels. Reading an occupied cache slot leaves it unchanged.
Copying an entire previous period also leaves the cache unchanged, so only
the final partial period needs to update the cache. The decoder builds
prefix tables by doubling the populated range for each additional bit.

The tile decoder returns `None` for unsupported or invalid inputs and when
a buffer reservation fails. It
limits the output to 4,194,304 pixels, each image to 256 prefix groups
and the full prefix tables to 1,048,576 entries in total. These limits
apply only to this fast path. The renderer retains its general WebP
decoder for larger images, VP8X containers and lossy VP8 imagery.

### Mapterhorn Terrain

[Mapterhorn Terrain](https://mapterhorn.com/data-access/) serves 512 px
Terrarium tiles. The table compares `ml2d-webp` at `e8b34b38` with the
optimized decoder on six tiles from [© Mapterhorn](https://mapterhorn.com/attribution),
retrieved 2026-12-30. Each number is the median in milliseconds of 48
alternating pairs after four warmup pairs. Native measures elapsed time
on Apple Silicon. Wasm measures thread CPU time in Node with SIMD128.
Both exclude I/O, transfer across the Wasm boundary, DEM padding and rendering.

| Tile z/x/y | Native ms | Wasm ms |
| --- | ---: | ---: |
| 3/7/3 | 0.0500 → 0.0482 | 0.056 → 0.054 |
| 6/56/25 | 1.2811 → 1.1668 | 1.446 → 1.284 |
| 9/454/201 | 2.1911 → 1.6365 | 2.510 → 2.051 |
| 12/2135/1458 | 2.1959 → 1.6128 | 2.400 → 1.817 |
| 12/3620/1618 | 2.2535 → 1.8882 | 2.545 → 2.254 |
| 12/3638/1612 | 2.0078 → 1.5450 | 2.039 → 1.641 |
| Sum of medians | 9.9794 → 7.8975 | 10.996 → 9.101 |

The sum fell by 20.9% on native and 17.2% on Wasm. A separate run of the
same 48-pair comparison against the renderer's original `image-webp` 0.2.4
RGBA conversion gave 12.542 → 8.763 ms on native and 13.083 → 9.200 ms
on Wasm. All six native decodes matched both baselines byte for byte.

The 29 benchmark images described below were also encoded with `ml2d-webp`
and decoded in 16 alternating pairs per image. Relative to `e8b34b38`, the sum
of medians fell by 4.6% on native and 8.4% on Wasm. The empty 2048² Wasm
image measured 2.045 → 2.047 ms. The Wasm outputs matched `dwebp` on all
29 images, the six terrain tiles and 152 additional synthetic lossless
streams. CI uses local synthetic fixtures only.

## Encoding

The format follows [RFC 9649 §2.6](https://www.rfc-editor.org/rfc/rfc9649.html#section-2.6)
and [§3](https://www.rfc-editor.org/rfc/rfc9649.html#section-3).
The encoder borrows the RGBA slice without copying the whole input.

- A 64-pixel mask identifies color changes, including runs crossing row
  boundaries. Each run starts with a transformed color or a reference to
  the color cache. Copies use a single distance symbol. Runs longer
  than 4,096 copies are split. Repeated pixels leave the cache unchanged.
- The color cache has 256 slots below 512² pixels, 1,024 below 1024² and
  2,048 from there on. A larger cache makes the file smaller but needs a
  longer list of code lengths, which costs small tiles more time than it saves.
- The first pass counts symbols after subtracting green. A single group of
  canonical Huffman codes serves the image. The histogram gives the exact
  output size so the writer can reserve space before emitting pixels.
  Codes have at most 14 bits, so that the four channels of a pixel fit in
  one write.
- A sample of adjacent pixels estimates how many runs are worth saving.
  Each saved run uses one 32-bit word for the transformed RGB or cache slot
  and the number of copies. Counts of 64 or more take one additional word.
  The encoder limits this buffer to 4 MiB. If the sample predicts too many
  runs, the reservation fails or the buffer fills, the encoder rescans the
  input instead. The choice leaves the encoded bytes unchanged.
- The output pass reads the saved runs, consulting the input for alpha only
  on transparent images. It packs each prefix and its length into one word.
  A color and the short copy after it share one write when they fit. When
  the histogram contains only literals, a direct loop skips cache lookups.

An earlier experiment copied matching spans from the row above. On the Tokyo
tiles it saved 8–11% in size versus the renderer but slowed native encoding.
Using the color cache with previous-pixel copies improved both metrics.

## Larger color caches

The comparison uses the encoder at `e8b34b38`, with 256 slots and 12-bit
codes for every image. Each cell is the median change over 24 pairs in one
process. Differences of up to about 2% are within the noise.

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

The comparison uses the original two-pass encoder at `f13c2a4b` and the same
inputs and environment as below. Each process ran four warmup pairs followed
by 16 timed pairs, alternating the order. Each time is the median over 48
samples from three processes, averaged across tiles for Tokyo.

| Input | Native ms | Wasm ms |
| --- | ---: | ---: |
| Tokyo tiles 512² | 1.050 → 0.821 | 1.696 → 1.153 |
| Tokyo tiles 1024² | 3.368 → 2.536 | 5.376 → 3.450 |
| Bright 2048² | 7.072 → 3.448 | 10.421 → 4.690 |
| Roads 2048² | 3.354 → 2.115 | 5.002 → 2.865 |
| Labels 2048² | 1.432 → 1.105 | 2.256 → 1.536 |
| Gradient 512² | 1.032 → 0.889 | 1.582 → 1.179 |
| Noise 512² | 0.896 → 0.837 | 1.511 → 1.576 |

All 29 images produced identical WebP bytes across the two encoders and
both targets. Wasm noise encoding took 4.3% longer. In fresh Wasm instances,
linear memory after one encode grew by an additional 0.44–0.88 MiB on the
512² Tokyo tiles, 1.25–2.56 MiB on the 1024² tiles and 2.63 MiB on Bright
2048². These are page counts converted to MiB, measured with input already
in Wasm memory. They do not include a running renderer.

## Encoding comparison with the renderer

The baseline is `image-webp` 0.2.4 with predictor transform disabled, as in
`ml2drender::encode_webp`. Each cell shows baseline → ml2d-webp. These are
encoder timings only. Rendering, network requests, file I/O and transfers
across the JS/Wasm boundary are excluded.

| Input | Native ms | Wasm ms | Bytes |
| --- | ---: | ---: | ---: |
| Tokyo tiles 512² | 1.313 → 0.884 | 2.020 → 1.198 | 348,545 → 303,107 |
| Tokyo tiles 1024² | 4.804 → 2.654 | 6.789 → 3.533 | 1,047,158 → 885,988 |
| Bright 2048² | 11.679 → 3.475 | 15.050 → 4.800 | 1,166,366 → 904,068 |
| Roads 2048² | 8.338 → 2.149 | 9.974 → 2.993 | 518,162 → 398,770 |
| Labels 2048² | 7.030 → 1.173 | 8.016 → 1.750 | 233,622 → 173,936 |
| Gradient 512² | 0.809 → 0.924 | 1.472 → 1.209 | 519,340 → 521,500 |
| Noise 512² | 0.870 → 0.831 | 1.732 → 1.581 | 1,048,674 → 1,048,692 |

Apple Silicon, Rust 1.100.1 with LTO and Node 26.13.0 with Wasm SIMD128.
Median of 16 samples after four warmups, alternating order. Native measures
elapsed time and Wasm measures thread CPU time. The Tokyo rows average the
per-tile medians and byte counts for eight OpenFreeMap Bright z14 tiles at
512 CSS pixels and DPR 1 or 2. The OpenStreetMap snapshot was
`20261227_080001_pt`. Tile x/y pairs were 14552/6451, 14553/6450, 14549/6451,
14549/6452, 14553/6454, 14554/6449, 14552/6450 and 14553/6451.

For a separate size reference, `cwebp` 1.6.0 with `-lossless -exact -m 0`
averaged 330,705 and 898,619 bytes on the same tiles. Other compression
settings can produce smaller files.

## Checks and native comparison

```sh
cargo test --locked -p ml2d-webp
cargo build --locked -p ml2d-webp --target wasm32-unknown-unknown --profile wasm
cargo run --locked -p ml2d-webp --profile native --example webp_encode -- 512 512 tile.raw
cargo run --locked -p ml2d-webp --profile native --example webp_decode -- tile.webp
```

The encoding example accepts width, height and one or more raw RGBA8 files.
The decoding example takes local VP8L files and checks pixel parity before timing.
Tests decode with the dev dependency `image-webp`. Version 0.2.4 reads
a 16,384-pixel dimension as zero, so the boundary test checks the header and the local decoder.
In a separate check, `dwebp` 1.6.0 decoded 630 Wasm-generated cases, including
both maximum dimensions tested individually, with exact RGBA. Native and Wasm
produced identical bytes on 29 benchmark images, all checked with `dwebp`.
