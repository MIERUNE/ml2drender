---
type: Measurement
title: Building style evaluation on WebGPU pans
status: stable
---

# Building style evaluation on WebGPU pans

At `b42f80a6`, the renderer already kept meshes per tile but evaluated every visible building again to compare its height, colors and roof parameters with the previous frame. Reusing that evaluation removes a feature scan and a temporary vector from a warm pan.

## Paired frame times

The table gives median thread CPU milliseconds for 80 calls to `Core.gpuFrameAt` per build and case on Apple silicon with Node 26.13.0. It includes the command packet copy and, when enabled, preparation of the feature index. It excludes view changes, input loading, actual queries, the JavaScript executor, GPU submission and display.

| Scene | Feature index | b42f80a6 | Reuse |
| --- | --- | ---: | ---: |
| Berlin buildings | on | 1.250 | 0.538 |
| Berlin buildings | off | 0.733 | 0.045 |
| 10,000 rectangles | on | 4.748 | 2.114 |
| 10,000 rectangles | off | 2.704 | 0.032 |

At `4efbb88b`, the remaining cost in the dense case came mostly from preparing the feature index. Each frame still projected every building's extent and recorded visible buildings with the current camera.

## Reproduction

Build the baseline and the candidate in separate checkouts with the same options. Run this command in each checkout.

```sh
CARGO_PROFILE_WASM_LTO=off CARGO_PROFILE_WASM_CODEGEN_UNITS=16 cargo rustc --locked -p ml2drender-wasm --features gpu-prototype --target wasm32-unknown-unknown --profile wasm
```

With the Berlin tiles from `pnpm fixtures` available, run the [paired comparison](building-styles.mjs) from the candidate checkout. Its optional third argument is the path to another checkout's `fixtures/render/assets/tiles` directory.

```sh
wasm=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
node docs/measurements/building-styles.mjs "../base/$wasm" "$wasm"
```

The Berlin scene loads four z14 vector tiles and pans by two CSS pixels per step at z15 in a 1024 × 1024 view. The synthetic scene uses one z14 GeoJSON tile with per-feature heights and pans by 0.0004 degrees per step in a 1280 × 860 view. Each round trip takes ten steps east and ten west. The builds alternate order. Two warmup round trips precede four measured trips. The initial frame and first round trip must agree byte for byte, including the sampled feature IDs when queries are enabled.

## Reuse conditions and checks

The mesh key includes layer and tile, including overscaled zoom. The renderer checks bucket generations and edits, including a second bucket for rounded roofs, and compares lighting, gradient and ambient occlusion settings. A different zoom, bearing, feature state revision, global state or style forces reevaluation. Active paint transitions prevent reuse in either direction. Tiled output and expressions reading image availability, script support, pitch or camera distance also take the full evaluation path. When the new values match, the existing mesh can still be kept.

Run `cargo test --locked -p ml2drender --features gpu-prototype --lib gpu::tests` for edits, transitions, camera changes and comparisons against fresh renderers. The [browser pan test](../../examples/webgpu-prototype/tests/drag.test.ts) compares every pixel and 1,024 query points per frame with a fresh draw. All eight frames matched in Chrome 159 on Apple Metal with one and four samples. Only the initial frame uploaded a building mesh.

## Reusing the building index across frames

Each mesh with feature queries enabled now owns an immutable list of records in draw order. A bounding volume hierarchy (BVH) groups their 3D extents in tile coordinates, splitting the longer horizontal axis at the median down to at most eight records per leaf. A frame checks whether any building bounds overlap the viewport. It shares the records, hierarchy and surface for visible tiles, keeping its own camera. Queries project the boxes they visit and clip the surviving triangles. Equal-depth points prefer the earlier draw. Box hits use reverse draw order. Replacing a mesh leaves earlier frames intact.

The baseline below is `4efbb88b` with style reuse. Build both revisions as above and run the extended comparison script from the candidate checkout. Each frame with queries enabled also runs 72 point queries outside the frame timer. The script checks all returned IDs and reports median batch time per point, including JSON and JS overhead. Frame and point times are separate. The initial frame and first query are medians over 12 fresh renderers per build, with warmed Wasm modules.

