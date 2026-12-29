---
type: Measurement
title: "Continuous camera replay"
status: stable
---

# Continuous camera replay

All three checks use the Berlin camera in `examples/browser/replay/trajectory.ts`. Each phase starts at the intersection of four z14 tiles and moves in both directions. Zoom spans 14.1 to 16.4 and rotation reaches ±60°. The nominal interval is 1/60 s. Build once with `pnpm install --frozen-lockfile` and `pnpm build:wasm`.

## Regression checks

Run `node --test examples/browser/tests/camera-replay.ts` (also covered by the browser test glob in CI). No external assets are required. At 384² the two icons stay in frame at all 36 positions. The animated renderer has a 180 ms fade clock and must match a fresh still renderer at every sample. A second test delays sprite delivery during a pan, checks the partial frame and half fade, then compares the settled frame at the new camera.

For a WebGL reference, run `pnpm --filter demo-browser dev` and open `/replay/` on the displayed server. Left is MapLibre GL JS and right is the WASM image. The page waits for GL JS idle after each jump with GL fades disabled. Times identify trajectory samples. This compares placement after camera changes and does not synchronize animation clocks. A missing red square or a centroid error above 2 CSS pixels fails the comparison. The tolerance allows independent pixel rounding on each axis. The per-frame count of pixels differing by more than 16 in any RGBA channel is diagnostic.

Chrome with GL JS 6.15.0 at DPR 1 on 16419e4 gave 0.00 px worst centroid error across 36 frames and at most two differing pixels per frame.

## Zoom with label fades

A local Chrome comparison used MapLibre GL JS 6.15.0 and two Wasm builds with the same JS host. The baseline used the Rust code at `65bebb19`. The second build kept the previous fade targets during continuous zoom for up to one fade duration and shortened fades on zoom-out. Collision checks and feature queries still use the current view. Partial frames bypass the hold so newly delivered resources can appear immediately.

The comparison used the Bright fixture described below. Warm the three views at zoom 16.4, 14.1 and 15.25, waiting for idle at each. Replay the zoom phase of `trajectory(steps, 512)` with 180 ms symbol fades. Advance the GL JS clock with `setNow` and pass the same timestamp to `MapSession.render` at 60 Hz. Compare each rendered frame before advancing the clock. No resources were outstanding during the measured motion.

Each cell gives the mean and worst percentage of pixels where any RGB channel differed from GL JS by more than 16 levels. These measurements include all layers.

| Steps | DPR | Baseline mean / worst | Updated mean / worst |
| ---: | ---: | ---: | ---: |
| 32 | 1 | 2.26% / 4.67% | 0.18% / 1.06% |
| 60 | 1 | 2.24% / 6.80% | 0.39% / 2.21% |
| 120 | 1 | 1.33% / 4.48% | 0.46% / 2.69% |
| 60 | 2 | 2.08% / 5.92% | 0.43% / 2.27% |

After another 18 frames at zoom 15.25, both Wasm builds produced identical RGBA pixels in each run. The comparison measures agreement with GL JS under a controlled clock. It does not measure initial load time or display latency.

### Japanese point labels across tile zooms

With the same 60-step trajectory, a second local check replaced the map with nine GeoJSON points on a white background. The labels used 20 px black text, local sans-serif ideographs, Japanese language and `text-allow-overlap`. This isolates anchor rounding from collisions. The centers formed a 3 × 3 grid spaced by 0.0023° longitude and 0.0015° latitude, centered 0.0002° east and 0.0003° north of the replay center.

From south to north, each row listed west to east was 東京, 新宿駅, 渋谷 / 上野公園, 横浜, さいたま / 品川, 千葉県, 川崎.

Holding the old tile coordinates during a fade briefly displaced labels at integer zooms. When the ordered labels and their visibility match, the renderer now keeps their opacity and uses the new tile coordinates. Using the RGB threshold above, the mean / worst percentages during zoom changed from 0.016% / 0.187% to 0.004% / 0.067% at DPR 1 and from 0.034% / 0.353% to 0.035% / 0.304% at DPR 2. No pixel exceeded the threshold during the DPR 1 pan. Both Wasm builds in the table above produced identical frames for this point fixture after the fix.

