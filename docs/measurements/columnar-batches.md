# Columnar input to projected batches

The experiment measures the cost of importing an ordered snapshot. Enable
`batch-columns` in `ml2d-render` or `ml2d-wasm` to try it. The standard module
keeps its existing exports. The format is private to this experiment.

The host can pack columns without constructing GeoJSON objects. The renderer
borrows the input only for the duration of the call. It decodes coordinates
into one contiguous array of f64 pairs per page. Each row selects paths by
offset. A shared style VM tag table stores names once, keeps numbers and
strings in column order and reuses entries for null and both booleans.
Rows refer to the values through contiguous ranges of key/value index pairs.
This still copies text and coordinates and allocates a row per feature.

JSON edits replace only the affected rows. CPU, GPU and picking use the
same path accessors and style evaluator. One surviving row or displayed
snapshot keeps its entire page alive. Page size therefore trades import
overhead against how much storage sparse edits can pin.

## Replay

```sh
cargo test -p ml2d-render --lib --features batch-columns,gpu-prototype batch::tests
cargo rustc --locked -p ml2d-wasm --target wasm32-unknown-unknown --profile wasm --features batch-columns -- -C link-arg=--compress-relocations
node scripts/bench-cpu-batch.mjs target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm 100000 --columns
```

The script times the construction and import of 1,024-row pages, including
the final commit. `insideMs` counts calls to the renderer after copying input
to Wasm. `transferred` counts the input bytes including begin and commit.
Each run compares the images from JSON and columns, moves and recolors one
parcel, and checks both edited images against full replacements. Use
`--columns-first` to reverse the order. The Wasm memory figure is the size
of linear memory after redraw. It excludes JS heap, other requests and GPU
memory and cannot establish a safe limit for a Workers isolate.

Add `--queries` to keep the first frame's index through the edit. The
script times the initial lookup separately from the mean of 128 further
queries, then checks that the same lookup still returns the original hits.
Times include request encoding and copying the response out of Wasm.

## Shared pages

Compare the same column input before and after retaining pages. Both
builds enabled `batch-columns`. Run the current script against each Wasm,
alternating the order of the builds and which input runs first. Use
`--queries --thread-cpu` for the timing rows below. The latter measures
CPU time on Node's main thread. It avoids counting time waiting to be
scheduled on a busy machine. These are medians of four fresh Node 26.13.0
processes per build on macOS arm64, with 100,000 EPSG:6677 squares in a
512 × 512 view. The memory row without queries is a separate four-run replay.

| Measurement | Expanded rows | Shared pages |
| --- | ---: | ---: |
| Generate, encode, transfer and import | 77.9 ms | 47.5 ms |
| Inside import calls | 60.2 ms | 29.8 ms |
| First draw | 405.0 ms | 401.1 ms |
| First query, including index construction | 16.8 ms | 7.1 ms |
| Subsequent query | 14.8 µs | 10.5 µs |
| Apply one 226-byte edit | 0.45 ms | 0.41 ms |
| Redraw | 383.1 ms | 377.7 ms |
| Linear memory after redraw, queries off | 60.44 MiB | 31.06 MiB |
| Linear memory after redraw, old index retained across edit | 62.63 MiB | 33.31 MiB |

JSON used 58.94 MiB without queries and 60.63 MiB with queries in both
builds. All images matched the JSON and full replacement checks. The
memory reduction here is for five-vertex rings and one boolean property.
Wide string columns can cost more, and a sparse edit can retain a page
until its last row goes away. The small differences in drawing CPU time
do not establish a speedup. Wall-clock medians on this loaded host varied
even in the JSON control. For example, with queries the column redraw
took 1,313 vs 1,338 ms while the JSON redraw took 1,431 vs 1,261 ms.

## Initial importer (expanded rows)

On macOS arm64, six runs in fresh Node 26.13.0 processes alternated which input ran
first. Both used the same Wasm with the feature enabled. These are medians
for 100,000 EPSG:6677 squares in one 512 × 512 view.

| Measurement | JSON | Columns |
| --- | ---: | ---: |
| Input bytes | 18,296,731 | 9,808,135 |
| Generate, encode, transfer and import | 489.2 ms | 86.3 ms |
| Time inside import calls | 399.5 ms | 65.7 ms |
| First draw | 669.6 ms | 617.9 ms |
| Edit bytes | 226 | 226 |
| Apply one edit | 0.30 ms | 0.67 ms |
| Redraw | 542.0 ms | 625.1 ms |
| Wasm linear memory after redraw | 58.94 MiB | 60.44 MiB |

End-to-end import took 68–125 ms for columns and 398–533 ms for JSON.
The small edit used the same JSON path and took less than a millisecond
in both cases. Drawing times varied widely and the data do not establish
a rendering speedup. The column path used 1.5 MiB more linear memory.
In a separate replay, native Rust and Wasm read the same 1,025 squares
in two pages, with 1,024 rows in the first and one in the second. Every RGBA byte agreed before and after the edit.

## Page format

Start a snapshot with the existing JSON `begin` operation, including the
source ID and PROJJSON. For each page call `Renderer::append_batch_columns`
or `renderer_batch_columns(handle, pointer, length)`. The Wasm function
returns 1 on success and 0 with the usual error buffer on failure.
A failed page aborts the whole pending snapshot. The usual JSON `commit`
checks ID uniqueness across pages and returns the revision. Use that
revision for JSON edits. A stale edit needs a new snapshot.

All numbers use little-endian byte order. Fields have no alignment padding.
Counts and offsets are unsigned 32-bit integers. A string is a byte count
followed by UTF-8 bytes. Offsets start at zero, never decrease, and end at
the exact child count. Each offset array includes its final sentinel.

| Field, in order | Encoding |
| --- | --- |
| Magic and source | Four ASCII bytes `MLC1`, then the source ID as a string |
| Geometry | One byte, 1 for lines or 2 for polygons |
| Counts | Features N (1–4096), paths P, vertices V, property columns C |
| IDs | A value column of N safe integers or strings, all present |
| Feature offsets | N+1 offsets into paths |
| Path offsets | P+1 offsets into vertices |
| Coordinates | V pairs of finite f64 east and north values in the view CRS |
| Properties | C repetitions of a unique name string, N presence bytes, and a value column |

Each value column begins with a one-byte type. Type 1 contains N boolean
bytes (0 or 1). Type 2 contains N finite f64 numbers. Type 3 contains a
byte count, N+1 offsets and the UTF-8 bytes. Property presence bytes are
0 for absent, 1 for null and 2 for present. Absent and null slots still
occupy space in the column. Their payloads are ignored.

Each feature has one or more paths. Multiple paths form a MultiLineString
on a line page. A polygon starts with its closed outer ring, followed by
closed holes. Use separate pages to mix lines and polygons in draw order.
Points, multipolygons, nested attributes and a direct Arrow adapter remain
open. Other inputs can still use the existing JSON protocol within its supported scope.
