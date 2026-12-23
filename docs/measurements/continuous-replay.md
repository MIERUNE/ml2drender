# Continuous camera replay

The original checks use the Berlin camera in `examples/browser/replay/trajectory.ts`.
Each phase starts at the intersection of four z14 tiles and moves in both
directions. Zoom spans 14.1 to 16.4 and rotation reaches ±60°. The nominal
interval is 1/60 s. Build once with `pnpm install --frozen-lockfile` and
`pnpm build:wasm`.

## Regression checks

Run `node --test examples/browser/tests/camera-replay.ts` (also covered by
the browser test glob in CI). No external assets are required. At 384² the
two icons stay in frame at all 36 positions. The animated renderer has a
180 ms fade clock and must match a fresh still renderer at every sample.
A second test delays sprite delivery during a pan, checks the partial
frame and half fade, then compares the settled frame at the new camera.

The line-icon tests use a separate synthetic GeoJSON road. Zooming between
3.9999 and 4 changes the spacing of the projected anchors. The start frame
uses the previous placement at the destination camera. A fresh static
renderer provides the endpoint. Both must contain shared, entering and
leaving pixels. At 50, 100 and 150 ms of a 200 ms fade, pixels with alpha
at least 240 at both endpoints must stay at or above 210. Pixels only
covered at one endpoint must follow the fade within 16 alpha levels
(the opaque endpoint can be as low as 240). After settling, including
after a series of 30 ms reversals, every channel must match the fresh render.

| Setup | Before #173, dim pixels at 50 ms into zoom-in | 7b389bd | GL JS 6.23.0 |
| --- | ---: | ---: | ---: |
| DPR 1, bearing 0° | 150 | 0 | 0 |
| DPR 2, bearing 27° | 406 | 0 | 0 |

The negative control used a 93cc891 WASM module. For the manual GL JS
comparison, use the same road, camera and layer with a 10×10 opaque
square from addImage. Use setNow, jumpTo and a 200 ms fade. Alternate
low/high/low/high/low at 500 ms intervals, sample the last round trip
every 50 ms through 400 ms with readPixels on a transparent canvas.
No shared pixels dipped below 210 in either direction in that run.
The shared masks can differ between renderers. Placement commits in GL JS
can lag a camera jump, so CI checks the WASM transition independently
and does not require identical intermediate frames.

For a WebGL reference, run `pnpm --filter demo-browser dev` and open
`/replay/` on the displayed server. Left is MapLibre GL JS and right is
the WASM image. The page waits for GL JS idle after each jump with GL
fades disabled. Times identify trajectory samples. This compares placement
after camera changes and does not synchronize animation clocks. A missing
red square or a centroid error above 2 CSS pixels fails the comparison.
The tolerance allows independent pixel rounding on each axis. The per-frame
count of pixels differing by more than 16 in any RGBA channel is diagnostic.

Chrome with GL JS 6.15.0 at DPR 1 on 16419e4 gave 0.00 px worst centroid
error across 36 frames and at most two differing pixels per frame.

## Timing

With the render fixtures available as for `pnpm bench`, run
`pnpm bench:continuous`. Each style has one warm-up and five measured
runs with a fresh renderer per run. Each run primes the initial view before
sampling 60 frames per phase at 512², DPR 1. Local resources are cached
and missing Open Sans Regular and Italic stacks use Noto Sans Regular.
Each JSON line contains nearest-rank wall time percentiles for renderView
and the style-wide peak WASM linear memory in bytes. Worker messaging,
network and screen presentation are outside the measurement.

One local run on macOS arm64, Node 26.13, WASM SIMD, 16419e4 (ms).
These are observations with no CI speed thresholds.

| Style | Motion | p50 | p95 | p99 | Style peak MiB |
| --- | --- | ---: | ---: | ---: | ---: |
| Bright | Pan | 2.58 | 2.87 | 3.18 | 16.38 |
| Bright | Zoom | 2.82 | 4.29 | 9.63 | 16.38 |
| Bright | Rotate | 2.78 | 3.14 | 3.66 | 16.38 |
| Basic | Pan | 0.66 | 0.80 | 0.87 | 10.56 |
| Basic | Zoom | 0.73 | 1.78 | 3.40 | 10.56 |
| Basic | Rotate | 0.77 | 0.92 | 1.34 | 10.56 |