## Timing

With the render fixtures available as for `pnpm bench`, run `pnpm bench:continuous`. Each style has one warm-up and five measured runs with a fresh renderer per run. Each run primes the initial view before sampling 60 frames per phase at 512², DPR 1. Local resources are cached and missing Open Sans Regular and Italic stacks use Noto Sans Regular. Each JSON line contains nearest-rank wall time percentiles for renderView and the style-wide peak WASM linear memory in bytes. Worker messaging, network and screen presentation are outside the measurement.

One local run on macOS arm64, Node 26.13, WASM SIMD, 16419e4 (ms). These are observations with no CI speed thresholds.

| Style | Motion | p50 | p95 | p99 | Style peak MiB |
| --- | --- | ---: | ---: | ---: | ---: |
| Bright | Pan | 2.58 | 2.87 | 3.18 | 16.38 |
| Bright | Zoom | 2.82 | 4.29 | 9.63 | 16.38 |
| Bright | Rotate | 2.78 | 3.14 | 3.66 | 16.38 |
| Basic | Pan | 0.66 | 0.80 | 0.87 | 10.56 |
| Basic | Zoom | 0.73 | 1.78 | 3.40 | 10.56 |
| Basic | Rotate | 0.77 | 0.92 | 1.34 | 10.56 |

## Browser demo startup

The default two-pane demo compares native GL JS with a continuous Wasm view. A local Chrome check held Wasm compilation open and used a GeoJSON point served from the same origin. Previously both panes waited and the demo started four render workers on desktop. With independent startup, GL JS requested the point and finished drawing while Wasm was still pending. The demo started one render worker for the continuous view. Switching that pane to tiles started a second worker and switching back reused the first. These counts exclude GL JS's own workers.

A separate single-pane check allowed one view request into the worker and held all further draws. The local vector source used TileJSON, a single point tile and a text layer displaying A. With `glyphs=late` in the URL hash, only TileJSON was requested during the 250 ms observation window. With the default `overlapGlyphs` setting in the demo, the worker also requested the tile and the Test font range 0–255 before the second view. A redraw is still necessary to display the results.

## Chrome session replay

Run `pnpm bench:browser` after the setup above and `pnpm fixtures`. Install Chrome or set `CHROME` to a Chromium executable. The runner starts a loopback Vite server and prints one JSON line per pixel ratio. Use `node examples/browser/replay/run-experience.mjs --markdown` for the table in the Benchmark job summary. That job runs the browser check on the proposed merge only. Compare runs on the same machine and Chrome version. Timing, memory and symbol counts are observations without thresholds.

The fixture is Berlin Bright at zoom 15.25 on a 512 × 512 CSS pixel canvas. Each pixel ratio gets a new page. A queryable MapSession draws on the main thread with progressive loading and a 180 ms symbol fade. Requests use local HTTP with a minimum delay of 20 ms, 60 ms for the southeast tile and 90 ms for glyphs. Both densities use the 1× sprite sheet. Missing Open Sans Regular and Italic stacks and the missing Semibold 7680–7935 range use Noto Sans Regular.

- `setup` covers Wasm fetch and compilation plus style fetch and parsing. The [map experience](../issues/map-experience-metrics.md) clock starts when attaching the canvas and submitting the first view. Loading runs through `attachMapCanvas` so that a paused animation clock does not gate resource discovery. First map paint excludes solid backgrounds. The first text query counts the first draw started after a glyph response with a hit in a text-only symbol layer. This excludes boxes reserved before any glyphs arrive. A hit can still precede visible text during a fade. Complete requires all resources and fades to settle. Times end at canvas upload and exclude compositor and display latency.
- `firstGlyphRequest` records the first call to the glyph loader relative to the same start. `firstGlyphResponse` records the first completed glyph download. `frames` counts accepted frames through the end of the initial fade. `drawMs` sums elapsed time from render to canvas upload for those frames, excluding subsequent readback and queries.
- Each motion samples 60 submissions on animation frames. Times include submission, rendering and canvas upload. The nearest-rank p99 is the maximum of 60 samples. Overrun sums draw time beyond 1/60 s. Missed refreshes are estimated by rounding consecutive animation timestamps to 60 Hz intervals, including the interval after the last draw. This estimate depends on actual refresh rate and host load.
- A separate replay compares every canvas pixel to the submitted RGBA during loading and 12 samples per motion. Blank maps after first paint, missing labels, stale pixels and failed loads fail the check. During stationary loading, count each unique symbol key shown, withdrawn, or seen again after withdrawal. A permanent withdrawal can reflect collision resolution as more tiles arrive. A return flags potential flicker. Queries cannot detect changes of opacity or anchor within one key.
- Peak memory is the Wasm linear memory capacity of the timing session. At DPR 2 a subsequent 1440 × 800 view at zoom 16 pans with pixel snapping and crosses the former 16 MiB frame retention limit. The second measurement includes that pan. Both measurements exclude the JS heap, canvas and browser processes.