| Scene with queries enabled | Pan CPU, ms | Initial frame, ms | First point, ms | Subsequent point, µs |
| --- | ---: | ---: | ---: | ---: |
| Berlin buildings | 0.565 → 0.092 | 15.81 → 14.19 | 0.040 → 0.044 | 9.38 → 10.18 |
| 10,000 rectangles | 2.258 → 0.069 | 43.76 → 45.41 | 0.054 → 0.048 | 6.41 → 5.16 |

Building the hierarchy during mesh creation costs work up front. In a separate trial, delaying that work until the first point query took 1.21 ms for the first query on 10,000 rectangles. The committed version builds it once with the mesh. The per-point results vary by scene, with a small increase for Berlin. With queries disabled, the pan medians were 0.054 → 0.052 ms in Berlin and 0.017 → 0.017 ms for the rectangles. No building index is allocated in that mode.

The extended replay matched both command bytes and sampled IDs. The browser pan test again matched all eight frames. The native tests `building_tree_preserves_depth_ties_box_order_and_detached_frames` and `north_up_building_bounds_match_all_eight_corners` cover ordering, filters, offscreen buildings returning to view, edits, detached frames and projection bounds.

## Memory retained by displayed frames

With queries enabled, the renderer keeps one set of building bounds and feature records per retained mesh. Each displayed frame adds its camera and references to the same buffers. With no outstanding frame, the renderer still owns the index, so the idle cost increases. With one or more displayed frames, sharing saved memory in both scenes.

The table reports live Rust heap requests in MiB (2²⁰ bytes) above a fresh Wasm instance. Each cell compares `main` at `32fec2b8` with `d0871867`, which includes style and index reuse on the same base. Two separate runs produced identical byte counts.

| Scene | Queries disabled | Enabled, no frame held | Latest frame | Latest two | Latest eight |
| --- | ---: | ---: | ---: | ---: | ---: |
| Berlin buildings | 3.47 → 3.35 | 3.47 → 3.86 | 4.27 → 3.86 | 5.06 → 3.87 | 9.81 → 3.87 |
| 10,000 rectangles | 13.52 → 12.95 | 13.52 → 14.99 | 18.53 → 14.99 | 23.54 → 14.99 | 53.61 → 15.00 |

To isolate the index change, the same replay also compared `4efbb88b` with `525780f8`. For the dense scene, one frame went from 19.78 to 16.25 MiB and eight went from 54.86 to 16.25 MiB. The corresponding Berlin values were 5.10 to 4.70 MiB and 10.65 to 4.71 MiB. Holding old frames across edits that replace meshes can keep multiple versions alive. This replay measures pans with unchanged features.

Each scene and query mode starts in a fresh Wasm instance. After warming positions 0 through 10, the script holds detached indexes for positions 0 through 7, then releases the oldest first. This keeps the last camera, resident tiles and handle table capacity fixed. The counts include the renderer, tiles, mesh buffers and live indexes. They exclude the command packet, allocator overhead, JavaScript objects, Wasm page capacity and GPU memory. They measure retained bytes, not transient peaks.

Use the repository's [counting allocator](../../scripts/source-heap.rs) in disposable source copies. Run from the renderer root with the same fixtures as above. For the index-only comparison, substitute the two earlier revisions in the loop and the Node arguments.

```sh
set -eu
out=$(mktemp -d)
for rev in 32fec2b8 d0871867; do
  mkdir "$out/$rev"
  git archive "$rev" .cargo/config.toml Cargo.toml Cargo.lock rust-toolchain.toml crates | tar -x -C "$out/$rev"
  cp scripts/source-heap.rs "$out/$rev/crates/wasm/src/counter.rs"
  (
    cd "$out/$rev"
    printf '\nmod counter;\n' >> crates/wasm/src/lib.rs
    CARGO_PROFILE_WASM_LTO=off CARGO_PROFILE_WASM_CODEGEN_UNITS=16 cargo build --locked -p ml2drender-wasm --target wasm32-unknown-unknown --features gpu-prototype --profile wasm
    cp target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm "$out/$rev.wasm"
  )
done
node docs/measurements/building-styles.mjs "$out/32fec2b8.wasm" "$out/d0871867.wasm"
```
