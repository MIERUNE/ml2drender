---
type: Measurement
title: "Stationary symbol fades"
status: stable
---

# Stationary symbol fades

Compared with ml2drender 6f4ea91 on macOS arm64 using Node 26.13.0. This change is confined to the renderer. It uses the existing ml-style-vm layout and zoom group indices. It saves collision placements before applying fades, which can append outgoing symbols. For a stable Mercator view, it can also save the premultiplied pixels below the first symbol and redraw all subsequent layers in order.

The first complete frame arms reuse. The next matching frame can save the background, so continuously moving cameras avoid framebuffer copies. The pixel cache is capped at 16 MiB. The original measurements below excluded warps. [Direct Globe output](#direct-globe-output) can now reuse the snapshot as well. Heatmaps and opaque passes above the first symbol still require a redraw. Camera changes, trimming, rendering option changes and completed fades invalidate the snapshot. A glyph-only preview can keep the background while updating placement as glyph ranges arrive.

## Memory and state changes

The limit bounds the additional RGBA8 snapshot per renderer, especially on WASM where growing linear memory can raise the high-water mark permanently. It is a memory budget, not a measured performance crossover. Count physical target pixels after scaling. 1660 × 1440 costs 9.12 MiB and 2048 × 2048 fits exactly. At 3840 × 2160 the copy would cost 31.64 MiB, so the renderer redraws the background but can still reuse symbol placements during a fade.

The state invalidation fix in #124 covers global state changes and feature state merges, removals, clears and bulk replacements. Even paint-only updates can change pixels below the first symbol. `stationary_fades_track_state_changes` starts an icon fade, saves the background at a fixed camera, then changes the background or a feature's circle color. The next frame shows the new color while the fade continues.

## Reproduction

Build both checkouts with `cargo build --locked -p ml2drender-wasm --profile wasm --target wasm32-unknown-unknown`. Use separate MapRenderer instances with symbolFadeDuration 180, local resources and the Berlin center and MVT source from scripts/bench.ts. Use bright-v9.json and basic-v9.json at 768 × 768, DPR 1. For the overlay variants append a GeoJSON fill, a red square extending 0.002 degrees north and east from the center at opacity 0.2 or 1.

Use a mock performance.now. Check RGBA bytes and isFading after every frame at zooms 15, 14, 15, 16, 15, 14.99 and 15, advancing by 16.67 ms. Hold each zoom for 14 frames except 14.99 for five to reverse a fade. For the moving control, add 0.015 zoom and 0.2 degrees bearing per frame within each block.

Time 12 renderView calls per block with process.threadCpuUsage, alternating z14 and z15, restarting each block 300 ms after the previous start. Rotate the order of the baseline, a background-only prototype and the combined implementation. Discard two warmup blocks and use 11 measured blocks. Include the first two draws and all restoration costs. Exclude worker messages and browser presentation.

## Results

Median CPU milliseconds per frame across blocks. The final column is the median of paired percentage changes against baseline, computed before rounding.

| Case | Baseline | Background only | Combined | Paired change |
| --- | ---: | ---: | ---: | ---: |
| Bright | 4.921 | 1.376 | 1.357 | −73.74% |
| Bright with translucent overlay | 4.912 | 1.424 | 1.335 | −73.66% |
| Basic | 2.572 | 0.589 | 0.602 | −79.02% |
| Bright moving control | 6.383 | 6.420 | 6.404 | −1.02% |

The background accounts for most of the gain. The placement change had mixed incremental results. Moving frames were effectively unchanged. All 445 frame comparisons including the opaque overlay matched in RGBA and isFading. Gzip size increased by 1,768 bytes. WASM linear memory after the comparison sequence rose from 17.44 to 20.56 MiB on Bright and from 17.50 to 21.75 MiB with the translucent overlay. This measures allocated linear memory, not live heap or total browser memory.

## Direct Globe output

When all visible layers draw directly onto the Globe, one premultiplied snapshot captures everything below the first symbol. Save and restore the output at its cropped physical size. Leave the intermediate Mercator picture empty. Draw symbols, overlays and the atmosphere again each frame. An active raster crossfade prevents the renderer from retaining a snapshot.

Compared to `69f9c5f` on macOS arm64 with Rust 1.100.1 and Node 26.13.0. The [offline replay](globe-stationary-fades.mjs) adds 21 icons and a translucent circle overlay to the GL JS `projection/globe/raster-planet` fixture. It alternates zooms 1.9 and 2.1 and steps the clock by 50 ms. Each 200 ms fade begins on the zoom change. The four subsequent draws include the first background copy and the final frame. The pan control also advances longitude by 0.1 degrees every frame.

| View (CSS px) | DPR | Motion | Before (ms) | After (ms) | Paired saving | Faster | Wasm memory (MiB) |
| --- | ---: | --- | ---: | ---: | ---: | ---: | --- |
| 512 × 384 | 1 | Stopped | 11.08 | 4.80 | 56.1% | 12/12 | 6.38 → 6.88 |
| 1062 × 420 | 2 | Stopped | 35.05 | 15.99 | 54.2% | 12/12 | 20.31 → 27.13 |
| 512 × 384 | 1 | Pan | 22.48 | 22.42 | −0.2% | 6/12 | 6.63 → 6.63 |
| 1062 × 420 | 2 | Pan | 60.81 | 60.93 | −0.2% | 6/12 | 20.31 → 20.31 |

Times are median totals for four draws using `process.threadCpuUsage()` around `renderView`. Renderer order alternates each frame. Discard the first three of 15 blocks and take the median of the paired savings `1 - after / before`. Two earlier stationary runs saved 53.5–56.0% and 52.0–52.6% respectively. Panning showed no clear timing change. Memory is the high-water mark of Wasm linear memory per instance. All 300 frames matched in RGBA bytes and fade state. The browser module grew by 263 bytes, or 56 bytes with `gzip -n -9`.

Build both checkouts separately. In the candidate checkout with the GL JS fixtures installed, set `BASE` to the baseline checkout and run the comparisons.

```sh
cargo build --locked --profile wasm --target wasm32-unknown-unknown -p ml2drender-wasm
module=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
node --no-liftoff --no-wasm-lazy-compilation docs/measurements/globe-stationary-fades.mjs "$BASE/$module" "$module"
node --no-liftoff --no-wasm-lazy-compilation docs/measurements/globe-stationary-fades.mjs "$BASE/$module" "$module" pan
node scripts/compare-wasm.ts "$BASE/$module" "$module"
cargo test --locked -p ml2drender --lib -- stationary_fades glyph_previews raster_crossfade_works_in_globe
```
