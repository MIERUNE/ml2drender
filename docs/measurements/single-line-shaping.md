---
type: Measurement
title: "Short horizontal label shaping"
status: stable
---

# Short horizontal label shaping

Tests used macOS arm64, Rust 1.100.1, Node 26.13.0 and the Japanese label benchmark checkout fb6c5bc (#96). Build baseline and candidate with `pnpm build:wasm` and use the following commands from the benchmark checkout.

```sh
pnpm bench base=../base trial=../trial --paired --thread-cpu --samples 51 --tokyo-mvt /path/to/14-14553-6450.mvt
pnpm bench base=../base trial=../trial --paired --thread-cpu --samples 51 --filter 'Japanese|10k labels$|bright z14$|basic z15$'
```

Use the tile identified in that checkout's docs/measurements/japanese-labels.md. Two Hangul ranges out of 95 requested ranges were unavailable in both variants. The synthetic Tokyo grid had all 58 ranges. To exercise wrapping, repeat the grid with text-max-width set to 1.5 em. Timings exclude network access. Changes are medians of paired time ratios in alternating order.

## Incremental effect with #97

Compared against 729160b (51 pairs). The native release driver creates a new Renderer per sample for the Akihabara scene, serves the same resources from memory and times needs/provide through render(). It uses two persistent processes, discards nine warm-up pairs and checks pixel sums outside timing.

| Workload | Before ms | After ms | Change | Faster pairs |
| --- | ---: | ---: | ---: | ---: |
| Akihabara native | 16.87 | 15.40 | −8.2% | 49 |
| Akihabara WASM | 21.6 | 19.9 | −7.0% | 48 |
| GeoJSON 10k labels WASM | 31.2 | 28.5 | −8.0% | 51 |
| Tokyo grid WASM | 7.2 | 7.2 | −2.4% | 32 |

The grid result was inconclusive. On a further 151 pairs the Akihabara redraw changed by +0.8%, Bright z14 by +0.7% and the wrapping grid by +0.4%. These results do not establish a change in redraw or whole-map performance.

## Standalone WASM change

Against b61990f in 51 pairs, GeoJSON 10k labels improved by 7.3% (47 faster pairs). Akihabara alone was inconclusive (+0.7%, 22 faster pairs), as were the Tokyo grid (−1.3%) and forced wrapping (−1.0%). Machine load varied across tests, so compare times within runs. The standalone module grew by 1,860 bytes with gzip -6 -n.

A separate four-way Akihabara first-draw run used the same tile and `--filter 'Japanese labels$' --samples 101`. Pass the four builds in table order to the same benchmark process with --thread-cpu and --paired.

| main | single line | #97 | both |
| ---: | ---: | ---: | ---: |
| 29.3 ms | 27.4 ms | 25.1 ms | 23.1 ms |

Both changes together were 6.7% faster than #97 alone (89 of 101 pairs) and 18.8% faster than main (100 of 101 pairs). RGBA matched and peak WASM memory was 21.8 MiB across all four builds.
