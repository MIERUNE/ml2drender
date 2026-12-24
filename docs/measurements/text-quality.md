---
type: Measurement
title: "Text edge quality"
status: stable
---

# Text edge quality

`Renderer::set_text_quality(TextQuality::Sharp)` narrows the antialiased edge of SDF text from GL JS's 0.105 to 0.08 SDF units at 24 px (before dividing by font scale and pixel ratio). Because halo shading adds the same base edge term (`gamma_halo`), `Sharp` narrows halo edges as well; this single-glyph fill measurement does not separately evaluate halo edge error. The default, `TextQuality::GlJs`, keeps the GL JS render tests unchanged. The CLI's own projected-view snapshots use `Sharp`, because no GL JS reference exists for them. Icons keep the GL JS width.

`Sharp` also changes how glyphs drawn from `font-faces` declarations are encoded: coverage is used as the edge distance as is, instead of being raised to the power 1/2.2 first (see below). Switching the quality redraws those glyphs and lays out symbol buckets again. PBF glyphs and glyphs supplied by the host (`LocalGlyphs`) are encoded by their source and do not change.

## Method

`crates/core/src/symbol/opentype/quality.rs` compares SDF text with exact glyph coverage. The comparison is a single-glyph test, not a GL JS render-test check.

- Truth: unhinted swash outlines rasterized at the target size.
- SDF: the same outlines rasterized at 24 px (1x, like PBF glyphs) or 48 px (2x, like host and declared-font glyphs), then encoded with the renderer's EDT encoder: a distance range of 8 texels at 24 px (16 at 48 px), edge at 0.75.
- Reconstruction: bilinear SDF sampling and the shading under test.
- Fonts: the Noto fixtures. 19 Latin and 11 Devanagari glyphs, each at horizontal subpixel offsets 0 and 0.37.
- Metric: RMSE of coverage over the canvas, ×1000, and ink bias, the summed coverage relative to the truth.

The 1x source approximates PBF glyphs. It does not reproduce fontnik's distance transform or hinting.

## Results

Latin, RMSE ×1000 (ink bias). `smooth g` is a smoothstep over 0.75 ± g / font scale. GL JS uses 0.105.

| px | source | smooth .105 (GL JS) | smooth .08 (`Sharp`) | smooth .0625 |
| ---: | --- | ---: | ---: | ---: |
| 10 | 1x | 20.4 (+8.3%) | 16.4 (+1.6%) | 22.9 (−1.5%) |
| 12 | 1x | 21.5 (+2.4%) | 15.9 (−0.7%) | 20.5 (−1.7%) |
| 14 | 1x | 19.4 (+1.8%) | 17.0 (+0.0%) | 22.0 (−0.4%) |
| 16 | 1x | 18.9 (+0.2%) | 16.6 (−0.4%) | 21.4 (−0.3%) |
| 24 | 1x | 14.0 (+0.4%) | 13.6 (+0.7%) | 18.6 (+1.0%) |
| 12 | 2x, linear | 21.5 (+4.8%) | 14.6 (+1.2%) | 18.5 (+0.0%) |
| 16 | 2x, linear | 19.7 (+2.3%) | 15.7 (+1.4%) | 20.9 (+1.5%) |
| 32 | 2x, linear | 12.3 (−0.1%) | 10.6 (−0.2%) | 14.7 (−0.5%) |
| 48 | 2x, linear | 9.4 (+0.2%) | 9.2 (+0.2%) | 13.1 (+0.1%) |

- Across 10–24 px on 1x sources, 0.08 lowers RMSE by 20–26% at 10–12 px, ~12% at 14–16 px, and ~3% at 24 px against GL JS's width. Narrower edges alias more.
- 2x sources with linear coverage encoding have the lowest error at every size. At 32–48 px it is roughly half that of 1x sources. This needs font outlines, so PBF-only builds cannot use it.
- The GL JS-compatible 2x encoder raises coverage to the power 1/2.2 before the distance transform to match Chrome's canvas, as GL JS's TinySDF path sees it. That thickens strokes by 5–8%. `Sharp` uses the linear encoding for declared-font glyphs instead. Both 2x encodings with `Sharp`'s 0.08 edge, RMSE ×1000 (ink bias):

| px | Latin, 1/2.2 | Latin, linear | Devanagari, 1/2.2 | Devanagari, linear |
| ---: | ---: | ---: | ---: | ---: |
| 8 | 18.2 (+7.9%) | 17.5 (+5.3%) | 23.9 (+9.5%) | 22.8 (+6.9%) |
| 12 | 15.8 (+4.6%) | 14.6 (+1.2%) | 17.8 (+0.9%) | 17.4 (−2.7%) |
| 16 | 18.7 (+6.0%) | 15.7 (+1.4%) | 18.1 (+0.1%) | 17.2 (−3.2%) |
| 24 | 15.7 (+5.7%) | 10.6 (+0.3%) | 14.6 (+3.8%) | 10.1 (−1.3%) |
| 32 | 18.1 (+6.0%) | 10.6 (−0.2%) | 16.4 (+4.7%) | 10.4 (−1.1%) |
| 48 | 24.2 (+8.7%) | 9.2 (+0.2%) | 24.2 (+7.5%) | 9.8 (−0.2%) |

- Devanagari shows the same ordering. The full table for both scripts and a linear-ramp variant is printed by the command below.

## Reproducing

```sh
sh scripts/fetch-fixtures.sh
cargo test --release -p ml2drender --features font-faces glyph_quality -- --ignored --nocapture
```
