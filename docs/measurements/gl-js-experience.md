---
type: Measurement
title: Loading and moving a map compared with MapLibre GL JS
status: stable
---

# Loading and moving a map compared with MapLibre GL JS

In the same Chrome with a GPU, ml2drender shows the first tiles in 43% to 63% of the time GL JS takes, and completes the map 4% to 14% sooner. Once loaded, both follow a drag at about 60 frames per second on the desktop. On a phone profile GL JS stays near 60 while ml2drender drops to 23 to 50, and zooming out is its weakest point. Without a GPU, ml2drender hardly changes while GL JS lags about 0.1 s behind the pointer.

These times start after the code of either library has been downloaded. ml2drender's is about four times as large, which matters on a [first visit](#first-visit).

## Conditions

The style, places, network model and recorded responses are those of the [map experience baseline](map-experience.md), and the metrics are defined in the [issue](../issues/map-experience-metrics.md). The differences are:

- `createBrowserMap` draws in its worker and GL JS in its usual workers and WebGL context, both with default options apart from `inertia: false` in ml2drender and `attributionControl: false` in GL JS. Both draw Chinese, Japanese and Korean characters with the fonts of the device.
- The clock starts when the map is created, so it includes starting workers, compiling the Wasm and creating the WebGL context.
- Liberty's 3D buildings are left out, because this version of ml2drender skips them.
- A time ends when the picture is ready. For GL JS that is when a WebGL fence reports that the GPU has finished. Drawing the finished canvas on the page is not included for either.
- The phone profile pauses the page's process so that it runs a quarter of the time. This slows workers as much as the main thread. Chrome's own CPU throttling only reaches the main thread. The measured slowdown was 3.7 to 3.8. The GPU is not slowed down, which favors GL JS.

After loading, the mouse drags the map 600 px in one second. Then the zoom rises by 1.5 and falls by 2.5, one second each, set from the same mouse events. The map comes to rest after every movement.

