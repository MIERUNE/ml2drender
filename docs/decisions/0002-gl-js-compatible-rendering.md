---
type: ADR
title: "ADR 0002. Keep GL JS-compatible rendering by default and add opt-in quality options"
status: stable
---

# ADR 0002. Keep GL JS-compatible rendering by default and add opt-in quality options

Accepted on 2026-12-22

## Decision

ml2drender renders like GL JS by default. Where an exact GL JS match costs quality and we can measure a better result, add an explicit renderer option instead of changing the default. The first option is `TextQuality`. `TextQuality::GlJs`, the default, keeps GL JS's SDF text edge width of 0.105. `TextQuality::Sharp` narrows that base edge width to 0.08, which affects both glyph fills and text halos (their halo edge width adds the same base term).

The GL JS render tests use the defaults, with `LineBreaking::GlJs`. `@ml2drender/testing` stands in for GL JS and uses it too. Views without a GL JS reference, such as ml2drender's own projected-view snapshots, may opt in.

Compatibility does not extend to errors. Where the style specification or the math shows that GL JS is wrong, the correct result is the default. A difference from another renderer alone does not show that. The render tests list each case with its reason in `known-failures.json`, whose `upstream_bugs` links the reports that we know of. There are five so far.

**Hillshade slopes at low zooms.** GL JS interpolates the latitude linearly across a Mercator tile. Up to latitude 75° this makes slopes up to 55% too gentle at zooms 0 and 1, 16% at zoom 2 and 7% at zoom 3, and by less than 0.5% from zoom 5. We take the latitude from the Mercator position, as our projected views already did. There is no option to restore the error.

**Dashes and patterns of `lineMetrics` sources.** The specification defines dash lengths as multiples of the line width, and notes that such sources miss that scale. GL JS stretches them with the length of the line. Ours keep the specified lengths and continue across tiles. There is no option to restore the error.

**Circles on a globe beyond the zoom of their tiles.** `circle-radius` is in pixels. GL JS halves it with each zoom level past that of the tile, because the scale for a globe counts those levels twice. In GL JS 6.22.0 a radius of 40 px on a vertical-perspective map at zoom 12 gives circles 78 px wide from a source with `maxzoom` 18, and 20 px wide with `maxzoom` 10. Ours keep the specified size at any zoom. There is no option to restore the error.

**The alpha of `fill-extrusion-color`.** The specification ignores it, as `fill-extrusion-opacity` sets how clear buildings are. GL JS leaves it out of the coverage, but lights the color already multiplied by it, which darkens the building. We light the color itself. There is no option to restore the error.

**Line breaking.** Labels break by UAX #14 by default, and `LineBreaking::GlJs` (`lineBreaking: 'gl-js'` in JavaScript) restores GL JS's rules. GL JS allows a break after any ideograph or kana, so a line can start with a small kana, a long vowel mark or a closing bracket, which Japanese typesetting forbids. Users see these as errors rather than as a rendering style, and nothing but a comparison with GL JS needs them. We also keep a number with the ideograph after it, as in 3丁目, where UAX #14 would allow a break. A label can take a different shape than in GL JS, which can change which labels collide.

## Context

The renderer aims to stay compatible with GL JS and to be able to exceed it later. Compatibility includes some choices that lose quality. One is the wide antialiased edge of SDF text. Another is the 1/2.2 coverage exponent that mimics Chrome's canvas for host-drawn glyphs. A silent change to either would break the GL JS render tests and would change existing maps without notice. A projection-dependent switch would make text look different when a map changes CRS.

## Evidence

The [text quality measurement](../measurements/text-quality.md) compares SDF text fill coverage with exact glyph coverage from the Noto fixtures. Across 10–24 px on 1x sources, an edge of 0.08 lowers RMSE by 20–26% at 10–12 px, ~12% at 14–16 px, and ~3% at 24 px compared with GL JS's 0.105. Halo edge quality was not separately measured by this single-glyph fill test. 2x SDFs with linear coverage encoding have the lowest error at every size. At 32–48 px the error is roughly half that of 1x sources. The current Chrome-compatible 2x encoding thickens strokes by 5–8%.

## Consequences

- The default rendering and the GL JS conformance results stay unchanged.
- Each quality option needs a measurement against a ground truth. GL JS output is not the reference for these options.
- Options are per renderer. Applications choose them.
- At first only the Rust API has `TextQuality`. The JavaScript, Node.js, Python and Swift bindings do not expose it yet.
- [ml2drender #313](https://github.com/MIERUNE/ml2drender/pull/313) extends `TextQuality::Sharp` to encode glyphs drawn from `font-faces` declarations with linear coverage, without the 1/2.2 exponent. Switching the quality redraws them. Host-supplied glyphs (`LocalGlyphs`) keep the encoding of their source.
