---
type: Measurement
title: Wasm function sizes and symbol sorting
status: stable
---

# Wasm function sizes and symbol sorting

The default SIMD Wasm build at `be3fda6` contains 3,469 function bodies. The largest single body is `Renderer::render_inner`. The easiest repetition to remove was in the smaller sorting functions generated for different symbol callbacks. The experiment at `c736525` keeps the original comparators and ties. It shares the ordering of bucket indices between drawing and picking and moves the other sorts outside the generic functions that select symbols and resolve source layers.

| Bytes | Before | Shared sorts | Change |
| --- | ---: | ---: | ---: |
| Wasm file | 5,458,242 | 5,396,891 | −61,351 |
| gzip −9 | 1,899,524 | 1,896,600 | −2,924 |
| Code section payload | 5,121,920 | 5,060,599 | −61,321 |
| Function bodies | 5,115,379 | 5,054,118 | −61,261 |
| Data section payload | 328,376 | 328,376 | 0 |
| Bodies named under `core::slice::sort` | 475,812 | 429,213 | −46,599 |

The last row is part of the function total. The remaining change includes inlining and code layout. All compressed sizes are whole files. Repeated machine code already compresses well.

## Largest function bodies before the change

| Linked function | Bytes |
| --- | ---: |
| `Renderer::render_inner` | 74,759 |
| `Renderer::apply_declarations` | 68,715 |
| `render::draw_fill` | 57,305 |
| `Renderer::update_dirty_symbols` | 49,656 |
| `Renderer::set_compiled_style` | 37,920 |
| `raster_layer::draw_direct_tiled` | 35,812 |
| `line::draw_feature` | 35,142 |
| `ml_style_vm::style::validation::check_with_cache` | 33,680 |
| `Renderer::provide_resource` | 32,441 |
| `i_overlay::Overlay::overlay` | 32,025 |

A body includes local declarations and inlined instructions. Its size excludes the length prefix and separately linked callees. The top ten total 457,455 bytes. Splitting a large source function need not reduce that total after LTO.

## Repeated implementations

| Quicksort specialization | Before | After | Bytes per body |
| --- | ---: | ---: | ---: |
| Symbol draw items | 6 | 1 | 2,535 |
| Bucket indices for drawing and picking | 3 | 1 | 5,520 |
| Stable sort of query hits by key | 2 | 1 | 3,174 |

Full and partial redraws supply different callbacks. Drawing sorts all bucket indices, while picking keeps only those with current query boxes. Both use the same screen order. Picking still sorts each bucket by rank before the optional stable sort by feature key.

Other large groups have distinct work to do. The three axis-aligned glyph routines total 11,912 bytes and the three rotated routines total 17,582 bytes. Their modes select fill, halo or both inside raster loops. Two large `LayerScan::batch_with_host` bodies in the VM occupy 29,060 and 28,177 bytes. They handle class representatives and ordinary row ranges in `MatcherScan::evaluate_many`. Neither group was changed. Body size alone gives no estimate of the speed cost of replacing specialization with a runtime branch.

## Reproduction

Use Rust 1.100.1 and Node 26.13.0. The measurements used macOS arm64. Run the commands in each checkout with separate target directories. Keep a copy of the scripts from this report when testing older revisions.

```sh
out=$(mktemp -d)
export CARGO_TARGET_DIR="$out/target"
cargo build --locked --profile wasm --target wasm32-unknown-unknown -p ml2drender-wasm
binary="$CARGO_TARGET_DIR/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm"
cp "$binary" "$out/plain.wasm"
cargo rustc --locked --profile wasm --target wasm32-unknown-unknown -p ml2drender-wasm -- -C link-arg=--keep-section=name
node docs/measurements/wasm-functions.mjs "$out/plain.wasm" "$binary" > "$out/functions.tsv"
gzip -9nc "$out/plain.wasm" | wc -c
head "$out/functions.tsv"
awk '/4core5slice4sort/ { n++; bytes += $1 } END { print n, bytes }' "$out/functions.tsv"
```

[wasm-functions.mjs](wasm-functions.mjs) compares every non-custom section byte for byte before associating function indices with names. Changing the whole profile to `strip = "none"` changed the function section in this experiment. Keeping just the linker's name section preserved all standard sections. Columns are body bytes, function index and raw symbol. Rust v0 symbols contain the length-prefixed identifiers used by the example above. All 3,469 and 3,439 defined functions respectively had names.

## Rendering and picking

[The paired replay](symbol-order.ts) renders 1,024 overlapping point labels and icons with five repeated keys on a 512 × 512 view. It uses a local sprite and glyph, changes the center and bearing, and compares RGBA bytes and the complete sequence of returned feature IDs on every frame. Timing covers session render only. Each process varies draw order within each pair and reverses it when the same camera repeats. The reverse runs also reverse module creation order.

| Node configuration | Warm-up pairs | Timed pairs per process | Median paired time change | Range of process results |
| --- | ---: | ---: | ---: | ---: |
| Default | 80 | 80 | +0.69% | −2.74% to +3.11% |
| Eager compilation without Liftoff | 40 | 80 | +0.12% | −2.11% to +4.25% |

All 2,240 pairs including warm-ups matched. Each result is the median of eight process-level medians of the per-frame percentage change. An earlier short run with only eight warm-ups showed +2.46% in 12 processes. In a control that used the same build twice, process medians spanned −10.78% to +6.14%. The longer runs above show a small positive median with variation in both directions. This experiment establishes a file size reduction. It cannot exclude a small slowdown or predict latency on a real map.

Set `before` and `after` to the two stripped files from the build procedure above. Run from the checkout with both measurement scripts.

```sh
for order in normal reverse reverse normal normal reverse reverse normal; do
  node --no-liftoff --no-wasm-lazy-compilation docs/measurements/symbol-order.ts "$before" "$after" "$order" 40 80
  node docs/measurements/symbol-order.ts "$before" "$after" "$order" 80 80
done
```