ml2drender is at [`55e1f1af`](https://github.com/MIERUNE/ml2drender/commit/55e1f1af151dc465c7004df4fe1822484334ea53) and GL JS is 6.22.0, in headless Chrome 159.0.8154.113 on an Apple M4 Pro with macOS 26.3, on 2026-12-31. The values are medians of five runs in which the libraries took turns. No other build or benchmark was running. With pixelmatch, the loaded pictures of the two libraries differ in 4 and 25 pixels in Berlin and in less than 1% of the pixels in Tokyo, where some labels sit slightly apart.

## Loading

| | Desktop Tokyo | Desktop Berlin | Phone Tokyo | Phone Berlin |
| --- | ---: | ---: | ---: | ---: |
| First Map Paint, ml2drender | 261 ms | 151 ms | 1,224 ms | 567 ms |
| First Map Paint, GL JS | 501 ms | 350 ms | 1,939 ms | 1,184 ms |
| Map Speed Index, ml2drender | 458 ms | 230 ms | 1,793 ms | 944 ms |
| Map Speed Index, GL JS | 547 ms | 365 ms | 2,006 ms | 1,241 ms |
| Map Complete, ml2drender | 504 ms | 325 ms | 2,023 ms | 1,089 ms |
| Map Complete, GL JS | 584 ms | 373 ms | 2,103 ms | 1,243 ms |
| Main thread blocked, ml2drender | 0 ms | 0 ms | 0 ms | 0 ms |
| Main thread blocked, GL JS | 76 ms | 27 ms | 741 ms | 259 ms |
| Withdrawn Labels, ml2drender | 2 of 155 | 6 of 81 | 1 of 90 | 2 of 35 |
| Withdrawn Labels, GL JS | 7 of 158 | 1 of 76 | 3 of 91 | 1 of 34 |

ml2drender shows shapes before their labels. GL JS shows a tile only with its labels, so its first picture is nearly complete. "Main thread blocked" is the time by which display refreshes of the page came late.

## Moving

Response is the 95th percentile of the time from an input to a frame at that position or a later one. Positions counts the different positions shown during the second of movement, out of 60 inputs.

| | Desktop Tokyo | Desktop Berlin | Phone Tokyo | Phone Berlin |
| --- | ---: | ---: | ---: | ---: |
| Drag response, ml2drender | 28 ms | 16 ms | 94 ms | 77 ms |
| Drag response, GL JS | 23 ms | 21 ms | 37 ms | 24 ms |
| Zoom in response, ml2drender | 31 ms | 27 ms | 126 ms | 75 ms |
| Zoom in response, GL JS | 23 ms | 23 ms | 33 ms | 31 ms |
| Zoom out response, ml2drender | 60 ms | 32 ms | 260 ms | 111 ms |
| Zoom out response, GL JS | 20 ms | 18 ms | 29 ms | 33 ms |
| Drag positions, ml2drender | 60 | 60 | 45 | 50 |
| Drag positions, GL JS | 58 | 61 | 58 | 61 |
| Zoom in positions, ml2drender | 60 | 60 | 28 | 37 |
| Zoom in positions, GL JS | 60 | 60 | 58 | 57 |
| Zoom out positions, ml2drender | 52 | 60 | 23 | 27 |
| Zoom out positions, GL JS | 60 | 60 | 58 | 58 |

While zooming on the phone, ml2drender may also draw at a lower resolution to keep up. After the movement ends, GL JS takes 170 to 700 ms to reach its final picture, which includes its label fade of 300 ms. ml2drender has no fade by default and takes up to 290 ms.

## Without a GPU

Chrome can run WebGL on the CPU with SwiftShader. These are medians of three runs of the desktop profile.

| | Tokyo, ml2drender | Tokyo, GL JS | Berlin, ml2drender | Berlin, GL JS |
| --- | ---: | ---: | ---: | ---: |
| First Map Paint | 199 ms | 1,117 ms | 120 ms | 793 ms |
| Map Complete | 467 ms | 1,117 ms | 289 ms | 820 ms |
| Drag response | 21 ms | 149 ms | 16 ms | 113 ms |
| Drag positions | 60 | 37 | 60 | 47 |
| Zoom out response | 37 ms | 130 ms | 23 ms | 120 ms |

During the drag, Chrome's GPU process with SwiftShader used more than twenty times the CPU time of ml2drender's whole page, spread over the twelve cores of this machine. A computer with fewer cores would show a larger difference. ml2drender is faster here than in the tables above. The cause was not examined, so compare only within a table.

## First visit

| Download | gzip | Brotli | gzip at 20 Mbps |
| --- | ---: | ---: | ---: |
| ml2drender (Wasm and JavaScript) | 2.03 MB | 1.48 MB | 0.81 s |
| GL JS (page and worker) | 0.46 MB | 0.38 MB | 0.18 s |

On the phone profile, this difference of about 0.6 s cancels most of the earlier First Map Paint in Tokyo and all of it in Berlin. A cached visit does not pay it. These times are calculated from the sizes and were not measured.

## Limits

- The phone profile is this Mac with a slower CPU. Its GPU, memory and fonts are still those of the Mac, so results on a real phone will differ.
- The network is simulated on the page's main thread, for both libraries. In a separate check without delays, GL JS completed in 370 to 394 ms this way and in 373 to 414 ms over plain HTTP.
- The fence is checked with timers, which can add up to about 4 ms to the times of GL JS.
- Zooming sets the camera directly and does not use the wheel or pinch handling of either library.
- Only one style was measured.

## Reproduce

[The runner](gl-js-experience/run.ts) serves [the page](gl-js-experience/page.ts) on localhost and starts [a helper](gl-js-experience/slow.ts) that slows down the phone profile. It downloads missing responses once and then works offline. It uses the installed Google Chrome, or the one in `CHROME_PATH`, and stops if WebGL does not run on the expected renderer. Each condition takes about two minutes. Close other programs first.

```sh
pnpm install && pnpm build:wasm
node docs/measurements/gl-js-experience/run.ts target/map-experience --filter 'desktop tokyo' --pictures target/gl-js-experience
node docs/measurements/gl-js-experience/run.ts target/map-experience --filter desktop --software --runs 3
```

It prints the median, minimum and maximum of each value. `--json <file>` keeps them.
