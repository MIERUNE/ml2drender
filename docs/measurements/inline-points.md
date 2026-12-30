# Loading large inline GeoJSON point collections

The [inline reader](../../crates/core/src/geojson/inline.rs) parses each point into the row layout used by the renderer. It defers projection and ID selection until it knows the source options. This avoids holding a JSON tree for every feature alongside the projected rows. Style validation still checks the declaration, with an empty collection in place of the rows. The reader checks each feature and geometry.

The reader tries styles of at least 64 KiB containing a literal `"FeatureCollection"`. It handles unfiltered inline collections of two-coordinate Points. A source filter, a third ordinate, null geometry, another geometry or an invalid row sends the whole style through the general parser. A late fallback can read a long prefix twice. Downloaded sources and replacement edits keep their existing paths.

## Results

Apple Silicon, Node 26.13.0, Rust 1.100.1. Four pairs per size, each sample in a new process. The baseline was `cac51246`. The first binary alternated between pairs. All eight pairs improved.

| Points | Input bytes | Constructor CPU before → after | Wasm linear memory before → after |
| ---: | ---: | ---: | ---: |
| 50,000 | 4,832,317 | 122 → 59 ms | 69.56 → 15.31 MiB |
| 500,000 | 48,718,618 | 3,322 → 405 ms | 663.69 → 126.69 MiB |

The [benchmark](inline-points.mjs) uses integer IDs, empty properties, one circle layer and 401 points in a fixed 512 × 512 view. Times are medians of user plus system CPU on the calling thread around `renderer_new_checked`, with the input already in Wasm. The 500,000-point samples ranged from 3,312 to 3,435 ms before and 398 to 415 ms after. These timings exclude JS serialization, copying, compilation of the Wasm module and drawing.

Memory is the size of linear memory after the first render, including allocator slack and freed buffers. Both binaries were allowed 2 GiB. A separate run with 500,000 points also rendered with the new reader at the default 128 MiB limit. The remaining 1.31 MiB leaves little room for extra properties, more visible points or a different input distribution. The first point reader (`1291662a`) grew the Wasm binary from 5,334,294 to 5,356,441 bytes (+0.42%).

## One editable pin in a separate source

A second source can contain a standalone Feature or bare geometry. The reader leaves it intact and continues to stream the point collection. If that other object has a foreign `features` array, the reader falls back to preserve the original object.

With 500,000 points and a separate red pin, the first reader fell back for the entire style. Four more alternating pairs compared that version (`1291662a`) with the fix. Median constructor CPU fell from 2,390 to 388 ms. Linear memory fell from 663.56 to 126.69 MiB. All pairs improved. The benchmark checks the pin's center pixel. The fixed build also rendered this input with a 128 MiB limit and its binary was 5,356,440 bytes.

## Reproduction

Build each revision with the same toolchain and keep the resulting binaries as `before.wasm` and `after.wasm`. The benchmark needs Node with `process.threadCpuUsage()` and TypeScript support.

```sh
cargo rustc --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm -- -C link-arg=--compress-relocations
# The binary is target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm.
for n in 50000 500000; do
  for v in before after after before before after after before; do
    node docs/measurements/inline-points.mjs "$v.wasm" "$n"
  done
done
node docs/measurements/inline-points.mjs after.wasm 500000 128

# Save the first reader from 1291662a as reader.wasm for this comparison.
for v in reader after after reader reader after after reader; do
  node docs/measurements/inline-points.mjs "$v.wasm" 500000 2048 pin
done
node docs/measurements/inline-points.mjs after.wasm 500000 128 pin
```
