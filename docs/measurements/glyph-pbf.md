---
type: Measurement
title: "Decoding SDF glyph ranges"
status: stable
---

# Decoding SDF glyph ranges

Local comparison against 2e3bf42 on macOS arm64, Rust 1.100.1 and Node 26.13.0. Times exclude disk and network I/O. Each change is the median of 101 paired time ratios, alternating which version runs first. The two time columns show independent medians.

## Native range parsing

| Requested glyphs per file (up to) | Before µs/file | After µs/file | Change |
| ---: | ---: | ---: | ---: |
| 1 | 2.258 | 2.081 | −6.6% |
| 8 | 3.461 | 2.725 | −21.5% |
| 64 | 10.739 | 9.603 | −11.3% |
| 256 | 35.133 | 31.074 | −11.9% |

Load all 177 PBF files under `fixtures/render/assets/glyphs` once. Compile both versions of `symbol/glyphs.rs` as separate modules in one `rustc --edition 2024 -O` harness with the same FxHash and PBF reader. For each file, parse its full 256-codepoint range and compare IDs, metrics, dimensions and padded bitmaps (33,811 glyphs). Of these, 33,695 have the ordered bitmap and five single-byte metrics. The others omit the bitmap.

Precompute a BTreeSet of the first N present IDs in ascending order for each file. Time `black_box(parse(bytes, wanted))` including result drop. Repeat the entire corpus 16 times per sample for N ≤ 8 and three times for larger N. Discard two warmup pairs. The one-glyph case was the noisiest. These files do not measure fonts dominated by unusual field orders or wide metrics, which use the generic reader.

## WASM label rendering

| Labels | Ranges | Before ms/view | After ms/view | Change | With glyph reuse |
| --- | ---: | ---: | ---: | ---: | ---: |
| Latin | 1 | 0.087 | 0.086 | −1.6% | +0.2% |
| Japanese | 17 | 0.248 | 0.243 | −2.4% | +0.3% |
| Sparse CJK | 40 | 0.520 | 0.506 | −2.6% | +0.01% |

Build each revision with `pnpm build:wasm`. Compile both modules once. For each version initialize one MapRenderer per scene with `cache: { ttlMs: 0, reuseStyle: true }` and return preloaded NotoCJK PBF bytes from `loadResource`. Repeat with infinite TTL to measure reuse. Render a 256 × 256 view centered on [0, 0] at zoom 5, pixel ratio 1. Use a single GeoJSON symbol layer, NotoCJK at 16px, overlap allowed, and text from each point's text property.

- Latin uses Park, MapLibre, West, Central and Town Hall.
- Japanese uses 東京, 新宿, 渋谷, 千代田, 世田谷, 中央, 品川, 池袋, 銀座 and 浅草.
- Sparse CJK uses the first 40 available ranges starting in U+4E00..U+9EFF sorted numerically, one codepoint at offset 3 in each range.

For label i (zero based) of N use longitude `(i % 5 - 2) * 1.8` and latitude `(floor(i / 5) - floor(N / 10)) * 1.1`. Check nonempty output and compare RGBA bytes after each sample of 24 sequential renders. Discard 11 warmup pairs. With infinite TTL no additional PBF files were requested during timing. These are label-only scenes. A map with other layers may see a smaller effect.

## Script range lookups

A separate change in the same pull request searches the code point range tables in `symbol/unicode.rs` by bisection. They were scanned from the start for every character, and Latin text matches none of the ranges.

| View | Before | After | Change |
| --- | ---: | ---: | ---: |
| Bright z14 | 13.89 | 13.67 | −1.6% |
| Bright z15 | 8.29 | 8.24 | −0.6% |

Native on macOS arm64, in billions of instructions retired for 40 renders as reported by `/usr/bin/time -l`. Each cell is the median of three alternating runs. The ranges were 13.88 to 13.91 and 13.67 to 13.69 at z14 and 8.29 to 8.30 and 8.24 at z15. Cycle counts moved the same way within their noise. Wall time was not compared.

Each render creates a renderer from `bright-v9.json` with the `streets` source of `scripts/bench.ts`, serves fixture files from memory and draws a 1024 × 1024 view centered on the corner of tile 14/8803/5375. The fixtures lack two of the style's font stacks, so their labels are not drawn. RGBA hashes matched at z14, z15 and z16.5 and for `basic-v9.json` at z14. WASM and non-Latin text were not measured. The driver is not in the repository.
