---
type: Measurement
title: "Sharing browser demo assets between workers"
status: stable
---

# Sharing browser demo assets between workers

On 2026-12-18 we compared 2711804 (direct worker loads) with 6842f84 (main-thread sharing, #83). This comparison predates the tile grid and scheduling changes in #84.

| Scene | Pairs | Responses | Transfers | Encoded bytes | Paired time change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Initial map (HTTP/2) | 24 | 24 → 18 | 6 → 6 | 151,961 → 151,960 | −1.57% |
| OpenFreeMap Liberty (HTTP/1.1) | 16 | 209 → 71 | 59 → 59 | 5,076,843 → 5,076,848 | +4.45% |

Sharing reduced response counts. The number of transfers stayed the same in every run. The timing results varied with network and system load. The initial map's two runs even differed in direction (−3.26% and +2.28%). We saw no consistent speedup to justify the extra worker messages in Chrome.

## Reproduction

Build both browser demos with Vite 8.3.5 using the same Pages WASM (`ml2drender_wasm-PlE0gHeW.wasm`). Serve the production bundles locally with the original remote data URLs. Use headless Chrome 159 on macOS arm64, 1440 × 900 at pixel ratio 1, four render workers, zoom 1 and no throttling. Start a fresh browser context for each observation with HTTP caching enabled. Alternate AB and BA pairs, reversing the starting order halfway through.

Time navigation to the demo's Done status after map idle. For Liberty, first wait for the initial map, reset the counters and time preset selection to the next Done status. Collect Chrome DevTools Protocol Network events on the page and workers for demotiles.maplibre.org and tiles.openfreemap.org. Count responses and count transfers with positive loadingFinished.encodedDataLength. Report medians of per-view counts and byte totals, and the median of the per-pair percentage time changes. These are browser observations, not server logs.
