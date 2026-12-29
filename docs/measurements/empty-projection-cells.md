---
type: Measurement
title: "Empty cells in projected tile masks"
status: stable
---

# Empty cells in projected tile masks

When every corner of a grid cell has a missing longitude, a visible sliver of the Globe can still cross the cell. Use the disk intersection test from `world_row` before skipping the entire cell. The test uses coordinates in the full frame, with one pixel of slack at the limb. Remaining cells use the usual owner lookup. The reference owner and mask test includes a wide, rotated Globe at DPR 1.5 with an 11 px margin cropped away.

## Wasm replay

Compared to `6c6f655` with Rust 1.100.1 and Node 26.13.0 on macOS arm64. The table measures thread CPU time inside `renderView` on the GL JS `projection/globe/fill-planet-tiles` fixture. This small map isolates the cost of finding the tile for each pixel. The savings depend on how much of the frame lies outside the disk.

| Center zoom | CSS pixels | Before (ms) | After (ms) | Paired saving | Faster frames |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | 1062 × 420 | 10.264 | 6.581 | 36.63% | 89/90 |
| 1 | 512 × 384 | 7.574 | 6.314 | 18.63% | 72/90 |
| 2.87 | 1062 × 420 | 6.407 | 4.788 | 24.58% | 78/90 |
| 2.87 | 512 × 384 | 2.361 | 2.313 | 0.58% | 46/90 |

The two modules produced identical RGBA bytes on all 400 frames. At zoom 2.87 on the smaller view the difference was inconclusive. On the native render suite all 1,476 image hashes and HyAB results matched. The browser SIMD comparison also matched 1,303 standard, 800 hillshade and 876 raster images byte for byte. The browser module grew by 460 bytes, or 244 bytes with `gzip -n -9`.

## Reproduction

Build the browser module in both checkouts. Run the tests and image comparison in the candidate checkout with the GL JS fixtures installed.

```sh
cargo build --locked --target wasm32-unknown-unknown --profile wasm --no-default-features -p ml2drender-wasm
cargo test --locked -p ml2drender --lib owner_runs_match_pixel_owners_and_masks
node scripts/compare-wasm.ts before.wasm after.wasm
```

For timing use Node with `--no-liftoff --no-wasm-lazy-compilation`. Compile each module once with `new WebAssembly.Module`. For each row initialize one `MapRenderer` per module with `cache.ttlMs = Infinity`. Resolve `local://` under `fixtures/render/assets`. Render the fixture's center at bearing zero, DPR 1, with frames 0 through 99 at `zoom + 0.105 * Math.sin(0.27 * frame)`. Alternate the first renderer on each frame. Measure user plus system time with `process.threadCpuUsage()`, comparing the bytes outside the timed section. Drop the first ten frames for timing. Report the median of each series and the median of the per-frame savings `1 - after / before`.
