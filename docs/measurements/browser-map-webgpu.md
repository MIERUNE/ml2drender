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

## Other edits

Edits that changed which features a tile has, or more than 24 rows, made the tiles they touched again. Now the tile keeps an empty slot for a removed feature and puts an added one behind the others. The fills, lines, points and labels made from it are patched, and the GPU gets only the changed parts, for up to 1,024 rows.

Milliseconds until the page has issued the drawing with WebGPU, as medians of 25 edits in two runs each, on the same canvas. Before is the version of `8b77bf11`, and the runs alternate (before, after, after, before). Every parcel has an edge and a highlight fill that depends on feature state, and with labels also its ID as text. All parcels are declared again for every edit.

| Parcels | Edit | Before | After | With labels, before | After |
| ---: | --- | ---: | ---: | ---: | ---: |
| 50,000 | Move 1 | 1.8–2.1 | 1.7–1.8 | 4.2–4.4 | 4.1–4.2 |
| | Move 10 | 3.8–3.9 | 4.7–4.9 | 6.6–6.9 | 7.0–7.3 |
| | Move 100 | 44.4–45.8 | 5.3–5.6 | 65.6–65.7 | 8.3–8.4 |
| | Move 1,000 | 61.1–62.8 | 17.8–18.1 | 88.7–89.0 | 23.2–23.3 |
| | Add 1 | 55.0–55.5 | 2.4–3.1 | 82.4–83.7 | 4.9–5.7 |
| | Remove 1 | 34.4–38.4 | 1.8–2.4 | 50.6–51.3 | 4.6–4.7 |
| | Change a property of 1 | 1.7–2.2 | 2.1 | 4.0–4.8 | 3.9–4.5 |
| | Highlight 1 | 0.8–1.4 | 1.0–1.5 | 2.8–3.1 | 2.7–3.3 |
| | Highlight 100 | 1.1 | 1.0–1.6 | 2.3–2.5 | 2.3–3.2 |
| 2,000 | Move 100 | 5.8–6.6 | 3.7–4.2 | 14.5–14.9 | 6.2–6.6 |
| | Move 1,000 | 10.4–10.7 | 8.4–8.6 | 21.2–21.5 | 13.4–13.5 |
| | Add 1 | 4.3 | 1.8–2.7 | 11.0–11.6 | 2.3 |
| | Remove 1 | 2.8–3.8 | 1.8–2.9 | 5.9–7.1 | 1.3–2.1 |

The other edits of 2,000 parcels took 0.8–2.4 ms in both versions. Differences of about 1 ms are within the variation between runs: moving 10 of 50,000 parcels looked slower in this table, but three more runs of 60 edits each gave 4.2–4.4 ms before and 4.2–4.8 ms after.

Some frames still take longer. When 100 of 50,000 parcels moved, the 95th percentile fell from 47.4–48.2 to 19.5–23.9 ms, and for 1,000 from 72.6–81.8 to 31.7–32.4 ms. A parcel that enters a tile between others makes that tile again, because features are drawn in source order.

## Globes

Sessions drew globes on the CPU until the camera of the WebGPU frame, `project` and the hits agreed. They now use the GPU, also in the transition to a flat map. The scene has parcels with edges all over the world between 70 degrees south and north, at zoom 2.2, on the same canvas. Milliseconds from `map.update()` until the page has issued the drawing, as the range of the medians of four runs. Other programs were running too, so compare the columns and not these numbers with the tables above.

| Parcels | Change | CPU | WebGPU | CPU, complete | WebGPU, complete |
| ---: | --- | ---: | ---: | ---: | ---: |
| 50,000 | Pan | 287.2–293.3 | 6.4–6.6 | 287.7–292.7 | 12.3–15.8 |
| | Zoom by 0.02 | 263.3–268.6 | 7.5–8.0 | | |
| | Move a corner | 228.4–245.6 | 4.0–4.3 | 230.9–245.4 | 10.4–13.2 |
| 2,000 | Pan | 47.0–54.4 | 6.4–7.6 | 54.1–58.3 | 11.3–13.3 |
| | Zoom by 0.02 | 46.1–52.4 | 7.6–9.2 | | |
| | Move a corner | 32.7–36.0 | 0.9–1.5 | 35.9–39.9 | 5.7–7.1 |

With one edit for each display refresh, 50,000 parcels showed 60–61 frames per second instead of 4, and 2,000 parcels 60–61 instead of 29–33.

- **Edits:** the first version took 35.6–35.8 ms for a corner of 50,000 parcels, when the one above took 4.8–4.9 on a busier machine. The hits of a globe are bent for its camera, and an edit bent those of the whole tile again for the one feature it needed. [Only the changed features](../../crates/core/src/render/line/query.rs) are bent now, for the CPU as well. The tile needs more than 256 features, as [patches](fill-bucket-patches.md) do.
- **The first edit:** it took 127–131 ms when it came 0.3 seconds after a zoom, because the worker was still building the hits of all 50,000 parcels. After a second it took about 20 ms.
- **Pans and zooms:** profiles of pans that took 7.5 ms show about 6 ms in `Warp::build`, whatever the number of parcels. It finds the place on the map of points all over the output, which the CPU needs to draw pixels and WebGPU only for the area and detail of the view. That is left as it is.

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

The test also compares globes, the transition to a flat map, both sides of the antimeridian, a pole and the atmosphere. Feature queries agreed in every view, and small dots on the map were within 0.15 pixels of where `project` puts them, or 0.7 where the horizon cuts a dot. Thin lines near the horizon differ in single pixels of their soft edges: up to 442 of 262,144 pixels had no similar color within a pixel. At the start of a transition the background of the CPU goes on beyond the edge of the map, which WebGPU does not repeat.

The comparison found dark spots in translucent lines on globes with WebGPU. Lines are cut along a grid to follow the sphere, and a cut next to a corner left a piece shorter than the inside of the join, which was drawn twice. Lines now have no cut within an eighth of a cell, or 16 CSS pixels, of a corner. At zoom 10 and 11, pixels that differ by more than 24 went from 419 and 264 to 0 and 4.

## Not measured

Phones, integrated GPUs on other systems, and browsers other than Chrome.

## Reproduction

```sh
pnpm build:wasm && pnpm --filter demo-webgpu-prototype build:wasm
cd examples/webgpu-prototype
node measure-browser-map.mjs
node measure-browser-map.mjs globe
node measure-edits.mjs
node measure-browser-map.mjs https://tiles.openfreemap.org/styles/liberty
node --test tests/browser-map.test.ts
```
