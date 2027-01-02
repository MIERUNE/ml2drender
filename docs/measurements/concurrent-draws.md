---
type: Measurement
title: Memory with many tiles in progress
status: stable
---

# Memory with many tiles in progress

With the default 128 MiB limit, 112 dense Tokyo tiles in progress on one renderer came close to the limit and 172 exceeded it. Running out stopped the whole renderer, so all 172 draws failed. Limiting the draws in progress to 32 kept Wasm memory at 35–39 MiB and did not make the set of tiles finish later. A host that can receive bursts should set such a limit.

## Results

The replay requests 172 tiles at once and keeps at most the given number in progress. `cache` is a renderer with `ttlMs: Infinity`, `none` one with `ttlMs: 0`. The figures are the range of two runs, each in a fresh process, at [`221ae97a`](https://github.com/MIERUNE/ml2drender/commit/221ae97a96438297147a97b60e655a95a8478a06) on arm64 macOS with Node 26.13.0 and Wasm built without LTO.

| In progress | Cache | Wasm memory, MiB | Failed | Requests | Total, s |
| ---: | --- | ---: | ---: | ---: | ---: |
| 16 | cache | 33.3–35.1 | 0 | 476–477 | 10.3 |
| 32 | cache | 35.1–35.5 | 0 | 384–391 | 7.7–9.9 |
| 64 | cache | 63.0–63.1 | 0 | 342–365 | 7.3–9.9 |
| 112 | cache | 103.3–104.5 | 0 | 342–345 | 7.9–8.3 |
| 172 | cache | 127.9–128.0 | 172 | 342 | stopped |
| 16 | none | 23.4–23.9 | 0 | 2,132–2,133 | 6.1–7.7 |
| 32 | none | 38.9 | 0 | 1,421–1,439 | 6.4–6.5 |
| 64 | none | 69.3–69.8 | 0 | 830–896 | 6.3–7.3 |
| 112 | none | 118.4–118.5 | 0 | 564–660 | 6.5–6.9 |
| 172 | none | 127.6–127.8 | 172 | 342–422 | stopped |

Every completed run gave the same PNG bytes for all 172 tiles.

**Memory.** From 32 to 112, each further draw in progress added about 0.9–1.0 MiB. The 48 MiB [tile budget](../issues/tile-cache-budget.md) does not bound this, because a draw in progress keeps the tiles it needs.

**Time.** Drawing uses one thread, so more draws in progress only overlap their downloads.

**Requests.** Each of the 172 tiles has its own URL. The remaining requests are almost all glyph ranges. The renderer [does not keep range files of ideographs, kana and hangul](glyph-loading.md), so it asks again when text needs another character. Cache those responses in the host.

## Why there is no built-in limit

A fixed number of slots would also be held by stalled requests, and tiles that do not need the slow server would wait behind them. Only the host knows whether to queue, refuse or cancel a request, so the [README](../../README.md#maprendererinitstyle-options) shows how to set a limit.

## Conditions and limits

- The style is OpenFreeMap Liberty. The data are 43 z14 tiles of central Tokyo, each used at four coordinates so that every copy has its own entry in the tile cache. Tiles are 512 × 512 pixels.
- Each response is delayed by 15–60 ms from a fixed sequence. Resources come from local files.
- The figures are Wasm linear memory only. A host's own limit, such as the 128 MB of a Cloudflare Workers isolate, also counts JavaScript memory. This replay did not run on Workers.

## Reproduce

Run `pnpm build:wasm`, then the command below. The first run downloads the style, tiles and glyphs into the directory. OpenFreeMap updates its data, so later downloads can differ slightly from the recorded ones (`20261227_080001`).

```sh
node docs/measurements/concurrent-draws.mjs target/concurrent-draws 16,32,64,112,172 2
```
