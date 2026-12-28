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