### Worker pan response

The same command also runs a dedicated module Worker with a fresh session at each DPR.
It uses the same local resource delays through the host loader, including the trip
across the message port. After the starting map settles, the host submits 96 eastward
camera updates of two CSS pixels each on an 8 ms timer. It records actual input times
and continues submitting while the worker draws. The drag uses pixel snapping and the
final view uses the exact camera.

Pan response runs from each submission to the first canvas commit showing that position
or a later one. The percentiles include every input, even when several share a frame.
`displayed` counts distinct positions shown. `draws` counts render calls from the
first input through the first display of the final position, including repeated
and unpresented draws. `superseded` counts submissions explicitly
superseded by the proxy or session. A position can also be accepted without being shown.
The clock stops at the canvas upload and excludes compositor latency.

The starting viewport ends 65 CSS pixels west of the tile boundary. `eastRequestMs`
measures the time from input 33 to the first eastern tile request at the host.
`requests` includes initial loading and the pan. The replay checks camera order, waits
for the final frame to settle and compares its pixels to the canvas outside the timing run.

In local Chrome, the previous canvas controller at `beb70ee8` batched camera changes
with resource arrivals. Giving published revisions priority removed that wait. These
are medians of five runs per controller after a warm-up pair, alternating the order
with the same Wasm build. All runs issued 12 requests.

| DPR | Controller | Pan p50 / p95 / p99 (ms) | Positions shown | East tile request (ms) |
| ---: | --- | ---: | ---: | ---: |
| 1 | Previous | 2.2 / 9.3 / 11.1 | 96 | 0.5 |
| 1 | Prioritize revisions | 2.2 / 6.9 / 10.5 | 96 | 0.4 |
| 2 | Previous | 3.7 / 14.6 / 16.5 | 92 | 0.6 |
| 2 | Prioritize revisions | 3.6 / 14.5 / 17.7 | 93 | 0.6 |

The largest improvement was at DPR 1. At DPR 2 the p95 changed little and the
slowest input per run (p99 of 96) took longer. An active synchronous Wasm draw
still has to finish before the worker can process another camera.

### Background reuse during a Worker pan

A label fade can redraw the last drag position before the next input arrives.
The build measured here (`a6c5bc4e`) kept the pixels below the labels across
that draw and repainted when the list of visible vector tiles or their
fallbacks changed. The subsequent implementation from `28322d53` can repaint
only the affected regions when tiles arrive.

This separate Chrome run used the same controller for both Wasm builds, with
`72ca3238` as the baseline. The table shows medians of five runs per build
after one warm-up pair, alternating the order. Every run showed all 96
positions and issued 12 requests. Times end at canvas upload.

| DPR | Wasm build | Pan p50 / p95 / p99 (ms) | East tile request (ms) |
| ---: | --- | ---: | ---: |
| 1 | Baseline | 1.5 / 5.1 / 5.9 | 0.3 |
| 1 | Reuse during fades and loading | 1.4 / 3.3 / 5.2 | 0.3 |
| 2 | Baseline | 2.6 / 11.0 / 12.0 | 0.4 |
| 2 | Reuse during fades and loading | 2.3 / 6.9 / 11.1 | 0.3 |

A separate fixed-clock replay repeated every fourth drag position and delivered
resources on the same schedule to both builds. At each DPR the two builds
produced identical RGBA pixels, ordered feature keys, loading and redraw flags,
and request sequences across 216 frames, including 30 while loading.

