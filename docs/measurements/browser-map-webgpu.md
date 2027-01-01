---
type: Measurement
title: Browser maps on CPU and WebGPU
status: stable
---

# Browser maps on CPU and WebGPU

`createBrowserMap` with `renderer: 'webgpu'` prepares frames in the same worker as the CPU renderer, draws them on an offscreen canvas and transfers an `ImageBitmap` to the page. This compares both renderers of one build, based on `45823e88`, through the public API.

## Time from an update to its frame

Milliseconds from `map.update()` until the page has issued the drawing of the new frame, as medians of 40 changes, with the 95th percentile in parentheses. Two runs of each renderer alternate (CPU, WebGPU, WebGPU, CPU), and a range shows both. The canvas has 2880 × 1800 pixels. Measured on an Apple silicon Mac in Chrome with feature queries on.

| Scene | Change | CPU | WebGPU |
| --- | --- | ---: | ---: |
| OpenFreeMap Liberty, Tokyo, z14 | Pan | 57.2–64.7 (72) | 19.1–22.4 (28) |
| | Zoom by 0.02 | 32.5–36.0 (60) | 18.0–19.8 (27) |
| 50,000 parcels with edges | Pan | 71.3–71.7 (73) | 13.9–14.0 (18) |
| | Zoom by 0.02 | 41.9–42.2 (70) | 13.6–13.9 (22) |
| | Move a corner | 30.8–31.8 (40) | 14.4–14.5 (26) |
| 2,000 parcels with edges | Pan | 15.4–15.6 (18) | 10.3–10.7 (13) |
| | Zoom by 0.02 | 12.6–13.2 (16) | 10.1–10.6 (12) |
| | Move a corner | 7.3–7.6 (10) | 10.9–11.7 (12) |

WebGPU times exclude what the GPU still does after the page has issued the drawing. They include waiting for the animation frame that starts a draw.

A small edit of a small map is slower with WebGPU. The CPU repaints only the changed rectangle, while WebGPU draws the whole view and hands over a picture.

## First frame and memory

The first frame came 74–107 ms later with WebGPU, from a local server. That excludes the download of the larger module, which has 2.37 MB instead of 1.88 MB after gzip.

| Scene | Chrome's page process, CPU | WebGPU | GPU process, CPU | WebGPU |
| --- | ---: | ---: | ---: | ---: |
| OpenFreeMap Liberty | 594–605 MiB | 698–767 MiB | 159 MiB | 224–227 MiB |
| 50,000 parcels | 711–712 MiB | 1,055–1,196 MiB | 124 MiB | 190 MiB |
| 2,000 parcels | 501–522 MiB | 620–621 MiB | 144–164 MiB | 179 MiB |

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
