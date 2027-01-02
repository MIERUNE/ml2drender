---
type: Measurement
title: Svelte session thread comparison
status: stable
---

# Svelte session thread comparison

This small browser app compares two placements of the same Wasm session. A Svelte 5
host controls the camera, base style, Places overlay and selection. Pan by dragging,
zoom with the buttons, switch Day and Night, and click a point. The fictional river
district and its points are generated locally, so no tile or font service is required.

## Run

From the repository root with workspace dependencies installed and the Wasm target available:

```sh
pnpm build:wasm
cd docs/measurements/map-session/browser
npm install --no-save --ignore-scripts --package-lock=false --prefix . svelte@5.40.0 vite@8.3.7
node node_modules/vite/bin/vite.js build
node node_modules/vite/bin/vite.js preview --host 127.0.0.1
```

Open the local preview URL. Choose a point count and click **Compare threads**.
The current thread runs first. Repeat with the other thread selected to reverse the
order. Keep the tab in the foreground. Use a production build to exclude hot reload.

## What crosses the boundary

Each renderer creates its own deterministic sources once per dataset size. Both sides
use the same snapshot builder, stable source versions, a queryable session and complete
frames. Each request carries just the camera, theme, count and selection. Worker results
transfer the RGBA buffer to the UI (1,536,000 bytes per frame). Both modes upload it with
`putImageData`. The worker receives an acknowledgement after upload and calls
`session.present` before processing subsequent picks. A click carries the revision and
sequence of the visible frame. Both sides ignore a result for a different frame.
Only one render is in flight, with the latest interactive input queued. This is a
prototype host protocol. The worker default applies only to this measurement app.

## Local observations

Chrome 159 on macOS arm64, software renderer built from `c88bd294`, 800 × 480 physical pixels, pixel ratio 1. Each run warms
up for 10 frames and records 90 pan and zoom steps with a base change halfway through.
There are two runs per count, one in each order. Values are milliseconds.
Compare the two paths within one run. Absolute times vary across browser sessions.

| Places | Session | Total p50 | Total p95 | Main task delay p95 |
| ---: | --- | ---: | ---: | ---: |
| 300 | Main | 1.6–1.7 | 1.9 | 2.0–2.1 |
| 300 | Worker | 1.8 | 2.0 | 0.2 |
| 50,000 | Main | 50.9–51.3 | 55.4–57.2 | 55.6–57.3 |
| 50,000 | Worker | 51.2–51.6 | 56.0–58.0 | 0.2 |

Total runs from the request to the return of the canvas upload. Each sample starts on
an animation frame after the preceding sample finishes. Submit includes settling the
declaration. Render includes reading the software image. Other includes constructing
the snapshot, message delivery and scheduling. Stage medians need not sum to total p50.
The UI column times a main-thread MessageChannel task queued immediately before each
request. It measures event-loop availability. Physical display latency, pointer-to-pixel
latency, worker startup, transferring edited GeoJSON and sustained frame rate under
continuous input are outside this measurement.

For 300 points, keeping the session on the main thread permits synchronous picking at
low cost. For the dense overlay, moving rendering to the worker keeps the main thread
responsive even though the map frame takes slightly longer. Neither path completes
the dense workload within 16.7 ms at the median. Test real styles and edits before
choosing a default for a general-purpose adapter.

## Single-point edits from the UI thread

Open **Run the single-point edit benchmark** or append `?edits` to the preview URL.
Keep the tab active until **Checks passed** appears. To type-check the TypeScript
probe from this directory, run `../../../../packages/ml2drender/node_modules/.bin/tsc -p .`.
The original pan and zoom page now opens in Worker mode and still supports Main.

The UI builds 300 or 50,000 points once and owns the edit. Each draw replaces
the last point of that same source at a fixed camera. The host knows the
changed ID. It sends the entire dataset once, then only the new feature.
It does not diff arbitrary application snapshots. The renderer uses stable
dense IDs and a shallow array replacement for immutable session capture.
Array copying and diffing inside the session can still scale with source size.

