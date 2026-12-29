---
type: Measurement
title: "Sharing layout inputs during symbol bucket construction"
status: stable
---

# Sharing layout inputs during symbol bucket construction

Compared with b61990f, including #92 and #94, on macOS arm64, Rust 1.100.1 and Node 26.13.0. Each change is the median of paired time ratios over 51 pairs in alternating order. Times are independent medians in ms per view.

| First draw | Before | After | Change | Faster pairs |
| --- | ---: | ---: | ---: | ---: |
| Akihabara, native | 17.11 | 14.38 | −15.9% | 51 |
| Akihabara, WASM | 21.0 | 18.1 | −13.7% | 51 |
| GeoJSON 10k labels, WASM | 30.4 | 26.5 | −12.8% | 51 |
| GeoJSON 1024 icons, WASM | 6.6 | 6.4 | −4.2% | 47 |
| Tokyo grid, WASM | 6.9 | 6.8 | −3.9% | 30 |
| Bright z14, WASM | 15.8 | 15.6 | −1.0% | 32 |
| Basic z15, WASM | 11.8 | 11.7 | −1.4% | 32 |

The last three results were inconclusive. Reusing the bucket gave little change (+0.6% Akihabara, −0.7% Tokyo grid). The grid reduced to its first eight points gave +2.7% in 51 pairs and +0.3% in 301 pairs with 52% spread. WASM grew by 1,206 bytes with gzip -6 -n.

Run the WASM comparisons from the benchmark checkout fb6c5bc (#96) after building both variants with pnpm build:wasm. Use the same local vector tile as in that checkout's docs/measurements/japanese-labels.md. Both variants were missing the same two of 95 NotoCJK ranges.

```sh
pnpm bench base=../base opt=../opt --paired --thread-cpu --samples 51 --tokyo-mvt /path/to/14-14553-6450.mvt
pnpm bench base=../base opt=../opt --paired --thread-cpu --samples 51 --filter 'Japanese|10k labels$|bright z14$|basic z15$|1024 icons$'
```

For native, a temporary release driver used the same two symbol layers, 510 px square view and resources. Start a fresh Renderer per sample. Time the needs/provide loop with in-memory resources through render(), excluding renderer creation and image checks. Alternate two persistent processes and discard nine warm-up pairs. The scene measures POI and place labels with collision handling. It excludes the rest of a city map.

## Label preparation and shaping allocations, 2026-12-23

Compared with `348c815` on macOS arm64, Rust 1.100.1 and Node 26.13.0. Sharing font stacks, borrowing shaping keys and trimming in place reduced peak Wasm memory over the five cases from 19.6 to 19.3 MiB in both runs. All five RGBA checks matched. The timings show no consistent speedup.

| Case | Paired time change, 51 pairs | Paired time change, 151 pairs |
|---|---:|---:|
| Bright z14 | −0.6% | +0.6% |
| Basic z15 | +0.1% | +1.8% |
| GeoJSON 10k labels | +1.3% | +0.4% |
| Tokyo 512 Japanese labels | −2.3% | −1.2% |
| GeoJSON 1024 icons | +1.9% | +1.1% |

Build both checkouts with `pnpm build:wasm`. From the candidate with the pinned GL JS fixtures (`e99b5ba`), run the following for 51 and 151 pairs. The native `pnpm test:render` reports also matched byte for byte in `target/test-report/render/results.json` including 1,482 image hashes.

```sh
pnpm bench base=../base head=. --paired --thread-cpu --samples 51 --filter 'Japanese labels$|10k labels$|bright z14$|basic z15$|1024 icons$'
```
