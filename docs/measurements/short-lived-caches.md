---
type: Measurement
title: Caches for short-lived renderers on random city tiles
status: stable
---

# Caches for short-lived renderers on random city tiles

A shared cache with `loadGlyphs` asks for exactly the characters that a careful host-side cache would, so it can replace one without extra requests. It adds two savings such a host cannot make: compiled styles and decoded sprite sheets. Together they cut the mean time per draw by 12% over 200 draws. Sharing sprite sheets matters most for memory. With eight overlapping draws, linear memory peaked at 33 MiB instead of 49 MiB.

## Setup

Each sequence has 200 tiles of 512 CSS pixels, drawn from a fixed seed: one of eight Japanese cities, a point within 0.3° of it, z14, 15 or 16, one of three styles that share glyphs and sprites (175 layers, with hillshade), and a pixel ratio of 1 or 2. There are four sequences. Every run is a new process with empty caches and code that has not been optimized yet, like a new isolate. Every draw creates a renderer with `ttlMs: 0` and disposes it.

| Variant | Kept between draws |
| --- | --- |
| None | Nothing. Whole glyph ranges through `loadResource` |
| Host | Encoded glyphs by character in JavaScript, evicting ranges beyond 8 MiB. Parsed again for each draw |
| Glyphs | Decoded glyphs in `createCache`, with `loadGlyphs` |
| Glyphs and styles | Also compiled styles |
| All | Also decoded sprite sheets |

All variants use the same Wasm build and drew identical images in all sequences, with and without overlap. Host, Glyphs and later variants receive answers cut down to the characters asked for. Times include initialization, drawing and the host's cache, but not the work of the simulated server, file reads, encoding or any network delay.

## Time by age of the instance

Mean milliseconds per draw over the first *n* draws, averaged over the four sequences.

| Variant | 1 | 5 | 10 | 50 | 200 | Median | p95 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| None | 71.9 | 37.5 | 31.4 | 25.5 | 23.8 | 19.0 | 46.3 |
| Host | 71.7 | 37.2 | 31.1 | 25.1 | 23.5 | 18.6 | 45.6 |
| Glyphs | 71.6 | 36.9 | 30.7 | 24.8 | 23.3 | 18.3 | 45.4 |
| Glyphs and styles | 70.8 | 35.7 | 29.0 | 22.9 | 21.3 | 16.3 | 43.4 |
| All | 70.7 | 35.2 | 28.5 | 22.2 | 20.6 | 15.8 | 42.6 |

The first value has only four samples, and the early ones are dominated by code that is still being compiled. All was faster than Host in each of the four sequences over 200 draws (by 2.7 to 3.4 ms).

## Requests

Share of the first *n* draws that waited for glyphs at least once.

| Variant | 1 | 5 | 10 | 50 | 200 | Draws 101–200 | Glyph KB per draw |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| None | 75% | 80% | 82% | 78% | 74% | 75% | 5912 |
| Host and all shared variants | 75% | 80% | 82% | 74% | 61% | 57% | 7.9 |

Sharing reduces the bytes to almost nothing but not the number of waits: a draw needs about 11 new characters on average, and one is enough to wait. Scattered tiles keep finding new place names. Replays of neighbouring tiles, such as [the Tokyo one](style-cache.md), hit far more often and should not be used to predict this.

Without shared sprites each draw loads an index and an image. A host that keeps their bytes avoids the request but not the decoding.

### Without a service that cuts out characters

The shared variants above use `loadGlyphs`, which needs such a service. A shared cache also saves most of the traffic with the usual range files. These are 43 neighbouring tiles of Liberty in central Tokyo at z14, 512 CSS pixels at 2×, drawn one after another from recorded OpenFreeMap responses. Sizes are not compressed.

| Glyphs from | Kept between draws | Requests | Glyphs, MB | Everything, MB |
| --- | --- | ---: | ---: | ---: |
| Ranges | Style only | 4,198 | 786.9 | 814.0 |
| | Shared cache, 8 MiB of glyphs | 838 | 147.0 | 167.9 |
| | Everything, one renderer | 783 | 145.9 | 166.1 |
| `loadGlyphs` | Style only | 215 | 10.2 | 37.3 |
| | Shared cache, 8 MiB of glyphs | 130 | 1.0 | 22.0 |
| | Everything, one renderer | 88 | 1.0 | 21.2 |

The first tile downloaded 24 MB of ranges in every case. With the shared cache the last ten together needed 7.7 MB. Scattered tiles gain less, as the table above shows for waits. All images were identical.

## Memory with overlapping draws

Wasm linear memory in MiB after 200 draws, as the mean and maximum of the four sequences. It never shrinks, so this is the peak. Overlapping runs add 1 to 10 ms of delay to every request.

| Variant | 1 at a time | 4 | 8 |
| --- | ---: | ---: | ---: |
| None | 20.9 / 21.4 | 37.8 / 39.5 | 55.1 / 56.5 |
| Host | 21.1 / 21.9 | 37.0 / 39.9 | 49.0 / 52.9 |
| Glyphs | 23.5 / 25.1 | 38.3 / 40.4 | 50.6 / 53.1 |
| Glyphs and styles | 25.1 / 25.7 | 37.4 / 40.0 | 49.5 / 52.3 |
| All | 26.3 / 26.9 | 29.8 / 30.6 | 32.6 / 33.6 |