Three paths use the same [session code](edit-engine.ts) and asynchronous picks.

- **Main** passes objects directly to a local session.
- **Worker** transfers UTF-8 JSON to a dedicated Worker and receives a complete
  RGBA buffer plus optional dirty rectangles. This is the prototype default.
- **Worker-packed** copies the changed rows into a compact buffer when the
  displayed frame matches the update base. It can resend a complete image
  if the canvas resets while a patch is in flight.

The [host](edit-host.ts) acknowledges each upload so picks refer to the
displayed frame. The [worker](edit-worker.ts) maps local frame tokens to
sequence numbers. A custom loader on the main thread supplies a separate
parks layer from cached bytes. No external data is fetched.

### Measurements

Chrome 159 on macOS arm64, 800 × 480 backing pixels, renderer pixel ratio 1,
browser DPR 2. The production build uses the same Wasm artifact as the pan comparison. The [run table](edit-results.csv) lists the two passes in
execution order. Each pass creates a new session, warms up for 10 edits and
times 90 more, one at a time on animation frames. Browser caches persist
between passes. First-frame time includes host creation, worker startup when
applicable, initial source delivery, the loader and the first canvas upload.
It excludes fixture construction. First sync measures the synchronous portion
of the initial draw call, including JSON encoding and posting on Worker paths.

