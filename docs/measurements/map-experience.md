---
type: Measurement
title: Map experience baseline
status: stable
---

# Map experience baseline

This is the first measurement of the [map experience metrics](../issues/map-experience-metrics.md). In Tokyo, tiles appear within 0.5 s, but the last labels take 2.1 s on a fast connection and 9.4 s on a phone. Glyph downloads account for most of that time. In both cities, about half the labels shown on the way disappear again before the map settles.

## Reproduce

The [replay](map-experience.ts) runs `MapSession` in Node 26.13.0 against the Wasm build of [`57711de0`](https://github.com/MIERUNE/ml2drender/commit/57711de0f4d8833a5e1e6a902a49bf3ead74a079). Run it from the repository root. The first run downloads the style, tiles, sprites and glyphs into the given directory, and later runs work offline.

```sh
pnpm build:wasm
node docs/measurements/map-experience.ts target/map-experience
```

Pass `--filter 'phone berlin'` to select conditions, `--runs 9` to change the number of runs and `--json <file>` to keep the results. The full set took 81 s.

## Conditions

The style is OpenFreeMap Liberty at zoom 14, centered on Tokyo Station (139.7671, 35.6812) or central Berlin (13.3888, 52.517). Each run starts with an empty session.

| Profile | Size | Pixel ratio | Round trip | Bandwidth | CPU |
| --- | --- | ---: | ---: | ---: | ---: |
| Desktop | 1024 × 768 | 1 | 20 ms | 100 Mbps | ×1 |
| Phone | 390 × 844 | 2 | 80 ms | 20 Mbps | 4 times slower |

The replay draws at most once per 60 Hz frame and only after the session reports a change. Every response waits one round trip and then shares the bandwidth in request order. Response sizes are those sent over the network, with gzip where the server uses it. The slower CPU is emulated by stretching each Wasm call. After loading, the camera pans east for one second at 600 CSS px/s with one input per frame.

The style is parsed and the Wasm module compiled before the clock starts. The replay has no canvas, compositor or worker, and connections are already open, so a browser will be slower.

## Results

An Apple M4 Pro produced these medians of three runs on 2026-12-29. All runs of a condition ended with the same RGBA bytes. Labels come from a separate run with picking enabled and no CPU slowdown.

| Loading | Desktop Tokyo | Desktop Berlin | Phone Tokyo | Phone Berlin |
| --- | ---: | ---: | ---: | ---: |
| First Map Paint | 104 ms | 104 ms | 467 ms | 292 ms |
| Map Speed Index | 563 ms | 199 ms | 2,515 ms | 774 ms |
| Map Complete | 2,070 ms | 287 ms | 9,437 ms | 907 ms |
| Frame Overrun | 171 ms | 4 ms | 6,046 ms | 100 ms |
| Withdrawn Labels | 192 of 328 | 63 of 140 | 119 of 199 | 27 of 60 |
| Frames | 60 | 11 | 94 | 10 |
| Time in Wasm | 1,090 ms | 110 ms | 7,584 ms | 233 ms |
| Requests | 168 | 16 | 160 | 13 |
| Transferred | 24.5 MB | 2.4 MB | 22.9 MB | 1.7 MB |

| Dragging | Desktop Tokyo | Desktop Berlin | Phone Tokyo | Phone Berlin |
| --- | ---: | ---: | ---: | ---: |
| Pan Response (p95) | 51 ms | 12 ms | 134 ms | 93 ms |
| Frame Overrun | 22 ms | 0 ms | 630 ms | 451 ms |
| Release to Map Complete | 322 ms | 14 ms | 3,757 ms | 54 ms |

At these bandwidths, transferring the Tokyo resources alone takes 2.0 s on the desktop profile and 9.2 s on the phone. Only a smaller download can bring Map Complete much below that. Frame Overrun on the phone comes from redrawing as glyph ranges arrive, 94 frames in all. [Spacing out those redraws](#spacing-redraws-while-glyphs-arrive) reduces it without changing the final picture.

Most withdrawn labels are transit icons and road shields. They need no glyphs, so they are placed first and then give way to text with a higher priority. In Berlin, 63 of the 86 symbols in one frame were gone in the next.

## Stability

Other programs were running on the machine. Repeating the measurement gave these ranges. The phone profile multiplies any noise in Wasm time by four, so its Frame Overrun and Pan Response cannot show small changes. Compare two builds by alternating their runs on an idle machine.

| Range of medians | Desktop Tokyo | Desktop Berlin | Phone Tokyo | Phone Berlin |
| --- | ---: | ---: | ---: | ---: |
| Invocations | 2 | 2 | 2 | 4 |
| First Map Paint | 104–120 ms | 104 ms | 467–469 ms | 292–314 ms |
| Map Speed Index | 563 ms | 199–200 ms | 2,515–2,533 ms | 774–835 ms |
| Map Complete | 2,070–2,071 ms | 287–288 ms | 9,437–9,470 ms | 907–998 ms |
| Frame Overrun while loading | 171–178 ms | 4–6 ms | 6,046–6,367 ms | 100–219 ms |
| Pan Response | 50–51 ms | 12–13 ms | 134–195 ms | 93–257 ms |

Withdrawn Labels depends on the order in which responses arrive. It stayed within one label in every condition except phone Berlin, where one run gave 33 of 66.

## Spacing redraws while glyphs arrive

Each arriving glyph range used to trigger a redraw. The Wasm session now waits until 100 ms after the last draw, so ranges that arrive close together share one. Tiles, sprites and the last pending download still redraw at once, and any other draw also shows the glyphs that have arrived.

These are medians of runs that alternated between the baseline and the change, four per version on the desktop profile and three on the phone. The machine was busy, so the baseline differs from the table above.

| Loading Tokyo | Desktop before | Desktop after | Phone before | Phone after |
| --- | ---: | ---: | ---: | ---: |
| First Map Paint | 123 ms | 122 ms | 469 ms | 467 ms |
| Map Speed Index | 581 ms | 588 ms | 2,534 ms | 2,568 ms |
| Map Complete | 2,097 ms | 2,072 ms | 9,442 ms | 9,420 ms |
| Frame Overrun | 710 ms | 92 ms | 6,056 ms | 3,812 ms |
| Frames | 46 | 24 | 88 | 45 |
| Time in Wasm | 1,420 ms | 425 ms | 7,510 ms | 4,566 ms |

Map Speed Index rose by about 1% because some labels appear up to 100 ms later. Berlin needs only a few glyph ranges. Its frame count did not change, and alternating runs showed no consistent difference in time. Withdrawn Labels did not improve either, because the icons still appear before the text that displaces them. The [next section](#reserving-room-for-labels-that-wait-for-glyphs) addresses that.

## Reserving room for labels that wait for glyphs

A label without its glyphs used to take no part in placement, so icons and less important labels filled its place until the text arrived. The renderer now lays out missing glyphs with an estimated advance, a full em for ideographs and 13/24 em for other characters. The label takes part in placement but stays hidden, and queries do not return its text, until all its glyphs have arrived or failed. A label no longer appears with some of its characters missing. Styles with declared OpenType faces keep the previous behavior.

These are medians of three alternating runs against the version with spaced redraws.

| Loading | Desktop Tokyo | Desktop Berlin | Phone Tokyo | Phone Berlin |
| --- | ---: | ---: | ---: | ---: |
| Withdrawn Labels before | 188 of 326 | 63 of 140 | 117 of 197 | 27 of 60 |
| Withdrawn Labels after | 4 of 161 | 6 of 83 | 2 of 94 | 2 of 35 |
| Map Speed Index before | 588 ms | 199 ms | 2,555 ms | 779 ms |
| Map Speed Index after | 544 ms | 196 ms | 2,174 ms | 762 ms |
| Time in Wasm before | 411 ms | 113 ms | 4,270 ms | 283 ms |
| Time in Wasm after | 426 ms | 113 ms | 4,403 ms | 282 ms |

Map Complete did not change. Time in Wasm rose by about 3% in Tokyo. The remaining withdrawn labels were not traced. Later tiles and differences between the estimated and the real width can both cause them. One slow glyph range now hides every label that uses it until the range arrives or fails.
