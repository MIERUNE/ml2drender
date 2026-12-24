---
type: Measurement
title: "Translucent raster shading and RGBA output"
status: stable
---

# Translucent raster shading and RGBA output

Compare 305ae43 with this change on macOS arm64, Rust 1.100.1 and Node 26.13.0. Use the Pages configuration for both modules.

```sh
cargo build --locked -p ml2drender-wasm --no-default-features --target wasm32-unknown-unknown --profile wasm
gzip -nc target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm | wc -c
```

Serve one PNG from memory for every tile of a raster source with tileSize 512 and maxzoom 2. Use fixtures/render/assets/image/0.png for the fixture column. For the other column use a 512px PNG generated with toPng on a background-only view with color rgba(102,26,17,0.5).

Use one raster layer and infinite cache TTL. Render four 512px square views per sample with center [32+j,12], zoom 2+0.1j and bearing 11j for j from 0 to 3. Sum process.threadCpuUsage deltas around renderView. Compare each RGBA output outside the timer. Alternate build order, discard four warmup pairs and measure 24 pairs. Each cell gives the median paired CPU time change and number of faster pairs.

| Layer paint | Fixture | Translucent PNG |
| --- | ---: | ---: |
| Default | -0.58% (14) | -23.32% (24) |
| Opacity 0.5 | -13.26% (24) | -23.00% (24) |
| Opacity 0.55 | +0.65% (10) | -10.48% (24) |
| Opacity 0.7 | -13.24% (24) | -10.48% (23) |
| Opacity 0.9 | -12.80% (24) | -23.12% (24) |
| Hue 27, saturation 0.3, contrast -0.2 | -1.24% (14) | -15.21% (24) |

All RGBA comparisons matched. The fixed-point conversion falls back to floating point for alpha 140, which limits gains at opacity 0.55 on opaque inputs. Small changes with few wins are inconclusive. The gzip size increased from 1,217,857 to 1,218,786 bytes. These measurements cover warm synthetic raster views and exclude startup and network time.
