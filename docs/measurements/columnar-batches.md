---
type: Measurement
title: Columnar input for projected batches
status: draft
---

# Columnar input for projected batches

This measurement evaluates feeding contiguous columnar geometry and typed attribute columns directly into `ml2d-render` (Rust, standard Wasm, and the Node-API native addon) without JSON serialization or `serde_json::Value` trees, answering the columnar prototype item in [source abstraction](../issues/source-abstraction.md).

## Wire layout and contract

- **Rust API**: `Renderer::set_batch_columnar`, `Renderer::edit_batch_columnar`, and `Renderer::apply_batch_columnar` (`ColumnarBatch`, `ColumnarColumn`, `ColumnarGeomTypes`, `ColumnarGeometryKind`, `ColumnarIds`, `ColumnarValues`).
- **Bindings**: standard Wasm `renderer_batch_columnar(r, ptr, len)` and Node-API `Renderer::apply_batch_columnar(bytes: &[u8])` share the little-endian `MLCB` v1 binary protocol (snapshot, revisioned patch with upsert + remove IDs, detach, and streamed `begin` / `append` / `commit` / `abort`).
- **Geometry**: contiguous interleaved `[x, y]` `f64` coordinates in the view CRS, with monotonic `u32` `path_offsets`, optional `polygon_offsets` (for `MultiPolygon` / mixed batches), and optional `feature_offsets` (omitted when each feature has a single path or polygon).
- **Attributes**: typed `Bool` (1-bit packed), `Int64`, `Float64`, and UTF-8 `String` columns with separate optional `present` and `nulls` bitmaps, distinguishing absent property keys (`["has", k] == false`) from explicit JSON nulls (`["has", k] == true, ["get", k] == null`). All columns of a batch (or patch) pack into one shared `TagTable`, avoiding per-feature property map allocations.
- **Validation**: lengths, monotonic offsets, coordinate finiteness, ring closure, safe integer / UTF-8 IDs, unique column names, and base revision checks run atomically before any renderer state changes. A stale base revision fails without mutating the displayed batch so the host can resynchronize with a snapshot.

## Replay

Build standard Wasm and the native addon, then run the cross-host benchmark and unit tests:

```sh
pnpm build:wasm
pnpm build:native
cargo test --locked -p ml2d-render --lib -- batch::
cargo test --locked -p ml2d-render --features gpu-prototype --lib -- batch::
node scripts/bench-columnar-batch.mjs packages/ml2drender/wasm/ml2drender_wasm.wasm 10000 40000 100000
```

## Results

Measured on 2027-01-03 on Apple silicon (Node.js v26.13.0) against base `8ecdba2e6`, drawing 10,000, 40,000, and 100,000 EPSG:6677 polygons with two attribute columns (`edited: bool`, `note: string` exercising missing vs explicit `null` vs string values) interleaved between tiled GeoJSON background and top line layers in a 512 × 512 view.

### Import, single-feature patch, and Wasm linear memory

