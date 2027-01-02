---
type: Measurement
title: Tile cache accounting and memory during overlapping renders
status: stable
---

# Tile cache accounting and memory during overlapping renders

One request that stays open [no longer keeps the tiles of later draws](#one-stalled-request). Before that change, in the 15-source stress test, finishing that request after three later draws instead of eleven reduced peak Wasm memory from 97.1 to 70.4 MiB at `17cae3e7`. Both runs reloaded five URLs. The [open issue](../issues/tile-cache-budget.md) separates this effect from memory held by idle tiles.

## Cache estimates

The first two [probes](tile-cache-budget.rs) failed on [`676894f3`](https://github.com/MIERUNE/ml2drender/commit/676894f3cfa18db3def376bbd3e8323a4c2ade31) and passed with [#802 at `74f2c9f5`](https://github.com/MIERUNE/ml2drender/pull/802/commits/74f2c9f505b626807ba5b386b11ebd049ec4183e). [Main at `17cae3e7`](https://github.com/MIERUNE/ml2drender/commit/17cae3e7aa966c6157b215598f1191dba7765892) reproduced the fixed numbers. These are [`Source::cached_bytes`](../../crates/core/src/source.rs) estimates on arm64 macOS with default features.

| State | `676894f3` | #802 and `17cae3e7` |
| --- | ---: | ---: |
| Two GeoJSON tiles before eviction | 0 B | 180,336 B |
| After eviction with a 90,112 B budget | 0 B, both kept | 90,168 B, current tile kept |
| MVT parent alone | 98,304 B | 98,364 B |
| Child slices available, layer unread | 98,304 B | 98,652 B |
| After reading the child's point layer | 98,304 B | 188,768 B |

**GeoJSON.** Render 1,024 points in each of `3/1/3` and `3/6/3` with tickets 1 and 2. The small test budget equals the capacity in bytes of one tile's feature vector. Only the first tile is eligible for eviction. The remaining 56 B above budget belong to the protected tile. Rendering the first tile again must reproduce its RGBA.

**MVT.** Load parent `1/0/0` and read `dots` from child `2/1/1`. The new feature vector alone needs 90,112 B. Evicting the child must leave the parent in the cache and credit exactly the decrease in the total.

## Active views, edits and shared layers

Two more probes passed at `17cae3e7`.

- **Active views.** Hold the oldest ticket at 1 while drawing 12 GeoJSON tiles with 1,024 points each. Even a zero-byte budget keeps all 12 tiles (2,073,248 B). On the first draw with the oldest ticket advanced, the per-source limit leaves eight tiles (1,442,240 B). Applying a zero-byte budget again keeps only the active tile (180,280 B).
- **Edits and queries.** Move a point, evict its tile and draw it again while holding the original feature index. The new RGBA and ordered hits match a fresh renderer. The original index still returns the old hit. In the overzoom probe, evicting one child releases its two point buffers together. The sibling and parent keep exactly their own charge, a second eviction credits zero and the unread layer stays lazy.

## Peak Wasm memory on a Tokyo pan

The [pan replay](tile-cache-pan.mjs) compares [`05de1ce7`](https://github.com/MIERUNE/ml2drender/commit/05de1ce7de2c9d05f1a85e3a751d936fc5f6f4d1), immediately before #802, with `17cae3e7`. Several other changes landed between them. The native probes above isolate the accounting change.

The input is the fill, line and circle subset of OpenFreeMap Liberty without patterns, from the [same recordings as the zoom replay](zoom-response.md#conditions-and-limits). Take one z15 child at the top left of each of 12 z14 parents in Tokyo (x = 14551–14554, y = 6450–6452). Draw 512 × 512 tiles across each row, alternating direction, then retrace the path. The stress test repeats the layers across 15 independent source caches with identical URLs. The host serves each URL from memory.

Hold the first response until 0, 3, 7 or 11 subsequent draws have finished. Zero gives serial execution. In the other cases at most two draws are in flight at once. Only the lifetime of the oldest ticket changes. Every RGBA buffer matched the corresponding fresh draw with the first binary.

| Sources | Later draws before release | Peak MiB, `05de1ce7` | Peak MiB, `17cae3e7` | Reloads, before → after | p95 ms, `05de1ce7` | p95 ms, `17cae3e7` |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0 | 9.50 | 9.25 | 4 → 4 | 3.21 (3.09–4.11) | 3.26 (3.16–3.57) |
| 1 | 3 | 9.69 | 9.44 | 4 → 4 | 3.18 (3.15–3.32) | 3.29 (3.21–3.32) |
| 1 | 7 | 8.38 | 9.69 | 4 → 4 | 3.12 (3.11–3.37) | 3.28 (3.26–3.60) |
| 1 | 11 | 9.75 | 10.50 | 4 → 4 | 3.26 (3.16–3.52) | 3.29 (3.23–3.40) |
| 15 | 0 | 75.13 | 69.88 | 4 → 5 | 39.59 (37.58–40.95) | 41.90 (38.91–42.74) |
| 15 | 3 | 73.75 | 70.38 | 4 → 5 | 38.96 (38.01–40.65) | 41.98 (39.24–42.39) |
| 15 | 7 | 73.75 | 72.44 | 4 → 5 | 40.51 (37.94–44.83) | 41.50 (38.65–43.97) |
| 15 | 11 | 97.13 | 97.13 | 4 → 5 | 40.37 (38.06–40.99) | 42.23 (38.82–43.68) |

The same peaks and reload counts recurred in all five runs per case, reversing case order every other run. A reload counts a parent URL requested again on the way back. Times are the median and range of the per-run p95 of 23 `MapRenderer.renderTile` calls. The first call is excluded in every case because its delay is artificial. A real request can make both the waiting call and each reload more expensive.

The peak is the final Wasm linear memory size in 64 KiB pages. This memory can be reused but does not shrink. It includes allocations outside the 48 MiB tile budget. It cannot tell how many bytes are still live or how much JS, GPU or process memory was used. With 15 sources and 11 later draws at `17cae3e7`, the instance had already grown to 90.5 MiB before the first response arrived. It reached 96.8 MiB as the first draw finished and 97.1 MiB on the way back. Reducing the allowance for evictable tiles would leave the protected entries in place.

## One stalled request

The [replay](tile-cache-stalled-request.mjs) draws 161 different z14 tiles on one renderer with a cache, each from one of four dense vector tiles of the render fixtures, with 14 fill and line layers. It runs once in sequence and once with the first request open until the other 160 draws finish. The table compares [`4e937a96`](https://github.com/MIERUNE/ml2drender/commit/4e937a96) with the change that reports ended draws to the core, on arm64 macOS with Node 26.13.0 and Wasm built without LTO.

| Linear memory, MiB | After 10 draws | After 40 | After 160 | ms per tile |
| --- | ---: | ---: | ---: | ---: |
| In sequence, before | 10.0 | 12.0 | 12.7 | 4.8–4.9 |
| In sequence, after | 9.9 | 11.9 | 12.7 | 4.8–5.0 |
| First request open, before | 10.2 | 30.1 | 108.7 | 4.7–4.9 |
| First request open, after | 9.6 | 12.5 | 12.5 | 4.6–4.8 |

Both builds requested each tile once, and every image of the stalled run equals the one drawn in sequence. Three runs of each gave the same memory.

## GeoJSON source indexing

The [cluster replay from #811](https://github.com/MIERUNE/ml2drender/blob/17cae3e7aa966c6157b215598f1191dba7765892/docs/measurements/geojson-cluster-memory.mjs) uses fresh instances with a 256 MiB limit and samples linear memory just after loading and indexing each source, before drawing. This cost is separate from the derived tiles above. [`8cedbaa2`](https://github.com/MIERUNE/ml2drender/commit/8cedbaa215aaa1ed9a5d7622f0628a7b5f2900e5) already includes #807. The later build also includes #811.

| Input | Points | MiB, `8cedbaa2` | MiB, `17cae3e7` |
| --- | ---: | ---: | ---: |
| Grid | 10,000 | 6.63 | 6.56 |
| Worldwide | 10,000 | 9.88 | 7.38 |
| Dense | 50,000 | 24.00 | 22.06 |
| Coincident | 50,000 | 22.56 | 20.19 |
| Property reductions | 10,000 | 11.19 | 8.25 |
| Worldwide | 100,000 | 91.50 | 56.06 |
| Worldwide | 150,000 | 155.94 | 91.25 |

Pixels, source query output and the sampled cluster children, paginated leaves and expansion zooms matched across the two builds at zooms 0, 4, 9, 15 and 18. These checks do not measure first-frame latency or guarantee that a host with 128 MiB can render the largest case.

## Reproduce

### Native probes

Run from the repository root with the target revision available locally. Each build appends [the probes](tile-cache-budget.rs) to a temporary copy of `source.rs` for access to private state.

```sh
snapshot=$(mktemp -d)
git archive 17cae3e7 Cargo.toml Cargo.lock rust-toolchain.toml .cargo/config.toml crates | tar -x -C "$snapshot"
cat docs/measurements/tile-cache-budget.rs >> "$snapshot/crates/core/src/source.rs"
(cd "$snapshot" && cargo test --locked -p ml2drender --lib tile_budget_probe -- --nocapture --test-threads=1)
```

### Stalled request

Run `pnpm fixtures` and `pnpm build:wasm`, then `node docs/measurements/tile-cache-stalled-request.mjs`.

### Wasm replays

Use Node 26.13.0, the Wasm target and the [recorded resources](zoom-response.md#reproduce), including Liberty, its TileJSON and the 12 Tokyo parents above. The files are keyed by the first 24 hex digits of the SHA-256 of the URL with a matching `.json` metadata file. The pan replay only reads local files. Use the uninstrumented module from each build.

```sh
recorded="$PWD/target/map-experience"
builds=$(mktemp -d)
for rev in 05de1ce7 8cedbaa2 17cae3e7
do
  mkdir "$builds/$rev"
  git archive "$rev" | tar -x -C "$builds/$rev"
  (cd "$builds/$rev" && pnpm build:wasm)
done
cp docs/measurements/tile-cache-pan.mjs "$builds/17cae3e7/docs/measurements/"
cd "$builds/17cae3e7"
pnpm install --frozen-lockfile
wasm=packages/ml2drender/wasm/ml2drender_wasm.wasm
for copies in 1 15
do
  node --no-liftoff --no-wasm-lazy-compilation docs/measurements/tile-cache-pan.mjs \
    "$recorded" "../05de1ce7/$wasm" "$wasm" --copies "$copies" --hold 0,3,7,11 --runs 5
done
node docs/measurements/geojson-cluster-memory.mjs "../8cedbaa2/$wasm" "$wasm"
```
