# Reserving output for a grid of cached tiles

Bright reached 289 Wasm pages in a sequence of 340 tiles on `3e3411f`.
At 512 × 512, one RGBA image needs 16 pages. Memory grew by 17 pages
on tile 42 during `renderer_render`, and the returned image changed
address. Preparing a tile can split the space left by the previous image
into smaller allocations.

When moving between Mercator tiles of the same size and pixel ratio,
the renderer can use the [existing reservation](progressive-glyph-previews.md#buffer-allocation-after-trimming-tiles)
with bucket caching enabled. It waits for source data, then reserves
capacity before glyph planning can slice an overzoomed parent. It reserves
color first and depth if the previous frame used it. Overlapping tile
requests share a single reservation capped at 16 MiB. Drawing consumes it.
A resize, a switch to a non-tiled view or a projection change discards it.
The renderer still reserves before loading sources after a low-memory trim.

## Results

Node 26.13.0, macOS arm64, Rust 1.100.1, Wasm SIMD. Each row starts
a fresh renderer per style with `cache: {ttlMs: Infinity}` and visits
the same 340 XYZ tiles at z14–17, lowest zoom first. Values are peak
Wasm linear memory in MiB, including allocator slack. Host memory is
excluded. All 4,760 pairs of RGBA buffers matched byte for byte.

| CSS tile | DPR | CSS margin | Bright before | Bright after | Basic before | Basic after |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 256 | 1 | 0 | 16.1250 | 16.0625 | 8.3125 | 8.3125 |
| 512 | 1 | 0 | 18.0625 | 17.0000 | 9.1875 | 9.1875 |
| 1024 | 1 | 0 | 19.7500 | 18.2500 | 15.5000 | 11.8750 |
| 256 | 2 | 0 | 16.2500 | 16.0000 | 9.2500 | 8.9375 |
| 512 | 2 | 0 | 22.5000 | 20.6875 | 13.6250 | 13.6250 |
| 256 | 2 | 64 | 13.8125 | 13.0000 | 6.7500 | 6.7500 |
| 512 | 2 | 64 | 21.2500 | 18.4375 | 11.6875 | 11.6875 |

Traversal order matters. Running the same grid in reverse also preserved
every pixel, but Basic used slightly more memory. At 512 CSS pixels and
DPR 1 the peaks went from 15.25 to 14.3125 MiB for Bright and from
9 to 9.125 MiB for Basic. At DPR 2 with 64 CSS pixels of margin they
went from 21.875 to 19.125 MiB for Bright and from 12.25 to 12.875 MiB
for Basic.

For Bright at 512 CSS pixels and DPR 1 in the original order, the 340 images used 33 distinct
output addresses before and three after. The allocator decides where the
buffer lands. The unit test checks that drawing consumes the reserved
capacity even if a second request moves the camera first.

## Reproduction

Build each checkout with `cargo build --locked -p ml2drender-wasm --profile wasm --target wasm32-unknown-unknown`.
With the GL JS fixtures and TypeScript available in the candidate checkout,
run the regular grid benchmark with the base checkout at `../base`.

```sh
node scripts/bench.ts main=../base candidate=. --paired --thread-cpu --samples 9 --filter '340 XYZ'
cargo test --locked --release -p ml2drender cached_tiles_reserve_one_output_across_requests
```

For the other rows, set `tileSize`, `pixelRatio` and `margin` on the
tile returned by `grid` in `scripts/bench.ts`. For reverse order, call
`tiles.reverse()` after building the array in `pyramid`. To trace output addresses,
read `out_ptr()` immediately after each `renderer_render` call and before
the JS wrapper clears the output. A Wasm page is 64 KiB.

### Checking allocation order

Run the optional grids to reproduce three of the peaks above without editing
the script. This compares the pixels of all 428 tiles and reports the first
tile that reached each peak, counting from one. Use a single sample to
inspect memory. Time comparisons need repeated samples.

```sh
node scripts/bench.ts main=../main candidate=. --tile-grids --paired --pixels --samples 1 --report-only
```

All three cases output 1024 × 1024 pixels. Basic starts with four 1024 CSS
pixel tiles at z14. Bright traverses z14–16 at 512 CSS pixels with DPR 2
and a 64 CSS pixel margin. The last case uses the same display settings
for Basic and visits the full z14–17 grid in reverse, including the order
within each zoom. Check each peak separately. A change can shift a memory
increase to a later tile or a different style while the overall peak falls.
The default CI benchmark skips these grids.