One at a time, the caches cost about 5 MiB. They held 10.6 MiB by their own estimate: 5.7 MiB of sprite sheets, 2.7 MiB of styles and 2.2 MiB of glyphs. With overlap every renderer otherwise decodes a sheet of its own (4 MB at 2×), which outweighs that. JavaScript memory is not included. Host held 1.5 MiB of encoded glyphs there.

## Reserving the output early

A renderer can claim the memory of its output before it decodes tiles, which keeps the decoded data from splitting the space of the previous image. A 512 px tile at 2× needs 4 MiB. On a heap shared by several renderers that memory stays occupied while others load and draw. We compared three rules on 2026-12-26. Values are peak Wasm linear memory in MiB. The city tiles use the sequences above with all caches, 100 draws each and a simulated delay per tile and glyph batch (lognormal, median 50 ms), as mean and maximum of the sequences.

| Case | New renderers never reserve | One reservation per heap | Only a lone renderer reserves |
| --- | ---: | ---: | ---: |
| Bright, 20 tiles, new renderer each | 5.8 | 4.8 | 4.8 |
| Bright, LAEA, margin 64 | 6.8 | 5.7 | 5.7 |
| City tiles, 1 at a time (2 sequences) | 25.2 / 25.9 | 24.9 / 25.2 | 24.9 / 25.2 |
| City tiles, 4 overlapping (4 sequences) | 27.3 / 28.0 | 31.2 / 31.9 | 27.2 / 27.9 |
| City tiles, 8 overlapping (4 sequences) | 30.8 / 32.3 | 34.9 / 36.1 | 31.2 / 32.2 |

The first two rows are cases of `pnpm bench`, which draws one tile at a time. They alone would have favored one reservation per heap. That rule passes the reservation to the next waiting renderer as soon as one finishes, so 4 MiB stays taken throughout an overlapping run. The renderer now counts its live siblings and reserves only while it is alone (`bcf15f0`). Images matched across the three rules.

The LAEA difference depends on where allocations happen to fall. Of ten combinations of size and margin, only margins 56 and 64 at 256 px changed. The count applies to Wasm only. A native host can drop a renderer on another thread, where a thread-local count or flag would go wrong. `tests/shared-instance.ts` checks that waiting renderers hold no output. The driver with simulated delays is not checked in.

## Characters loaded ahead of time

One new character is enough to wait, so keeping the most frequent ones does little. A broad set does more. The same sequences ran with `overlapGlyphs`, shared caches and a simulated lognormal delay per request (median 50 ms). In the second variant, a background request that takes 300 ms brings the characters of JIS X 0208 level 1 and its non-kanji rows for both fonts, and `preloadGlyphs` adds them 512 at a time. All images were identical.

| | Without | Preloaded |
| --- | ---: | ---: |
| Draws that waited for glyphs | 61% | 26% |
| Mean draw over 5 / 10 / 50 / 200 (ms) | 147.1 / 134.5 / 132.2 / 128.8 | 132.7 / 117.9 / 115.1 / 113.0 |
| Mean draw over 200, eight at a time (ms) | 220.9 | 214.6 |
| Linear memory, one / eight at a time (MiB) | 26.3 / 33.0 | 32.2 / 37.5 |
| Glyph responses over 200 draws (MB) | 1.6 | 5.4 + 0.2 |

Decoding took about 3 ms in total. The first draw did not benefit, and the time saved by the tenth ranged from 40 to 294 ms. In traffic it does not pay off within 200 draws. The set fits in the default `glyphBytes` of 8 MiB with little room left. An instance that lives for a few draws only pays for the download.

## Limits

This is one machine (macOS arm64, Node 26.13.0) and one family of styles with a common sprite. Styles with separate sprites need a larger `spriteBytes`: the 8 MiB default holds one pair of these sheets. CPU time and isolate lifetime on a deployed service still have to be measured there. Fetching glyphs earlier, in parallel with other work, is a separate problem that no cache of this kind solves.

## Reproduction

For the 43 tiles in Tokyo, fill a directory with [overlap-default.ts](overlap-default.md#reproduce) and run `node docs/measurements/tile-glyph-traffic.ts <directory>`.

[The replay](short-lived-caches/replay.ts) reads `data/{streets,gray,dark}.json` from a snapshot directory. `--fetch` fills its `cache/` from the URLs in the styles. The snapshot is not included. [The samples](short-lived-caches/results.jsonl) have one line per run.

```sh
node docs/measurements/short-lived-caches/replay.ts /path/to/snapshot none 1 1 --fetch
node docs/measurements/short-lived-caches/replay.ts /path/to/snapshot glyphs+styles+sprites 1 1
node docs/measurements/short-lived-caches/replay.ts /path/to/snapshot host 1 8
```
