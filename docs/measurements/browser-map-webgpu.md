---
type: Measurement
title: Browser maps on CPU and WebGPU
status: stable
---

# Browser maps on CPU and WebGPU

`createBrowserMap` with `renderer: 'webgpu'` prepares frames in the same worker as the CPU renderer, draws them on an offscreen canvas and transfers an `ImageBitmap` to the page. This compares both renderers of one build, based on `125439c0` without the readback described below, through the public API.

## Time from an update to its frame

Milliseconds from `map.update()` until the page has issued the drawing of the new frame, as medians of 40 changes. Two runs of each renderer alternate (CPU, WebGPU, WebGPU, CPU), and a range shows both. "Complete" also waits until a pixel of the canvas can be read, so it includes the work of the GPU. The canvas has 2880 × 1800 pixels. Measured on an Apple silicon Mac in Chrome with feature queries on.

| Scene | Change | CPU | WebGPU | CPU, complete | WebGPU, complete |
| --- | --- | ---: | ---: | ---: | ---: |
| OpenFreeMap Liberty, Tokyo, z14 | Pan | 64.7–65.1 | 4.4–4.5 | 68.9–69.8 | 14.6–15.7 |
| | Zoom by 0.02 | 37.4–38.4 | 4.2–4.5 | | |
| 50,000 parcels with edges | Pan | 79.3–87.5 | 0.8–0.9 | 84.0–91.7 | 8.0–8.5 |
| | Zoom by 0.02 | 48.4–51.3 | 0.8–0.9 | | |
| | Move a corner | 35.2–37.0 | 2.2 | 41.3–41.9 | 9.3–9.4 |
| 2,000 parcels with edges | Pan | 16.2–17.1 | 0.8–0.9 | 21.8–22.3 | 6.4–9.5 |
| | Zoom by 0.02 | 14.8–15.1 | 0.7–0.8 | | |
| | Move a corner | 8.9–9.2 | 1.1–1.3 | 12.1–14.4 | 7.0–7.2 |

With one change for each display refresh, as during a drag, this many frames showed per second on a 60 Hz display. Parcels were edited, and Liberty was panned.

| Scene | CPU | WebGPU |
| --- | ---: | ---: |
| OpenFreeMap Liberty | 15–16 | 61 |
| 50,000 parcels | 26–27 | 61 |
| 2,000 parcels | 60–61 | 60–61 |

## The first edit

The first edits of a large source took longer than later ones, which shows as a hitch when a drag starts. Two costs came together:

- The tiles did not record which feature each part came from, so the first edit made the tiles it touched again, with their geometry. The renderer now finds those rows in the original collection and [patches the tile](fill-bucket-patches.md) from the first edit on.
- Drawing leaves out the hits for feature queries, and an edit has to build those of the frame on screen first. The worker now builds them once a frame has stayed for 0.2 seconds. This also saves the first query the wait. An edit within that time still pays for them. So does a map with `execution: 'main'`, where the work would block the page.

Milliseconds until the page has issued the drawing, for the same canvas and for 40 edits after a pause, in two runs each. The first edit also includes finding the change in the declared collection for the first time.

| Scene | Renderer | First edit, before | After | 95th percentile, before | After |
| --- | --- | ---: | ---: | ---: | ---: |
| 50,000 parcels | WebGPU | 69.3–71.2 | 12.3–14.1 | 17.5–18.4 | 3.3–3.6 |
| | CPU | 133.3–146.4 | 105.7–150.2 | 39.1–45.9 | 35.0–44.6 |
| 2,000 parcels | WebGPU | 8.8–10.8 | 4.7–5.1 | 3.3 | 1.5–3.4 |
| | CPU | 25.8–29.6 | 20.7–22.2 | 10.1–14.9 | 8.6–10.9 |

On the CPU, drawing the whole view takes most of the first edit, and the runs at 50,000 parcels are too far apart to show a difference.

## Reading pictures back

Up to `125439c0`, the worker read every WebGPU picture back from the GPU before sending it. It only needed to know whether the frame was still fading, but asked the `image` of the frame, which waits for the GPU and copies all pixels. The [full record of that version](https://github.com/MIERUNE/ml2drender/blob/125439c0/docs/measurements/browser-map-webgpu.md) has 10.9–11.7 ms for an edit of 2,000 parcels, slower than the CPU, and 13.9–14.0 ms for a pan of 50,000.

The wait also kept the worker from running ahead of the GPU. Without it, the GPU does not fall behind: when 50,000 parcels were edited and panned for 2.5 seconds as fast as frames showed, or about 200 times per second, the time from submitting a frame to its completion stayed at 14–15 ms.

## First frame and memory

The first frame came 71–236 ms later with WebGPU, from a local server. That excludes the download of the larger module, which has 2.37 MB instead of 1.88 MB after gzip.

| Scene | Chrome's page process, CPU | WebGPU | GPU process, CPU | WebGPU |
| --- | ---: | ---: | ---: | ---: |
| OpenFreeMap Liberty | 661–667 MiB | 730–772 MiB | 195–197 MiB | 230–241 MiB |
| 50,000 parcels | 789–918 MiB | 773–774 MiB | 167–184 MiB | 211 MiB |
| 2,000 parcels | 480–494 MiB | 346 MiB | 187–208 MiB | 156–157 MiB |

These are resident sizes of whole processes after the changes, including garbage not yet collected. They can miss memory that the driver holds.

## Differences in the picture

[The test](../../examples/webgpu-prototype/tests/browser-map.test.ts) shows the same 512 × 512 map with both renderers through edits, pans, a zoom with a turn, feature states, a change to a plane rectangular CRS and back. Outside that CRS at most 12 pixels differed by more than 2 of 255. In it, 8,269 pixels along line edges did, of which 6 by more than 24. Feature queries at eight points agreed in every state.

## Not measured

Phones, integrated GPUs on other systems, and browsers other than Chrome.

## Reproduction

```sh
pnpm build:wasm && pnpm --filter demo-webgpu-prototype build:wasm
cd examples/webgpu-prototype
node measure-browser-map.mjs
node measure-browser-map.mjs https://tiles.openfreemap.org/styles/liberty
node --test tests/browser-map.test.ts
```
