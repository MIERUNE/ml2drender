---
type: Measurement
title: Which draws should overlap glyph requests by default
status: stable
---

# Which draws should overlap glyph requests by default

`overlapGlyphs` is on by default for Web Mercator tiles without a margin and off for every other draw. Such a tile needs one tile of each vector source, so its glyphs can be requested early at little cost. Views, tiles with a margin and projected tiles need several vector tiles. Each arrival scans the labels again, and with zero TTL the early glyph responses can exceed the 1 MiB that a draw keeps, so that some are requested twice.

## Results

Change from `overlapGlyphs: false` to `true`. Each range covers glyph range URLs and `loadGlyphs`, with and without a kept cache.

| Scene | In progress | Time for all draws | CPU time | Wasm memory, MiB |
| --- | ---: | ---: | ---: | ---: |
| Tile, with and without elevation | 1 | −6 to −33% | −2 to +9% | −1.9 to +1.1 |
| | 8 | −1 to −10% | −2 to +5% | −3.0 to +2.4 |
| | 32 | −2 to −8% | −1 to +6% | −0.1 to +1.2 |
| View, 1024 × 768 | 1 | −1 to −24% | +37 to +41% | −0.7 to +2.9 |
| | 8 and 32 | −2 to +10% | +12 to +25% | −2.0 to +12.4 |
| Tile with a 64 px margin | 1 | −4 to −34% | +41 to +56% | −1.1 to +1.5 |
| | 8 and 32 | −10 to +10% | +6 to +23% | −11.5 to +11.1 |
| Projected tile, UTM 54N | 1 | −1 to −28% | +2 to +17% | 0 to +0.8 |
| | 8 and 32 | −11 to +5% | +6 to +14% | −2.0 to +7.9 |

All pictures were identical. Among single draws, the largest savings came with zero TTL (21 to 33% for tiles), where each draw also loads the TileJSON and the sprite. With glyph ranges and zero TTL, single views made 20% more requests, tiles with a margin 21% and projected tiles 17%. Tiles without a margin made no more when drawn singly. With eight in progress, the median draw of a tile was sometimes slower (230 to 271 ms in the worst case) while the 95th percentile fell by 2 to 16%. Without latency, single draws differed by at most 4% in total time.

## Node package

The Node package applies the same rule to its tiles. It has no option to change it. The same 43 tiles with glyph range URLs, before and after:

| Cache | In progress | Median latency | Median draw, ms | All draws, ms | CPU time, ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| Zero TTL | 1 | 50 ms | 446 → 369 | 19,058 → 15,656 | 1,389 → 1,407 |
| Zero TTL | 8 | 50 ms | 443 → 368 | 2,628 → 2,142 | 1,179 → 1,140 |
| Kept | 1 | 50 ms | 236 → 238 | 10,746 → 10,642 | 791 → 815 |
| Kept | 8 | 50 ms | 260 → 254 | 1,619 → 1,510 | 733 → 734 |

With zero TTL, draws took 18% less time, as a tile no longer waits for the sprite. A kept renderer already has the sprite and the TileJSON, so single draws gained nothing. Pictures were identical and the number of requests stayed within 0.4%. Node draws on a thread pool, which the virtual clock does not cover. These are real times on a busy machine, as medians of three pairs alternating in one process.

## Real downloads

The ranges above assume responses of about 50 ms. Here 12 tiles with glyph range URLs came from OpenFreeMap over the network, on GitHub's Ubuntu runners. Overlap off and on alternated, and the times are medians of real times. Runner A did five pairs near Cloudflare's Washington edge, runner B seven pairs near Portland. The last rows allow six downloads at a time, the limit of a Cloudflare Worker.

| Runner, downloads at a time | Cache | In progress | All draws, ms | Change in each pair |
| --- | --- | ---: | ---: | ---: |
| A, unlimited | Zero TTL | 1 | 1,954 → 1,833 (−6%) | −22 to 0% |
| | Zero TTL | 8 | 508 → 512 (+1%) | −5 to +52% |
| | Kept | 1 | 937 → 783 (−16%) | −21 to −8% |
| | Kept | 8 | 510 → 511 (0%) | −3 to +18% |
| B, unlimited | Zero TTL | 1 | 4,071 → 3,776 (−7%) | −8 to −3% |
| | Zero TTL | 8 | 1,008 → 913 (−9%) | −16 to +9% |
| | Kept | 1 | 1,783 → 1,577 (−12%) | −23 to −6% |
| | Kept | 8 | 961 → 941 (−2%) | −16 to +6% |
| B, 6 | Zero TTL | 1 | 3,907 → 3,629 (−7%) | −8 to −1% |
| | Zero TTL | 8 | 894 → 884 (−1%) | −3 to +16% |
| | Kept | 1 | 1,683 → 1,561 (−7%) | −10 to +9% |
| | Kept | 8 | 879 → 886 (+1%) | −2 to +21% |

Single draws still gain, but less than under simulated latency. The TileJSON and the sprite took only 7 to 15 ms, as every response was in the edge's cache, so there is little waiting to remove. Most of the time goes to glyphs: with zero TTL, a tile drawn singly downloads about 80 ranges of 190 KiB, 15 MB in all. With eight in progress the medians changed by −9 to +1%. Single pairs vary more, in both directions. Six downloads at a time did not turn the gain into a loss. Pictures were identical.

## Conditions and limits

- OpenFreeMap Liberty in central Tokyo at z14: 43 tiles of 512 CSS pixels at 2×, or 24 views at 1×. The elevation scene adds a hillshade of a synthetic tile. Each run draws in a new process.
- A response takes a lognormal time with a median of 50 ms and a log standard deviation of 0.6, fixed for each URL. There is no bandwidth limit.
- Times come from a virtual clock that adds the thread's CPU time to the simulated waits. The machine was busy, and a first attempt with real time had shown a 34% slowdown that did not repeat.
- Medians of two pairs per condition on arm64 macOS with Node 26.13.0. Views and plain tiles were measured at `e05f9963e`, margins and projected tiles at `69b6afe81`. The real downloads were measured at `e5401928b` on x64 Linux, from an edge close to the runner. A distant or uncached server and a deployed Worker were not measured.

## Reproduce

Run `pnpm build:wasm`, then the command below. The first run downloads the data into the directory. An optional filter such as `'^tile ranges'` selects conditions.

```sh
node docs/measurements/overlap-default.ts target/overlap-default 2
node docs/measurements/overlap-default-node.ts target/overlap-default /path/to/before . 3
node docs/measurements/overlap-network.ts target/overlap-network.json 7 12 6
```
