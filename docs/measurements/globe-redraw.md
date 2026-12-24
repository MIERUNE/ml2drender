---
type: Measurement
title: "Globe fill redraw optimization"
status: stable
---

# Globe fill redraw optimization

Base: `main` (`16419e4`, after #126, #128, #132, #133).

## Changes

1. **Ring-outline scan for on-map pure-globe solid fills**: In `FillBucket::new`, when a pure-globe (`globeness >= 0.9999`), non-`clip_z0` polygon is on-map and `subdivide` leaves its `earcut` boundary intact, cache that integer-vertex boundary in `FillPolygon::outline`. In `draw_fill`, solid-color (`FillPaint::Color`) untranslated fills project only the ring vertices and scan the polygon with `PolygonScan::runs` instead of projecting interior subdivision vertices, re-running `bent()` on interior edges, and rasterizing each triangle.
2. **Skip redundant `bent()` checks on validated pure-globe fills and outlines**: For untranslated, non-`edge`, non-`clip_z0` pure-globe polygons, `FillBucket::new` already verified all vertices are finite and every edge passes `bent(..., 0.0)`, so `draw_fill` skips repeating `bent(..., BENT_MIN)` in both the triangle fallback and the solid outline pass.
3. **Single-camera bounded `EdgeCache` for horizon-crossing fills**: Cache `edge_triangles()` meshes on `FillBucket` keyed by `(polygon_index, tile_wrap, translate_world_bits)` and `Warp::screen_key()` (hashing `crs_key`, `bbox`, `turn`, `full_size`, `offset`). Changing `screen_key` clears the cache so pan/zoom/rotate cannot accumulate memory, and a 65,536-element cap bounds worst-case memory per bucket.

## Measurements (WASM SIMD)

Compared against `main` (`16419e4`) and pre-#128 (`2822ac1`) on macOS arm64, Node 26.13.0, using `scripts/bench.ts --filter globe --paired --thread-cpu --samples 15`:

| Case | `2822ac1` (ms) | `16419e4` (ms) | This change (ms) | vs `16419e4` | vs `2822ac1` | RGBA vs `16419e4` |
|---|---:|---:|---:|---:|---:|---|
| `globe world pole z-0.5` | 25.5 | 29.7 | 29.2 | −1.7% ≈ (9/15) | +14.4% 🔴 (0/15) | Identical |
| `globe world pole z-0.5 (reuse)` | 17.4 | 20.7 | 19.0 | **−8.7% 🚀 (15/15)** | +7.5% 🔴 (0/15) | Identical |
| `globe translucent fills z1` | 15.4 | 19.8 | 8.8 | **−55.5% 🚀 (15/15)** | **−43.2% 🚀 (15/15)** | Identical |
| `globe translucent fills z1 (reuse)` | 8.4 | 13.4 | 2.9 | **−78.2% 🚀 (15/15)** | **−65.1% 🚀 (15/15)** | Identical |
| Peak WASM memory (globe cases) | 4.2 MiB | 5.3 MiB | 5.1 MiB | **−3.6% 🟢** | +20.9% 🔴 | — |

## Verification

- `cargo fmt --check` and `cargo clippy --locked -p ml2drender --all-targets -- -D warnings`: passed.
- `cargo test --locked -p ml2drender --lib`: 238 passed, 0 failed, 2 ignored (including `globe_fill_redraw_and_edge_cache_match_fresh_renders` covering same-view redraws, bearing/margin/DPR/camera invalidation, and `fill-translate`).
- `ML2D_VERIFY_REUSE=1 target/release/ml2drender render-tests`: 1,155 pass / 15 fail / 696 skip, 11/11 projected snapshots pass, 1,181/1,181 renderer reuse checks pass.

## Redrawing a subdivided boundary

The ring-only projection above requires a boundary that survived subdivision intact. A smooth tile can also cache an outline on its first draw by scanning the subdivided triangles. That outline may reference new midpoints. Keep projecting the full mesh for it on subsequent draws.

On `a74b24c`, zooming from 1 through 4 at [0, 0] with OpenFreeMap Liberty in Globe mode (1062 × 420 CSS pixels, DPR 2) trapped at zoom 4. A diagnostic Wasm build reported vertex index 408 into a slice of length 397. The same trap occurred with atmospheric scattering disabled.

Run `cargo test --locked -p ml2drender --lib globe_fill_redraw_keeps_subdivided_outline_vertices` for an offline reproduction. It draws a single vector tile with a hole at zoom 4 twice. Before the fix the second draw indexed vertex 51 in a slice of length 38. With the fix the two nonempty frames match byte for byte.