| Polygons | Path | Bytes copied | Import / pack (ms) | 1-feature patch | Patch / resync (ms) | Peak Wasm linear (MiB) |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 10,000 | Wasm JSON (1,024-row pages) | 1,862,943 B | 46.84 | 241 B | 0.639 / — | 8.75 |
| 10,000 | Wasm Columnar (`MLCB`, single) | 966,980 B | 7.45 (+1.61 pack) | 179 B | 3.507 / 4.78 | 7.94 (11.81 resync) |
| 10,000 | Wasm Columnar (`MLCB`, 4,096-row streamed) | 967,136 B | 5.94 | 179 B | — | 6.56 |
| 10,000 | Native Node-API (`MLCB`) | 966,980 B | 3.48 | 179 B | 0.022 / — | — |
| 40,000 | Wasm JSON (1,024-row pages) | 7,474,233 B | 151.33 | 242 B | 0.072 / — | 26.31 |
| 40,000 | Wasm Columnar (`MLCB`, single) | 3,858,230 B | 13.54 (+6.64 pack) | 179 B | 0.189 / 18.10 | 22.63 (38.19 resync) |
| 40,000 | Wasm Columnar (`MLCB`, 4,096-row streamed) | 3,858,841 B | 23.48 | 179 B | — | 17.94 |
| 40,000 | Native Node-API (`MLCB`) | 3,858,230 B | 9.10 | 179 B | 0.021 / — | — |
| 100,000 | Wasm JSON (1,024-row pages) | 18,696,727 B | 346.29 | 242 B | 0.073 / — | 59.94 |
| 100,000 | Wasm Columnar (`MLCB`, single) | 9,640,730 B | 28.44 (+4.03 pack) | 179 B | 0.152 / 66.79 | 54.19 (90.81 resync) |
| 100,000 | Wasm Columnar (`MLCB`, 4,096-row streamed) | 9,642,316 B | 70.51 | 179 B | — | 39.25 |
| 100,000 | Native Node-API (`MLCB`) | 9,640,730 B | 33.19 | 179 B | 0.034 / — | — |

Key observations:

- **Bytes copied into Wasm**: 48.4% reduction at 100,000 polygons (`18.70 MB` JSON → `9.64 MB` binary `MLCB`).
- **Import throughput**: ~10× faster end-to-end at 100,000 polygons (`346.29 ms` JSON → `32.47 ms` pack + Wasm import, `33.19 ms` native).
- **Peak linear memory**: sharing one `TagTable` per batch / page cut 100,000-polygon peak Wasm linear memory from `59.94 MiB` (JSON) to `54.19 MiB` (single snapshot) and `39.25 MiB` (4,096-row streamed pages, -34.5%). Resynchronizing a live 100,000-polygon batch via a single unstreamed snapshot temporarily holds both old and new rows plus the input buffer (`90.81 MiB`); streaming resync pages avoids that spike.
- **Single-feature patch vs replacement**: patching one feature by ID and base revision copies `179 B` (`0.152 ms` Wasm, `0.034 ms` native) vs `9.64 MB` (`66.79 ms`) for full replacement.

### Standard Wasm binary size

Measured with `--profile wasm` and `-C link-arg=--compress-relocations` (`scripts/check-standard-wasm.mjs`) on the same toolchain:

| Measure | Base (`8ecdba2e6`) | This PR | Delta |
| --- | ---: | ---: | ---: |
| Raw bytes | 5,504,139 | 5,529,926 | +25,787 B (+0.47%) |
| gzip bytes (Node `zlib` level 9) | 2,106,985 | 2,116,361 | +9,376 B (+0.44%) |
| `renderer_gpu_*` exports | 0 | 0 | 0 |

### Correctness and host differences

- Initial, patched, stale-rejected, resynchronized, and detached frames matched JSON and fresh renders byte-for-byte in RGBA across Wasm and Native, including interleaved tiled layers.
- Ordered `FeatureIndex` hits matched between Wasm JSON, Wasm Columnar, and Native Columnar for all batch features (including missing keys vs explicit `null` properties and exact CRS geometries).
- On the interleaved tiled `base-fill` GeoJSON layer, returned unprojected latitude differed by 1 ULP (`35.68267720876589` vs `35.68267720876588`) between Apple `libm` (Native) and Wasm `libm` (`atan(sinh(...))`), which is an existing cross-host math difference unrelated to columnar batches.

## Limits and follow-ups

- `decode_table` currently copies `f64`/`u32`/`i64` slices from the `MLCB` byte slice into temporary `Vec`s before materializing `Row`s; reading directly from `&[u8]` chunks can remove that temporary peak on unstreamed snapshots.
- Nested JSON object/array attribute columns and point/symbol geometries are not yet in `MLCB` v1 (point/symbol batches are tracked in #1030).
- `Row` still stores one `Vec<Vec<[f64; 2]>>` per feature; a future contiguous-slab `Batch` storage could avoid per-feature coordinate `Vec` allocations altogether.
