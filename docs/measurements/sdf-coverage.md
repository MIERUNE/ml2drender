---
type: Measurement
title: "Skipping transparent SDF fragments"
status: stable
---

# Skipping transparent SDF fragments

Compared with 2e3bf42 on arm64 macOS, Rust 1.100.1 and Node 26.13.0. Each cell gives median milliseconds per warm frame before and after, then the median of paired time changes. These label-only scenes isolate drawing after glyph loading. They do not predict whole-map speedups.

| Scene | Native | WASM SIMD |
| --- | --- | --- |
| Latin | 1.343 → 1.070 (−20.0%) | 1.057 → 1.026 (−2.7%) |
| Japanese | 1.057 → 0.878 (−17.4%) | 0.895 → 0.813 (−6.0%) |
| 1 px halo | 1.338 → 1.183 (−11.3%) | 1.310 → 1.288 (−4.8%) |
| 2 px halo | 2.405 → 2.241 (−7.2%) | 1.824 → 1.770 (−3.1%) |
| Rotated | 2.826 → 2.163 (−23.9%) | 1.823 → 1.604 (−12.4%) |
| Small | 0.397 → 0.362 (−8.1%) | 0.490 → 0.474 (+0.3%) |

The small WASM case was faster in 50 of 101 pairs. Its result is inconclusive. The WASM module grew by 350 bytes with gzip -6 -n.

## Reproduction

Build native with --release and ml2drender-wasm with --profile wasm --target wasm32-unknown-unknown. Use the repository NotoCJK glyph fixtures. At zoom 5, center [0,0], 512 × 512 and pixel ratio 1, place 96 GeoJSON points at [(column − 3.5) × 1.4, (row − 5.5) × 0.85] in row-major order with eight columns. Cycle through these labels per point.

- Latin — Park, MapLibre, West, Central, Town Hall
- Japanese — 東京, 新宿, 渋谷, 千代田, 世田谷, 中央, 品川, 池袋, 銀座, 浅草
- 1 px halo — 東京, City Hall, West, 銀座
- 2 px halo — 新宿, Park, City Hall, Tokyo
- Rotated and small — Tokyo, 品川, City Hall, Park

Use a single symbol layer with text-allow-overlap enabled, color #111222 over #789abc, size 16, halo color #eee and blur equal to width / 4. Use no halo unless specified. Rotate the 22 px scene 33 degrees with a 1 px halo and set the small scene to 9 px without rotation.

Reuse one Renderer per version and scene in separate native processes and two MapRenderer instances in one Node process with resources cached. Render once to verify identical RGBA within each platform. Alternate the order of the two versions each pair, timing five render() or renderView() calls per version. Discard the first 11 pairs and retain 101.
