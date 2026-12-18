# Sharing layout inputs during symbol bucket construction

Compared with b61990f, including #92 and #94, on macOS arm64, Rust 1.100.1
and Node 26.13.0. Each change is the median of paired time ratios over
51 pairs in alternating order. Times are independent medians in ms per view.

| First draw | Before | After | Change | Faster pairs |
| --- | ---: | ---: | ---: | ---: |
| Akihabara, native | 17.11 | 14.38 | −15.9% | 51 |
| Akihabara, WASM | 21.0 | 18.1 | −13.7% | 51 |
| GeoJSON 10k labels, WASM | 30.4 | 26.5 | −12.8% | 51 |
| GeoJSON 1024 icons, WASM | 6.6 | 6.4 | −4.2% | 47 |
| Tokyo grid, WASM | 6.9 | 6.8 | −3.9% | 30 |
| Bright z14, WASM | 15.8 | 15.6 | −1.0% | 32 |
| Basic z15, WASM | 11.8 | 11.7 | −1.4% | 32 |

The last three results were inconclusive. Reusing the bucket gave little
change (+0.6% Akihabara, −0.7% Tokyo grid). The grid reduced to its first
eight points gave +2.7% in 51 pairs and +0.3% in 301 pairs with 52% spread.
WASM grew by 1,206 bytes with gzip -6 -n.

Run the WASM comparisons from the benchmark checkout fb6c5bc (#96) after
building both variants with pnpm build:wasm. Use the same local vector tile
as in that checkout's docs/measurements/japanese-labels.md. Both variants
were missing the same two of 95 NotoCJK ranges.

```sh
pnpm bench base=../base opt=../opt --paired --thread-cpu --samples 51 --tokyo-mvt /path/to/14-14553-6450.mvt
pnpm bench base=../base opt=../opt --paired --thread-cpu --samples 51 --filter 'Japanese|10k labels$|bright z14$|basic z15$|1024 icons$'
```

For native, a temporary release driver used the same two symbol layers,
510 px square view and resources. Start a fresh Renderer per sample. Time
the needs/provide loop with in-memory resources through render(), excluding
renderer creation and image checks. Alternate two persistent processes and
discard nine warm-up pairs. The scene measures POI and place labels with
collision handling. It excludes the rest of a city map.
