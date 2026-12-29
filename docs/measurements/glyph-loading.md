---
type: Measurement
title: Ways to load Japanese glyphs in Chrome
status: stable
---

# Ways to load Japanese glyphs in Chrome

Glyph ranges account for most of the time and traffic of a cold Tokyo view. Drawing the characters with the device's fonts, or downloading just the characters in view, completes the map in about 0.5 s instead of 2.0 s on a fast connection and 1.7 s instead of 9.4 s on a phone profile. This report compares the options and does not change any default.

## Options

| Name | Setting | Glyphs |
| --- | --- | --- |
| Ranges | Default | PBF files of 256 characters each |
| Device fonts | `localIdeographFontFamily: 'sans-serif'` | The browser draws Chinese, Japanese and Korean characters. Others come from range files. |
| Characters | `loadGlyphs` | A server returns the missing characters of each draw |

## Results

The [metrics](../issues/map-experience-metrics.md), network model, Liberty style, Tokyo view and recorded responses are those of the [map experience baseline](map-experience.md). These are medians of five runs in headless Chrome 159.0.8154.113 on an Apple M4 Pro, with the revision of [`2962117f`](https://github.com/MIERUNE/ml2drender/commit/2962117f0349c3183456581ff366a3cea860281b). The options take turns, and each run loads a new page.

| Desktop | Ranges | Device fonts | Characters |
| --- | ---: | ---: | ---: |
| First Map Paint | 92 ms | 138 ms | 84 ms |
| Map Speed Index | 511 ms | 357 ms | 352 ms |
| Map Complete | 2,032 ms | 461 ms | 469 ms |
| Longest frame | 33 ms | 48 ms | 31 ms |
| Requests | 168 | 18 | 21 |
| Transferred | 24.5 MB | 4.3 MB | 4.6 MB |
| Complete after moving 600 px | 1,074 ms | 207 ms | 232 ms |

| Phone | Ranges | Device fonts | Characters |
| --- | ---: | ---: | ---: |
| First Map Paint | 446 ms | 648 ms | 447 ms |
| Map Speed Index | 2,134 ms | 1,255 ms | 1,252 ms |
| Map Complete | 9,389 ms | 1,681 ms | 1,720 ms |
| Longest frame | 136 ms | 219 ms | 139 ms |
| Requests | 160 | 15 | 15 |
| Transferred | 22.9 MB | 3.4 MB | 3.5 MB |
| Complete after moving 600 px | 4,186 ms | 670 ms | 663 ms |

Map Complete stayed within 5% of its median in every run.

Drawing with device fonts happens before the first tiles appear, which delays First Map Paint by about 50 ms on the desktop and 200 ms on the phone. It runs on the thread of the session, here the main thread.

The final pictures of Ranges and Characters are identical. With device fonts the shapes differ slightly on this Mac, and italic styles slant the characters. [An earlier report](local-ideographs.md) covers appearance and drawing cost.

## Comparison with the Node replay

With Ranges, the Node replay gave a Map Speed Index of 543 ms and a Map Complete of 2,071 ms on the desktop profile, and 2,151 and 9,400 ms on the phone. Chrome was within 7% and 2% of them. The replay is therefore a reasonable guide for these two metrics when the network dominates.

## Limits

- The network is simulated inside the page. There is no connection setup, HTTP cache or loss.
- The glyph server for Characters cuts its answers from the recorded ranges and compresses them with gzip. Its work counts toward the round trip, so a server slower than that would add time.
- The phone profile is this Mac with Chrome's CPU throttling at 4×, with the fonts of the Mac.
- The times end when the pixels have been written to the canvas, before the browser composites the page.

## Reproduce

Record the responses with the baseline script first, then run [the comparison](glyph-loading/run.ts). It serves [the page](glyph-loading/page.ts) on localhost, prints the median, minimum and maximum of each value and writes a picture of each option. `CHROME_PATH` selects another browser. Both profiles take about two minutes. Use `--filter phone` for one.

```sh
pnpm install && pnpm build:wasm
node docs/measurements/map-experience.ts target/map-experience --runs 1
node docs/measurements/glyph-loading/run.ts target/map-experience target/glyph-loading
```
