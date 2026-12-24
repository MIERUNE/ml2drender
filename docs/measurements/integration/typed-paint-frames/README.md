---
type: Measurement
title: "Typed paint in rendered line frames"
status: stable
---

# Typed paint in rendered line frames

On 2026-12-23, we compared three ways to deliver line paint to the ml2drender CPU renderer. Every paint value and final pixel matched within each engine and layout. Using direct columns saved at most 1.06% of the median paired time for this 21-frame path. Most of that small difference was also present when columns were filled through `Value`.

Keep the [paint column prototype](https://github.com/MIERUNE/ml-style-vm/blob/833b0280710a728a5d7ed1e4e47be3052ca1dd3f/docs/render/integration/composite-endpoints.md#direct-vm-output) behind `internal-testing`. The larger gains measured for packing two zoom endpoints on Americana do not predict the frame cost here. Chicago uses one zoom per draw, a single road layer and f64 arithmetic.

## Results

Times are medians in milliseconds for **all 21 frames** across 120 timed triplets. Each percentage is the median of the 120 within-triplet changes `100 × (candidate / reference − 1)`. Negative means faster. The final column isolates the effect of writing directly when both paths use columns.

| Engine and line geometry | Scan (ms) | Values (ms) | Direct (ms) | Values vs scan | Direct vs scan | Direct vs values |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Native, raw | 10.505 | 10.509 | 10.497 | −0.04% | −0.08% | +0.06% |
| Native, tessellated | 20.882 | 20.741 | 20.715 | −0.59% | −0.81% | −0.03% |
| Wasm SIMD, raw | 12.870 | 12.749 | 12.719 | −0.90% | −1.06% | −0.13% |
| Wasm SIMD, tessellated | 26.454 | 26.255 | 26.192 | −0.67% | −0.85% | −0.16% |

| Engine and line geometry | Direct vs scan, middle 50% | Direct faster than scan | Direct vs values, middle 50% |
| --- | ---: | ---: | ---: |
| Native, raw | −0.75% to +0.57% | 69/120 | −0.75% to +0.61% |
| Native, tessellated | −1.82% to +0.05% | 89/120 | −1.31% to +0.78% |
| Wasm SIMD, raw | −2.12% to +0.02% | 89/120 | −0.96% to +0.76% |
| Wasm SIMD, tessellated | −1.70% to −0.11% | 92/120 | −1.09% to +0.73% |

The middle 50% uses inclusive quartiles of paired changes. Rounds in the same process share runtime state. The direct vs values interval crosses zero in all four cases. The small differences give little reason to prefer a new public API for this workload.

## What runs

The [local renderer patch](renderer.patch) installs a [probe](paint_probe.rs) in both line loops. Each mode consumes the actual ordered geometry rows selected by the renderer after filtering. A new renderer starts each path. All three modes share one binary per target.

- **Scan** consumes each `PropertyScan` row immediately.
- **Values** uses `PaintScan<1>` in `PaintMode::Values` to convert evaluated values into caller-owned f64 columns before drawing.
- **Direct** uses the same columns with `PaintMode::Direct`, allowing the VM to bypass intermediate values when supported.

Each column path writes opacity, width, gap, offset, blur and four premultiplied RGBA channels. It then reads them to build line paint, multiplying color by opacity before conversion to f32. The vectors are resized per tile and reused within one layer draw. The 10,669 rows represent 768,168 bytes of logical column writes per path and the same amount of logical input to drawing. This count excludes initialization, allocation, cache traffic and internal copies.

The [driver](paint_frame.rs) draws a background and Chicago roads on 512 × 512 RGBA frames. Four properties vary by feature. Gap and offset take defaults. Miter limits of 2 and 5 exercise raw and tessellated lines respectively. Compare modes within a layout. The driver checks that only the intended geometry path ran. The view starts at the center of 13/2099/3044 with five stationary frames, then moves east by a quarter tile eight times and zooms from 13 to 15 in eight quarter steps. The source has a maximum zoom of 13. Three tile requests use local MVT data.

An untimed pass compares the feature indices in draw order, geometry path, all nine f64 bit patterns and all RGBA bytes against Scan within each engine and layout. Each mode must issue the same number of requests. The clock starts after file reads and renderer construction and covers view changes, tile requests and delivery, decoding, evaluation, geometry, drawing and the final RGBA output. Timed runs omit trace capture and pixel comparison. This is a single-threaded CPU replay with no network, worker transfer, GPU upload, feature state or transitions.

## Reproduction

The eight CSVs alongside this report contain 30 measured triplets per layout in each of four fresh processes per engine. Each process first checks correctness and warms up with six triplets per layout. All six orders of the three modes occur equally often. The first engine alternates between runs. To check the recorded data with Python 3.9+ from the ml2drender repository root, run the following command.

```sh
python3 docs/measurements/integration/typed-paint-frames/summarize.py
```

To rerun the benchmark, use a local ml2drender checkout containing `1387a0c` and a VM checkout containing `fc0a758`. The [runner](run.sh) extracts only the required files in a fresh temporary directory. It applies the patch there and prints the output directory. Use cached Cargo dependencies, Rust 1.100.1 with the `wasm32-wasip1` target and Node 26.13.0. The measured host ran macOS 26.3 on arm64. Both builds use the Cargo release profile. The [Node WASI runner](replay.mjs) uses SIMD128 with eager optimizing compilation. This test covers the Wasm CPU renderer outside the browser.

Use the Chicago directory from `@mapbox/mvt-fixtures` 4.0.0, containing `13-X-Y.mvt` for X from 2098 through 2102 and Y from 3042 through 3047. The renderer's `scripts/fetch-real-world.py` prepares this fixture in `fixtures/render/real-world/chicago`. With the checkout and fixture available, the replay runs offline.

```sh
VM=/path/to/ml-style-vm
sh docs/measurements/integration/typed-paint-frames/run.sh "$VM" \
    "$PWD/fixtures/render/real-world/chicago"
```
