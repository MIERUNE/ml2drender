---
type: Measurement
title: Glyph cache size and eviction policy
status: draft
---

# Glyph cache size and eviction policy

A shared glyph cache of 4 MB would have cut glyph range requests from 86 to about 4 per tile across 660 mostly Japanese tiles. A plain least-recently-used policy did as well as `quick_cache` once the cache held 2 MB or more. This is a simulation of cache hits and requests, not a timing of a working cache.

## Result

Areas were interleaved at random, with each area walked in order. Every tile used a new renderer. "Ranges" are 256-character PBF files that contain at least one missing character. MB per tile counts file sizes after HTTP decompression, so transfers can be smaller.

| Cache | Limit | Characters found | Ranges per tile | MB per tile | Tiles without a glyph request |
| --- | ---: | ---: | ---: | ---: | ---: |
| None (today with `ttlMs: 0`) | | | 85.6 | 16.63 | |
| Range files, LRU | 8 MB | | 84.8 | 16.50 | 2% |
| Range files, LRU | 16 MB | | 63.8 | 12.40 | 5% |
| Glyphs, LRU | 1 MB | 78.6% | 46.7 | 9.10 | 2% |
| Glyphs, LRU | 2 MB | 96.1% | 14.8 | 2.90 | 7% |
| Glyphs, LRU | 4 MB | 98.9% | 4.2 | 0.81 | 27% |
| Glyphs, `quick_cache` | 4 MB | 98.9% | 4.2 | 0.81 | 27% |
| Glyphs, LRU | 8 or 16 MB | 98.9% | 4.2 | 0.81 | 27% |

All distinct glyphs of the 660 tiles take an estimated 4.0 MB, so larger limits cannot improve these sequences. Tokyo alone needs 2.3 MB at z14 and 3.0 MB at z16. At 1 MB, `quick_cache` helped a fully shuffled order (77.9% against 69.1%) but not Tokyo tiles in order at z16 (81.1% against 84.8%). The [full output](glyph-cache-replay/result.txt) covers four sequences and six limits.

Caching range files in the host is a poor substitute. A tile needs a few characters from many files of about 200 KB, so 16 MB holds roughly the files of one tile.

## Method and limits

The renderer at `510948d` ran as Wasm with a [patch](glyph-cache-replay/recorder.patch) that logs the characters each renderer kept from each range. The [collector](glyph-cache-replay/collect.ts) drew 512 px tiles at DPR 1 with a 175-layer Japanese OpenMapTiles-based style that uses two Noto Sans CJK JP weights. Hillshade was removed. The 660 tiles cover Tokyo, Sapporo, Sendai, Kyoto, Osaka, Fukuoka, Naha and New York at z14, central Tokyo at z16, and Kanto and Kinki at z10 to z12. The style, tiles and glyphs are not bundled.

The [simulator](glyph-cache-replay/simulate.rs) depends on `quick_cache` 0.8.0 without default features. It charges each glyph its bitmap plus an assumed 144 bytes, and 48 bytes for a character the font lacks. Real allocator overhead may differ. It keeps only characters that a tile requested, as the renderer does today. It starts empty and does not model concurrent renders, expiry, repeated popular tiles or Workers discarding an isolate. More areas, fonts or styles sharing one cache would need more space.
