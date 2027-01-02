---
type: Measurement
title: Drawing ideographs with the device's fonts
status: stable
---

# Drawing ideographs with the device's fonts

Almost every glyph request of a Tokyo map is for Chinese or Japanese characters. Drawing these with the device's fonts, as GL JS does by default, cut a nine-tile render in Chrome from 409 to 224 ms for Liberty and from 403 to 295 ms for Americana. The delays are simulated.

## Requests

Ranges of 256 characters needed by the view. CJK includes ideographs, kana, Hangul and full-width forms.

| Style | Ranges | Of these CJK | CJK characters |
| --- | ---: | ---: | ---: |
| Liberty | 151 | 144 | 730 |
| Americana | 231 | 223 | 1,050 |

A Japanese label has few characters from each of many ranges. Every range is a request, and the slowest one decides when the labels can be drawn.

## Result

Medians of 14 seeds, headless Chrome on macOS arm64, 1536 × 1536 at DPR 1. Every tile and glyph request waits for a lognormal delay (median 50 ms, log standard deviation 0.6). `overlapGlyphs` is on in all modes. The three modes rotate within each seed. Cold starts without any drawn glyphs. Warm reuses those of earlier draws.

| Style | Glyphs | Render ms | Glyph requests | Drawing ms |
| --- | --- | ---: | ---: | ---: |
| Liberty | Downloaded | 409.1 | 151 | 0 |
| Liberty | Drawn, cold | 223.9 | 5 | 72.1 |
| Liberty | Drawn, warm | 210.8 | 5 | 0.6 |
| Americana | Downloaded | 402.9 | 231 | 0 |
| Americana | Drawn, cold | 295.0 | 6 | 100.0 |
| Americana | Drawn, warm | 278.8 | 6 | 1.2 |

Drawing costs about 0.1 ms per character and blocks the thread. Most of it happens while other tiles are still loading, so a cold draw is only 13 to 16 ms slower than a warm one. Each mode produced the same picture for all seeds.

## Appearance

The pictures of the two modes differ, because the fonts do. As in GL JS, stacks named italic slant these characters, although the downloaded Noto glyphs are upright. Characters are drawn at 48 px per em, twice the resolution of a PBF. The regional shape of a character depends on `localIdeographLang`. These runs used `ja`.

This is why the option is off by default: the same style gives different pixels on different devices. Hosts without `OffscreenCanvas` ignore it.

## Limits

One view, one machine and no bandwidth limit, connection limit or HTTP cache. Slower devices spend longer drawing. The first use of a font can add about 10 ms. A view whose characters are all cached by HTTP gains less.

## Reproduction

The snapshot has `styles/{liberty,americana}.json` and `cache/` keyed by URL with slashes replaced by `%2F`. The tile directory has the nine files `14-{x}-{y}.mvt` for x 14551–14553 and y 6451–6453. Neither is included. Missing glyph ranges count as absent. With the Wasm package built and dependencies installed, [the runner](local-ideographs/run.mjs) serves [the page](local-ideographs/page.ts) on localhost and writes a picture of each mode to the output directory. `CHROME_PATH` selects another browser.

```sh
node docs/measurements/local-ideographs/run.mjs /path/to/snapshot /path/to/tiles /tmp/ideographs
```
