---
type: Measurement
title: Inline GeoJSON changes from submission through Wasm rendering
status: stable
---

# Inline GeoJSON changes from submission through Wasm rendering

On 2026-12-23 we compared the TypeScript session at ml2drender `744a626` and `6076609` with the same optimized Wasm module from `6076609` (ml-style-vm `0a9f5ff`). This isolates how the session chooses and sends edits. The test ran under Node 26.13.0 on macOS arm64.

| Moved points out of 10,000 | JSON bytes before → after | Submit ms before → after | Submit through render ms before → after |
| ---: | ---: | ---: | ---: |
| 1 | 954,873 → 191 | 14.68 → 2.29 | 15.38 → 3.03 |
| 1,000 | 956,865 → 95,339 | 14.93 → 4.99 | 15.59 → 5.76 |
| 2,500 | 959,856 → 240,799 | 16.04 → 8.79 | 16.70 → 9.57 |
| 5,000 | 964,840 → 964,840 | 17.93 → 18.83 | 18.60 → 19.52 |
| 10,000 | 974,809 → 974,809 | 27.27 → 28.47 | 27.92 → 29.10 |

The session scans the collection and uses a feature patch for up to `max(8, newCount / 4)` changed rows including removals. At 50% changes the row path gave inconsistent results across runs, so the session rebuilds the source for dense changes. Detecting this case still costs time. This threshold is a heuristic for this workload.

The fixture has one circle layer, unique integer IDs, an immutable snapshot with reused unchanged feature objects and a persistent cache. The first point starts at the center of a 128 × 128 view at z4. Each submission alternately moves the first N points by half a degree of longitude and moves them back. Timing starts immediately before `submit`, after constructing the input. It includes capture, serialization and backend updates. The last column includes `render` and excludes presentation, image comparison and any network I/O. Payload sizes are for the first move. All 300 measured frame pairs had identical RGBA bytes. These results describe a synthetic point layer. Mutable snapshots, other geometries, browser presentation, cold starts and the native addon may have different costs.

## Reproduction

Use separate checkouts of ml2drender for the two revisions. Build the candidate Wasm module with `cargo build --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm` and copy `target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm` to `packages/ml2drender/wasm/` in that checkout. For the baseline only the TypeScript sources are needed. From the ml2drender repository root, run the [probe](geojson-submit.mjs) twice in each order, alternating orders.

```sh
probe=docs/measurements/structural-edits/geojson-submit.mjs
for pair in 1 2; do
  node "$probe" /path/to/baseline /path/to/candidate
  node "$probe" /path/to/baseline /path/to/candidate reverse
done
```

Each line contains checkout, moved count, JSON bytes, submission milliseconds and submission through render milliseconds. Each process drops the first three frames and reports the median of the next 15 per condition. The table takes the median of the four process medians independently for each column.

## Comparing captures of 50,000 points

The [session capture probe](session-capture.mjs) compares the original null-prototype
records at `9d42bc9a` with records sharing a frozen empty prototype. Both avoid inherited
object keys. The latter lets V8 reuse object shapes across similar rows. On Node 26.13.0
(macOS arm64), two runs in opposite orders produced these median submission times.

| Workload | Original (ms) | Shared prototype (ms) |
| --- | ---: | ---: |
| Camera only, default capture | 14.01–14.05 | 8.53–9.08 |
| Camera only, stable source token | 0.003–0.004 | 0.003–0.004 |
| Replace one point, default capture | 14.09–14.50 | 8.94–9.15 |
| Replace one point, immutable inputs | 0.25–0.27 | 0.26–0.27 |

Run `node docs/measurements/structural-edits/session-capture.mjs /path/to/baseline . . /path/to/baseline`
from the candidate checkout after building Wasm. The probe uses one Wasm module, a single
base source, the default error policy and 25 samples after four warmups. It reports the
synchronous portion and the time through submission settlement. The table uses the latter.
Input construction and rendering are excluded. Both one-point cases share unchanged
feature objects. Mutable capture still walks all rows. Browser proxies, other JavaScript
engines and overlays validated separately may have different costs.