| 50,000 points | First frame (ms) | First sync (ms) | Edit p50 (ms) | Edit p95 (ms) | UI task p95 (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Main | 283–284 | 22–33 | 0.9–1.1 | 2.9–3.7 | 3.1–3.8 |
| Worker | 322–325 | 12–13 | 1.0–1.1 | 2.9–3.9 | 0.3 |
| Worker-packed | 319–324 | 13 | 1.1 | 2.9–3.1 | 0.3 |

Edits run from the draw call through canvas upload. UI task delay uses
MessageChannel as in the pan comparison. These timings exclude physical
presentation and real pointer latency. For 300 points all paths finished
edits in 0.6–0.7 ms at p95.

Both Worker paths sent 6,512,033 bytes initially for 50,000 points and a median
142 bytes per edit. Replies contained a median 1,536,032 bytes with the full
buffer or 832 bytes with packing. Each path uploaded a median 800 bytes per
edit. These counts cover explicitly sized payloads, including rectangle arrays.
They exclude message envelopes, acknowledgements, queries and loader traffic.
Transferring ownership of a full buffer does not imply a byte-for-byte copy.
Packing reduced payload size without a clear latency win in these runs.
Worker scheduling kept the UI responsive during edits. Initial serialization
still occupied the main thread for about 12 ms.

### Correctness checks

[The benchmark](edit-bench.ts) separately checks seven positions for each
dataset and path, including a skipped frame and a simulated canvas reset
between dispatch and reply. It compares all canvas pixels and the ordered
point IDs at all seven positions with a fresh full render after each step.
It also queries the previously visible point during each replacement and
checks custom loader rejection, cancellation on disposal and cache ownership.
This run passed all 42 canvas comparisons, 294 point comparisons and 36
in-flight picks. The prototype allows one outstanding draw and uses a fixed
canvas size. It does not exercise a queue of simultaneous edits.

## First-frame transfer

Open **First-frame transfer** or append `?startup` to the preview URL. This
[paired experiment](startup.ts) changes how the UI sends the initial source.
Both paths transfer owned buffers, rebuild the same GeoJSON in the Worker,
submit it to the same session API and return a full RGBA buffer. Subsequent
single-point replacements still use JSON.

The [point encoder](point-input.ts) stores each numeric ID, longitude and
latitude as three Float64 values. If any row has attributes, a second buffer
holds the UTF-8 JSON array of property objects in row order. This is a fixture
format for two-dimensional points with dense numeric IDs. It assumes no
additional feature fields. The named dataset adds a short name and numeric
rank to every feature. Neither dataset exercises attribute-based styling.

### Method

The [samples](startup-results.csv) come from Chrome 159 on macOS arm64 at
800 × 480 backing pixels with the same Wasm as the edit comparison. For
each dataset, warm up each path once and run 10 pairs in alternating order.
Every sample starts a fresh Worker. Browser caching persists across runs.
The UI has already generated its source objects when timing starts.

- **Send** covers synchronous encoding and posting on the UI thread.
- **Decode** covers input reconstruction in the Worker.
- **Submit sync** runs through the return of the session submission promise,
  including snapshot capture. **Settle** runs until the promise resolves,
  including backend initialization and validation on the first submission.
- **Render** includes resource loading and image access.
- **First** runs from before Worker creation through canvas upload. It includes
  message delivery and scheduling. Worker startup can overlap encoding.

### Results

Medians in milliseconds for 50,000 points. Each column is measured independently.

| Attributes | Input | Bytes | Send | Decode | Submit sync | Settle | Render | First |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Empty | JSON | 6,512,033 | 12.05 | 10.60 | 28.75 | 225.10 | 32.80 | 311.90 |
| Empty | Float64 | 1,200,000 | 1.90 | 2.10 | 31.05 | 227.35 | 35.55 | 301.55 |
| Name, rank | JSON | 7,950,923 | 14.55 | 13.05 | 31.70 | 275.30 | 36.30 | 374.65 |
| Name, rank | Float64 | 2,788,891 | 4.05 | 4.10 | 29.25 | 274.60 | 36.45 | 351.95 |

The median of paired first-frame savings was 11.40 ms for empty properties
and 22.15 ms for name and rank. Float64 finished first in all ten pairs
for each large dataset and five of ten pairs for each 300-point dataset.
For small inputs the measurements give no clear reason to change formats.
For large inputs the main-thread saving was about 10 ms. Most elapsed time
remained in the asynchronous part of the first submission. The experiment
does not isolate individual operations within that interval.

The benchmark compares all first-frame pixels in each pair, checks IDs,
both coordinates and properties after a transfer round trip, then repeats
the edit, skipped frame, reset and picking checks with the new input path.

### Where the settlement time goes

A separate local profiling build timed calls with `performance.now()` inside
the Worker. It used the same 50,000-point inputs, fresh workers, alternating
order and 10 pairs. Timings below are medians in ms for that run only. The
instrumentation was temporary. Compare stages within this table, since the
absolute times differed from the run above.

| Attributes | Input | Style JSON | Snapshot and UTF-8 | Load Wasm | Validation JSON | Validate | Create core and apply empty edits | Total settle |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Empty | JSON | 10.25 | 5.95 | 13.75 | 10.00 | 71.25 | 53.00 | 164.90 |
| Empty | Float64 | 10.40 | 5.80 | 12.15 | 10.15 | 71.05 | 53.00 | 164.20 |
| Name, rank | JSON | 11.40 | 7.10 | 12.80 | 11.10 | 88.80 | 67.40 | 199.20 |
| Name, rank | Float64 | 11.60 | 7.00 | 15.00 | 11.50 | 87.45 | 66.80 | 198.70 |

To repeat the breakdown, time `styleJson`, snapshot construction through
UTF-8 encoding, and the Wasm instance request through resolution in
`createBackend`. In `validateBase`, measure `checkable` and
`backend.validateStyle` separately. Finally time the first
`backend.editLayers` call in the session's publication step. The latter
creates the core even when there are no edits.

In that build, construction and validation serialized the same inline data
for a base style without overlays or source filters. Both
`CompiledStyle::check` and `CompiledStyle::compile_using` parsed a JSON
document. The [checked constructor](../validation.md#first-frame-with-inline-points)
reuses the parsed document. The following experiment measures how much of
that saving survives Worker startup, input transfer and canvas upload.

## Checked session initialization in a Worker

On 2026-12-28 we compared the JS and Wasm from `89cae385` with `df59f284`
in Chrome 159 on macOS arm64, DPR 2. The Svelte 5.40.0 app ran as a Vite
8.3.7 production build. Each sample started a dedicated Worker and sent
either JSON or Float64 input from the UI. Both returned the complete
800 × 480 RGBA buffer (1,536,000 bytes). First frame ends at canvas upload.
It excludes fixture generation, pixel readback, queries and physical display.

The [samples](initialization-results.csv) cover 300 and 50,000 points,
empty or named properties and both input formats. Each round used the same
objects for both builds. The build order reversed on alternate rounds and
the input order reversed every two rounds. We discarded one warm-up round
per dataset and measured ten. Before starting the next sample the app
compared all canvas pixels and the ordered IDs at three positions within
the round. All comparisons passed. Edit, reset, skipped-frame and picking
checks on the current build ran after all timing rounds to avoid warming
one build between datasets.

### First frame for 50,000 points

All times are in ms. Base and Current are separate medians. Saved and
Reduction are medians of the time difference and percentage reduction
within each pair. Subtracting two column medians can give a different result.

| Run | Properties | Input | Base | Current | Saved | Reduction |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| Fresh | Empty | JSON | 257.10 | 202.75 | 54.20 | 21.8% |
| Fresh | Empty | Float64 | 243.85 | 183.35 | 59.45 | 24.9% |
| Fresh | Name, rank | JSON | 317.05 | 251.50 | 66.35 | 21.9% |
| Fresh | Name, rank | Float64 | 301.05 | 212.25 | 70.25 | 23.9% |
| Paired | Empty | JSON | 245.65 | 226.40 | 18.60 | 7.5% |
| Paired | Empty | Float64 | 230.65 | 212.55 | 17.50 | 7.6% |
| Paired | Name, rank | JSON | 290.95 | 269.15 | 21.85 | 7.6% |
| Paired | Name, rank | Float64 | 278.35 | 251.10 | 24.50 | 8.7% |
| Shared | Empty | JSON | 310.80 | 228.30 | 83.40 | 26.8% |
| Shared | Empty | Float64 | 297.05 | 213.65 | 85.65 | 28.7% |
| Shared | Name, rank | JSON | 378.25 | 272.40 | 107.10 | 28.2% |
| Shared | Name, rank | Float64 | 359.00 | 253.80 | 103.75 | 28.9% |

The **paired** run used a browser context that had already exercised the
app. **Fresh** repeated the same comparison in a new isolated context.
Workers were new for every draw, but browser caches persisted during a run.
The current build finished first in 79 of these 80 pairs. In the fresh run,
the median saving during settlement alone was 56–70 ms. In the paired run
it was 19–27 ms. The benchmark does not isolate browser compilation or cache
effects. For 300 points the paired run also had an unusually large change
in render time (about 15 to 2 ms), which did not recur in the fresh run.

The **shared** control ran between those two tests. Both Workers loaded the
same candidate Wasm URL. The baseline JS continued to make two calls while
the current JS used the checked constructor. This isolates the choice of
initialization path within one binary. It does not predict the speedup from
upgrading both files. The 300-point control saved only 0.3–0.8 ms per pair
by the same measure.

### Reproduction

Build the browser fixture in two checkouts as above. Use the same browser
fixture files in both checkouts, including the point input encoder. Copy
only the fixture directory's source files when the base revision predates
that encoder. For the shared control, give the baseline package a copy of
the candidate Wasm before bundling in a separate test checkout.

In the current fixture directory after building, set `BASE` to the other
fixture's production `dist/assets` directory. Use a fresh output directory
for each comparison. The production bundles refer to their Wasm and optional
chunks by relative URL.

```sh
cp "$BASE"/edit-worker-*.js dist/assets/base-worker.js
cp -n "$BASE"/*.wasm "$BASE"/tiny-sdf-*.js dist/assets/
node node_modules/vite/bin/vite.js preview --host 127.0.0.1
```

Open `/?startup&baseline` in a foreground tab. Wait for **Checks passed**.
The **Raw samples** panel contains the data for this run. In the CSV,
`worker` means JSON and `worker-flat` means Float64. The original
`?startup` mode runs the current build alone.