### Camera input during a refresh

The first draw of each revision can hold new submissions until the host shows
the frame. Once that revision is on screen, the proxy can send input during
a refresh. The canvas also skips one fade tick if it comes within 8 ms of
the start of a successful revision draw. Explicit draws and resource updates
still run, and the next animation tick advances the fade if input stops.

The same Worker replay alternated the controller and proxy at `a6c5bc4e`
with these changes, using the same Wasm. These are medians of seven runs
after one warm-up pair. All runs issued 12 requests.

| DPR | Scheduling | Draws | Positions shown | Pan p50 / p95 / p99 (ms) | East tile request (ms) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | Previous | 118 | 96 | 2.0 / 5.7 / 8.8 | 0.4 |
| 1 | Prioritize input during refresh | 99 | 96 | 2.0 / 5.3 / 8.0 | 0.5 |
| 2 | Previous | 112 | 95 | 3.2 / 11.1 / 16.9 | 0.5 |
| 2 | Prioritize input during refresh | 99 | 94 | 3.0 / 10.6 / 15.9 | 0.5 |

The clearest change was fewer draws. DPR 2 showed 93–96 positions in both
configurations, with one fewer at the median. The timing ranges overlapped.
With the standalone module, an input posted during a synchronous Wasm call
still waits for that call to finish before the worker can process it.

### Interruptible Worker refreshes

After integrating `f2f689a6`, two local Chrome tests used the optional Wasm
module on a cross-origin isolated page. Each alternated the proxy's
`interruptible` option for one warm-up pair and five measured pairs. These
medians compare the two settings within each test.

* A stress test stacked 80 translucent circle layers (radius 120 CSS pixels)
  at the center of a 512 × 512 view at DPR 2, zoom 2. The worker signalled
  the host as it started a refresh. The host moved the center 30 degrees
  east immediately. Time from submission to acknowledgement fell from
  46.28 to 0.62 ms. Time through presentation of the replacement frame
  fell from 84.88 to 39.03 ms, excluding canvas upload. A separate check
  sent input on poll 8 inside Wasm. The refresh stopped on poll 9 and the
  previous frame still returned all 80 hits at the center.
* The Berlin Bright Worker replay at DPR 2 showed all 96 positions and
  issued 12 requests in every run. The median number of interrupted
  refreshes was one with the option on. Input-to-canvas p95 went from
  2.48 to 2.75 ms and p99 from 6.25 to 6.64 ms. The short draws left
  little work to cancel.

The check is cooperative. A single layer, a retained partial repaint or
the first frame at a new camera can still run to completion. The option
defaults to off. Run `pnpm build:wasm:interruptible` followed by
`node packages/ml2drender/tests/interruptible.ts` for the deterministic
interruption, retry and query checks.

### Background reuse during loading

With feature queries enabled, a stationary draw can share the pixels and immutable query layers below the first symbol while glyphs arrive and labels fade. The 16 MiB pixel limit still applies. Symbols and later overlays get fresh query records.

This local Chrome comparison used the loading phase above with both Wasm modules compiled in advance. Each sample started a new session. At each DPR, the two builds alternated for one warm-up pair and ten measured pairs. The table gives median times in milliseconds. Both builds included the zoom changes above and fetched ten resources totaling 1,849,855 bytes.

| DPR | Background reuse with queries | First map | First text query | Complete | Cumulative draw time |
| ---: | :--- | ---: | ---: | ---: | ---: |
| 1 | Off | 28.8 | 121.6 | 313.2 | 57.1 |
| 1 | On | 28.4 | 118.2 | 309.8 | 29.3 |
| 2 | Off | 37.9 | 130.5 | 323.1 | 123.9 |
| 2 | On | 35.6 | 126.4 | 316.6 | 55.2 |

These measurements predate the reserved text boxes on main. The main saving was draw time after the first map appeared. First paint varied with resource delivery and Wasm warm-up. Reloading the page and recompiling for each sample gave inconsistent first-paint results at DPR 2. A separate replay delivered the four glyph ranges one at a time on a fixed clock. Both builds produced identical RGBA pixels, ordered feature keys and loading and redraw flags across 26 frames at each DPR.
