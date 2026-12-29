---
type: Measurement
title: Replaying renderer checks across VM revisions
status: stable
---

# Replaying renderer checks across VM revisions

These historical checks compare two VM builds with the renderer fixed within each experiment. Use separate disposable trees for modified dependencies. Start each section at the ml2drender repository root. Set `VM` to the absolute path of a local ml-style-vm Git checkout containing [the shared inputs at `23f7aa0`](https://github.com/MIERUNE/ml-style-vm/blob/23f7aa03acf6f1276b433987ba7e1b6476eb2f09/docs/measurements/README.md) and the earlier commits. The scripts read those commits directly. The asset caches and historical Cargo dependencies must already be available locally.

```sh
RENDERER="$PWD"
D="$RENDERER/docs/measurements/integration/vm-replays"
```

## Chicago line frames

Use Python 3.9 or later to summarize the eight recorded CSV files. The [Chicago replay](../typed-paint-frames/README.md#reproduction) describes the renderer checkout and fixtures for collecting new native and Wasm SIMD timings.

```sh
python3 docs/measurements/integration/typed-paint-frames/summarize.py
```

## First Wasm view

We used [ml2drender at ae84d28](https://github.com/MIERUNE/ml2drender/tree/ae84d28) and changed only the local VM dependency. Each time includes a fresh `MapRenderer.init` and a 512 × 512 `renderView` with a precompiled Wasm module and a local resource cache. It measures Node main-thread CPU time on macOS arm64 with Rust 1.100.1 and Node 26.13.0. Network latency, module compilation and subsequent views are outside the timing.

| Style | City | Zoom | Baseline ms | Borrowed ms | Change |
| --- | --- | ---: | ---: | ---: | ---: |
| Americana | Tokyo | 14.125 | 47.36 | 41.56 | −12.23% |
| Americana | Tokyo | 16.125 | 45.26 | 38.93 | −13.98% |
| Americana | Berlin | 14.125 | 42.77 | 36.62 | −14.36% |
| Americana | Berlin | 16.125 | 43.32 | 37.53 | −13.36% |
| Liberty | Tokyo | 14.125 | 12.71 | 12.42 | −2.35% |
| Liberty | Tokyo | 16.125 | 9.20 | 8.90 | −3.28% |
| Liberty | Berlin | 14.125 | 8.40 | 8.11 | −3.42% |
| Liberty | Berlin | 16.125 | 7.64 | 7.43 | −2.77% |

Each entry is the median of six process medians. We alternated the argument order across processes and the build order within each process. Each process discarded two warmups and measured ten rounds per case. Every case improved in all six processes. Changes in the time to hide the background alone were mixed, ranging from −2.59% to +4.21%.

The snapshot supplied 283 of 284 resources for both builds. The driver returned null for the missing response. All 1,152 pairs of RGBA buffers matched, including warmups, both on the first draw and after hiding the background. The renderer grew from 4,911,653 to 4,911,860 bytes raw and went from 1,740,642 to 1,740,630 bytes with `gzip -9 -n`.

Use separate disposable VM checkouts of `f201ff7`. Apply the changes to `Cargo.toml`, `Cargo.lock` and `src/style/edits.rs` from `5d89139` to the second checkout. Set `SNAPSHOT` to a local directory containing `styles/americana.json`, `styles/liberty.json` and `cache/`. The styles match [the recorded checksums](https://github.com/MIERUNE/ml-style-vm/blob/23f7aa03acf6f1276b433987ba7e1b6476eb2f09/benches/styles.sha256). The cached responses are named by URL with each slash replaced by `%2F` and are not bundled with this record.

Build ml2drender twice with `ml2drender-style` in `crates/core/Cargo.toml` pointing to each VM checkout via a path dependency. Run `cargo build -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm` at each renderer root. Set `BASE` and `CHANGED` to the two `target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm` paths and `RENDER` to the renderer checkout with its JS dependencies installed. The [first-view driver](first-view.mjs) checks both images on every round.

```sh
for pair in 1 2 3; do
  node "$D/first-view.mjs" "$RENDER" "$SNAPSHOT" "$BASE" "$CHANGED"
  node "$D/first-view.mjs" "$RENDER" "$SNAPSHOT" "$CHANGED" "$BASE"
done
```

## Regression checks

With ml2drender `1df56b8` held fixed, ml-style-vm `203d2a9` and `c770887` matched on **1,851 case statuses** and **1,107 RGBA hashes**. The 744 skipped cases had no images. The same nine cases exceeded the reference pixel tolerance in both builds and their rendered images had matching hashes.

| Suite | Pass | Fail | Skip | Statuses compared | Hashes compared |
| --- | ---: | ---: | ---: | ---: | ---: |
| MapLibre GL JS | 1,087 | 9 | 744 | 1,840 | 1,096 |
| ml2drender projected views | 11 | 0 | 0 | 11 | 11 |
| Total | 1,098 | 9 | 744 | 1,851 | 1,107 |

Run the native CLI once per VM revision in separate ml2drender checkouts with separate build directories. Name the checkouts `before` and `after`. Set the workspace dependency `ml2drender-style` to the corresponding VM path and refresh the lockfile in each disposable checkout before the locked run. Use the same toolchain (Rust 1.100.1 on macOS arm64) and fixtures in both runs. The recorded `fixtures/VERSION` lists MapLibre GL JS `99db4c8b80c0c2edd160fb753468cc6c2d7987a8` and demotiles `601ae60796ceceda2cbd2ed3d2ea92d17a84be4b`.

```sh
cargo run --release --locked --bin ml2drender -- render-tests
```

Compare `target/test-report/render/results.json` from each checkout by unique case ID. The CLI computes `hash` with fixed-key SipHash over RGBA bytes. The following check includes skipped statuses and detects missing or additional cases. Run it from the parent of the two checkouts.

```python
import json
from pathlib import Path

def results(checkout):
    rows = json.loads((Path(checkout) / "target/test-report/render/results.json").read_text())
    cases = {r["id"]: (r["status"], r.get("hash")) for r in rows}
    assert len(cases) == len(rows)
    return cases

before, after = results("before"), results("after")
assert before == after
print(len(after), sum(bool(h) for _, h in after.values()))
```

## Source edit API

The earlier [source edit check](https://github.com/MIERUNE/ml-style-vm/blob/23f7aa03acf6f1276b433987ba7e1b6476eb2f09/docs/measurements/api-0.2.md#earlier-source-edit-check) used ml2drender `64534b0` adapted to the VM candidate based on `ce394f3`. The core suite passed 507 tests with two ignored. The Wasm crate compiled successfully. In the adapted renderer checkout, point the `ml2drender-style` dependency at the candidate and run `cargo test -p ml2drender --lib` and `cargo check -p ml2drender-wasm --target wasm32-unknown-unknown`.

## Two-key frame replay

The [renderer probe](vm-profile/frame.rs) used `ml2drender` at `c7a397f` with local vector tiles, glyphs and sprites. It omits DEM layers. Each round used two fresh renderers with alternating order per frame. The path starts with a 512×512 untiled view at 14/8801/5374, repeats it four times, pans east eight times by 0.375 tiles, then zooms eight times by 0.25 to z16. Preparation and rendering are timed. Construction, file I/O and pixel comparison are excluded.

A separate instrumented round on each engine saw **12 successful scans on six of 21 frames**, covering 17,770 of 26,028 matcher inputs. The remaining frames never used the trial. In the final timing run all 420 RGBA pairs per engine matched byte for byte. Each change is the median of 20 paired ratios of total time for a round. The individual time columns are independent medians. See the [paired measurements](https://github.com/MIERUNE/ml-style-vm/blob/23f7aa03acf6f1276b433987ba7e1b6476eb2f09/docs/measurements/vm-profile/timing.csv).

| Engine | Baseline ms | Trial ms | Paired change | Faster rounds |
|---|---:|---:|---:|---:|
| Native | 90.77 | 91.10 | −0.40% | 14/20 |
| Wasm +SIMD | 97.85 | 98.01 | +0.26% | 8/20 |

The table includes all 21 views, measured after the test suite finished. A preliminary pass during testing gave +1.71% on native and +0.97% on Wasm. Results on this path do not establish a repeatable rendering benefit.

Use the [diagnostics revision](https://github.com/MIERUNE/ml-style-vm/commit/e2ecb36) on top of `926698d` with the [two-key patch](https://github.com/MIERUNE/ml-style-vm/blob/23f7aa03acf6f1276b433987ba7e1b6476eb2f09/docs/measurements/vm-profile/two-key.patch). Prepare a fresh working directory in Bash.

```bash
WORK=$(mktemp -d)
mkdir "$WORK/vm" "$WORK/renderer"
git -C "$VM" archive e2ecb36 Cargo.toml Cargo.lock src cli benches examples tests reference README.md | tar -x -C "$WORK/vm"
git -C "$VM" show 23f7aa0:docs/measurements/vm-profile/two-key.patch | git -C "$WORK/vm" apply -
```

The `ASSETS` directory contains `americana.json` and the local resources by URL with query and fragment omitted, slashes replaced by `%2F` and spaces by `%20`. The [host](vm-profile/frame.mjs) reads local files only.

```bash
d="$D/vm-profile"
git -C "$RENDERER" archive c7a397f Cargo.toml Cargo.lock crates/core/Cargo.toml crates/core/src \
    | tar -x -C "$WORK/renderer"
cd "$WORK/renderer"
git apply "$d/renderer.patch"
cp -n "$d/frame.rs" crates/core/src/probe.rs
cargo metadata --offline --format-version 1 > /dev/null
cargo build --offline --locked --release --bin frame
target/release/frame "$ASSETS" 20
RUSTFLAGS="-C target-feature=+simd128" cargo build --offline --locked --release \
    --lib --target wasm32-unknown-unknown
node --no-liftoff --no-wasm-lazy-compilation "$d/frame.mjs" \
    target/wasm32-unknown-unknown/release/ml2drender.wasm "$ASSETS" 20
```

For coverage add `--features trace` to both builds and run one round. Output fields are round, frame, mode (0 baseline, 1 trial), preparation ms, drawing ms, matcher inputs, successful trial scans and trial inputs.

## Cold filter binding

The [cold binding results](https://github.com/MIERUNE/ml-style-vm/blob/23f7aa03acf6f1276b433987ba7e1b6476eb2f09/docs/measurements/cold-bind/README.md#renderer-replay) compare first-view and repeated work on the same 21 views. The [probe](cold-bind/probe.rs) records misses and matcher inputs. The [driver](cold-bind/paired.py) compares native and Wasm builds.

Recorded on macOS arm64 with Rust 1.100.1 and Node 26.13.0. The [runner](cold-bind/run.sh) exports ml-style-vm `239a813` and ml2drender `c7a397f` from local checkouts. It applies the [capture hooks](cold-bind/capture.patch) and [host changes](cold-bind/host.patch) to both variants. It uses the Rust Wasm target, cached Cargo dependencies and [local assets](https://github.com/MIERUNE/ml-style-vm/blob/23f7aa03acf6f1276b433987ba7e1b6476eb2f09/docs/measurements/cold-bind/assets.sha256). Asset filenames omit query strings and fragments, with slashes encoded as `%2F` and spaces as `%20`. The temporary directory contains the timing CSV and both trace logs. Set `ASSETS` to the absolute path of the cache directory.

```bash
bash "$D/cold-bind/run.sh" "$RENDERER" "$ASSETS" "$VM"
```

## Rendering transportation lines

Use the [string specialization data layout](https://github.com/MIERUNE/ml-style-vm/blob/23f7aa03acf6f1276b433987ba7e1b6476eb2f09/docs/measurements/filter-specialization/README.md) with [pinned styles](https://github.com/MIERUNE/ml-style-vm/blob/23f7aa03acf6f1276b433987ba7e1b6476eb2f09/benches/styles.sha256). Set `DATA` to the absolute path containing `styles/` and `cache/`. The run used Rust 1.100.1 with wasm32-wasip1, Node 26.13 and Python 3 on macOS arm64.

The [renderer experiment](filter-bitmap/render.rs) uses an isolated export of ml2drender `cdb97b0` and its pinned ml-style-vm `9736dc9`. This is a different baseline from the [selection-only probes](https://github.com/MIERUNE/ml-style-vm/blob/23f7aa03acf6f1276b433987ba7e1b6476eb2f09/docs/measurements/filter-bitmap/README.md). Use the [script](filter-bitmap/render.sh) with the same DATA directory and a local ml2drender clone containing the revision and cached dependencies.

```sh
bash "$D/filter-bitmap/render.sh" "$DATA" "$RENDERER" "$VM"
```

The [instrumentation](filter-bitmap/renderer.py) injects a fixture-specific executor into the exported renderer. It derives the classifier and streaming loop from the probe files. All variants run in the same binary. Each style is restricted to visible transportation lines at z14, with 309 layers for Americana and 58 for Liberty. Each 510 × 510 viewport is centered on a 512-pixel tile to avoid adjacent tile requests. The host supplies one local MVT per view. Only Renderer::render is timed, including RGBA production. Each view is drawn twice. Every image is compared byte for byte with the corresponding baseline image on that engine.

- Mode 0 uses the existing FilterGroup and line bucket cache.
- Mode 1 computes ordered lists in blocks of 64 and shares identical roots. A test-only thread-local plan is built once per style outside timing. The baseline may build its visible matcher lazily on the first tile.
- Mode 2 checks a previously computed group result when a line bucket is absent. If the result is empty, the renderer stores an empty bucket before translation, paint and dash setup. It never starts a filter scan to do this check.
- Mode 3 combines modes 1 and 2.

A fresh renderer visits the 12 tiles per mode and round. Order rotates across four modes. Each of three processes discards four rounds and measures eight. The [report](filter-bitmap/render_report.py) takes the median of the process medians. Percent changes use paired ratios within each round. The first tile is excluded from the primary comparison to reduce the planning asymmetry. These are road-line rendering times, excluding resource preparation, style setup, other source layers and symbols. The harness assumes one style and fixed visibility per run and does not implement production invalidation or query handling.

First draw of tiles 2–12, with baseline in milliseconds and paired changes relative to baseline. The last column reports the change for drawing those same views a second time with mode 3.

| Engine | Style | Baseline ms | Bitmap | Skip known empty | Both | Both, repeat |
|---|---|---:|---:|---:|---:|---:|
| Wasm | Americana | 25.940 | −1.65% | −3.99% | −5.72% | −0.78% |
| Wasm | Liberty | 33.424 | −0.60% | −0.60% | −0.49% | −0.22% |
| Native | Americana | 23.957 | −2.02% | −3.29% | −4.77% | +0.54% |
| Native | Liberty | 30.450 | −0.42% | −0.70% | −0.72% | +0.18% |

For Americana the combined first-draw changes in the three Wasm processes were −5.72%, −5.37% and −6.19%. The corresponding native changes were −5.69%, −4.77% and −4.62%. The Liberty changes were small and the combined Wasm changes ranged from −1.94% to +1.47%. Repeat draws showed no consistent advantage across processes. Including tile 1 made the combined Americana change −10.51% on Wasm and −8.84% on native, which includes the asymmetric plan setup. All images matched. This supports testing the early empty check independently before adding a general bitmap planner. Full styles, production Wasm size and renderer cache invalidation still need validation.

## Value storage and renderer heap

The [VM value layout study](https://github.com/MIERUNE/ml-style-vm/blob/23f7aa03acf6f1276b433987ba7e1b6476eb2f09/docs/measurements/value-size.md#native-baseline) records the native baseline on renderer `00ea36b` with VM `b8ac6409` and the [Arc prototype](https://github.com/MIERUNE/ml-style-vm/blob/23f7aa03acf6f1276b433987ba7e1b6476eb2f09/docs/measurements/value-size.md#arc-prototype) on renderer `27a7fbb` with VM `c583673`. The prototype reduced live memory on the eight-attribute grid from 16.18 to 11.77 MiB on arm64 and from 13.11 to 7.96 MiB on wasm32.

Wrap System in a counting GlobalAlloc. Track successful allocations, deallocations and the net change on successful reallocation. Start a fresh process per case. Subtract live bytes just before loading the style and record the high-water mark through the first render. Include input buffers during loading. Use View::tile(14, 8802, 5374, 512), retain buckets, provide one local resource and drop its input bytes before rendering.

- GeoJSON uses a single default circle layer and a URL-backed FeatureCollection. For grid indices 0 through 99 on each axis, inverse-project tile fractions 0.1 + 0.008 times the index. Assign p0 through p7 the row-major point index plus the attribute index. Serialize with Python json.dump defaults.
- For Bright v9 retain the 47 layers with explicit background, fill or line type, omit sprite and glyph URLs and use the Berlin fixture 14-8802-5374.mvt at maxzoom 14. Sum feature vector lengths and capacities on FillBucket and LineBucket construction and subtract on drop.

The [comparison table](https://github.com/MIERUNE/ml-style-vm/blob/23f7aa03acf6f1276b433987ba7e1b6476eb2f09/docs/measurements/value-size.md#renderer-heap-and-redraws) shows peak and live heap in MiB including the first returned image. Live bytes measure outstanding Rust allocation requests. They exclude allocator overhead, JS memory and unused WASM pages. Each WASM case used a new instance with fixtures embedded in the module and copied into owned buffers for loading. Build the renderer in release mode with simd128 on wasm32. Treat each platform as its own comparison.

For redraws, disable allocation counting, warm up with one render and time 16 more on native or 12 on WASM. Alternate pair order. Report the median paired change after discarding two of 16 native pairs and three of 14 WASM pairs. Positive means slower.

For local reproduction of the Arc prototype, unpack the separate value-size-probe.tar.gz into an empty directory on macOS, run `bash setup.sh "$VM_REPO" "$RENDER_REPO"` with absolute Git checkout paths containing the revisions above, then `bash run.sh` with the wasm32-unknown-unknown target installed.

## Line paint cache

The [seven-attribute experiment](https://github.com/MIERUNE/ml-style-vm/blob/833b0280710a728a5d7ed1e4e47be3052ca1dd3f/docs/render/integration/line-paint-cache/README.md) compared six and seven cache slots. The [probe](line-paint-cache/probe.rs) and [driver](line-paint-cache/compare.py) verified the same 21 frames and 16,913 paint rows. The paint stage took about half as much CPU time. The frame difference was too small to resolve.

The run used macOS arm64, Rust 1.100.1 and Node 26.13.0. Native uses `CLOCK_THREAD_CPUTIME_ID` and Node uses `process.threadCpuUsage()`. Use a checkout containing `c7a397f`. Set `ASSETS` to the directory with the [cached Americana assets](https://github.com/MIERUNE/ml-style-vm/blob/23f7aa03acf6f1276b433987ba7e1b6476eb2f09/docs/measurements/cold-bind/assets.sha256). Install the `wasm32-unknown-unknown` target and cache Cargo dependencies. The [script](line-paint-cache/run.sh) checks asset hashes, extracts the pinned revisions to a fresh directory, patches the host and builds both variants. It prints the directory containing the timing CSV, binaries and trace logs.

```sh
bash "$D/line-paint-cache/run.sh" "$RENDERER" "$ASSETS" "$VM"
```
