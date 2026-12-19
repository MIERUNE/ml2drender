# Stationary symbol fades

Compared with ml2drender 6f4ea91 on macOS arm64 using Node 26.13.0.
This change is confined to the renderer. It uses the existing ml-style-vm layout and zoom group indices.
It saves collision placements before applying fades, which can append outgoing
symbols. For a stable Mercator view, it can also save the premultiplied pixels
below the first symbol and redraw all subsequent layers in order.

The first complete frame arms reuse. The next matching frame can save the
background, so continuously moving cameras avoid framebuffer copies.
The pixel cache is capped at 16 MiB. Warps, heatmaps and opaque draws above
the first symbol use the regular background path. Resource delivery, camera
changes, trimming, rendering option changes and completed fades invalidate
the snapshot.

## Memory and state changes

The limit bounds the additional RGBA8 snapshot per renderer, especially on
WASM where growing linear memory can raise the high-water mark permanently.
It is a memory budget, not a measured performance crossover. Count physical
target pixels after scaling. 1660 × 1440 costs 9.12 MiB and 2048 × 2048
fits exactly. At 3840 × 2160 the copy would cost 31.64 MiB, so the renderer
redraws the background but can still reuse symbol placements during a fade.

When integrating #112, whichever branch lands second must call
`invalidate_frame()` on global state changes and feature state merges,
removals, clears and bulk replacements (including JSON entry points).
Even paint-only updates can change pixels below the first symbol. Keep
animation history. To reproduce, start an icon fade, render again at the
same camera to save the background, then change a global background color
or a feature's circle color below the icon. The next frame must show the
new color while the fade continues. A clean Git merge alone leaves stale
pixels with #112 at 5f843eb.

## Reproduction

Build both checkouts with `cargo build --locked -p ml2drender-wasm --profile wasm --target wasm32-unknown-unknown`.
Use separate MapRenderer instances with symbolFadeDuration 180, local resources
and the Berlin center and MVT source from scripts/bench.ts. Use bright-v9.json
and basic-v9.json at 768 × 768, DPR 1. For the overlay variants append a GeoJSON
fill, a red square extending 0.002 degrees north and east from the center at
opacity 0.2 or 1.

Use a mock performance.now. Check RGBA bytes and isFading after every frame at
zooms 15, 14, 15, 16, 15, 14.99 and 15, advancing by 16.67 ms. Hold each zoom
for 14 frames except 14.99 for five to reverse a fade. For the moving control,
add 0.015 zoom and 0.2 degrees bearing per frame within each block.

Time 12 renderView calls per block with process.threadCpuUsage, alternating
z14 and z15, restarting each block 300 ms after the previous start. Rotate
the order of the baseline, a background-only prototype and the combined
implementation. Discard two warmup blocks and use 11 measured blocks.
Include the first two draws and all restoration costs. Exclude worker messages
and browser presentation.

## Results

Median CPU milliseconds per frame across blocks. The final column is the
median of paired percentage changes against baseline, computed before rounding.

| Case | Baseline | Background only | Combined | Paired change |
| --- | ---: | ---: | ---: | ---: |
| Bright | 4.921 | 1.376 | 1.357 | −73.74% |
| Bright with translucent overlay | 4.912 | 1.424 | 1.335 | −73.66% |
| Basic | 2.572 | 0.589 | 0.602 | −79.02% |
| Bright moving control | 6.383 | 6.420 | 6.404 | −1.02% |

The background accounts for most of the gain. The placement change had
mixed incremental results. Moving frames were effectively unchanged.
All 445 frame comparisons including the opaque overlay matched in RGBA
and isFading. Gzip size increased by 1,768 bytes. WASM linear memory after
the comparison sequence rose from 17.44 to 20.56 MiB on Bright and from
17.50 to 21.75 MiB with the translucent overlay. This measures allocated
linear memory, not live heap or total browser memory.
