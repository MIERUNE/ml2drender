---
type: Issue
title: Line breaks in Thai, Lao, Khmer and Burmese
status: draft
---

# Line breaks in Thai, Lao, Khmer and Burmese

These scripts put no spaces between words, so a label can only wrap where a dictionary or a model finds a word boundary. By default ml2drender has neither and draws a long name on one line. It then collides with more neighbors, and a different set of labels can appear. In Bangkok on Americana, MapLibre GL JS 6.23.1 breaks "โรงพยาบาลรามาธิบดี" into two lines and ml2drender does not.

GL JS asks `Intl.Segmenter` for word boundaries. The `font-faces` feature here already does the same with ICU4X, but only when a style declares fonts. Line breaking does not depend on how a font is supplied, so the two should be separate.

## Cost of each source of word boundaries

Measured on 2026-12-31 with `icu_segmenter` 2.4 in a minimal release module for `wasm32-unknown-unknown`, relative to the same module without a segmenter. The default renderer module is 1.98 MB after gzip. Seven place names in the four scripts were split with each method and compared with `Intl.Segmenter` in Node.js 26.13.0.

| Method | Added after gzip | Boundaries |
| --- | ---: | --- |
| `WordSegmenter::new_dictionary`, used by `font-faces` | 2.23 MB | Same as `Intl.Segmenter` |
| `LineSegmenter::new_dictionary` | 0.67 MB | Same as `Intl.Segmenter` |
| `WordSegmenter::new_lstm` | 0.32 MB | Some fall inside words, as in "รามาธิบ\|ดี" |
| `Intl.Segmenter` from the host | None for data | Reference |

The word dictionary also covers Chinese and Japanese, which do not need it for line breaks. Seven names are too few to judge quality. They only rule out the model as an exact replacement.

## Proposed direction

Give the core one narrow entry point that returns the byte offsets where a run in these scripts may break. Choose the implementation for each distribution:

| Distribution | Implementation |
| --- | --- |
| Rust, Python, Swift and the Node.js addon | A `word-breaks` Cargo feature with `LineSegmenter::new_dictionary`. `font-faces` enables it. |
| `@ml2drender/wasm` | `Intl.Segmenter` through a synchronous import |
| Hosts with neither | One line, as today |

A Cargo feature alone does not serve npm users, who receive a built module. Shipping the dictionary to everyone would add about a third to the download, and a second module would multiply builds and tests. A general plugin interface is not needed for this: line breaking is the only behavior to replace so far, and `loadGlyphs` and `imageDecoder` already cover fonts and images.

## Next checks

1. Separate `word-breaks` from `font-faces`, switch to the line dictionary and measure the linked modules. The figures above come from a minimal module.
2. Compare breaks with `Intl.Segmenter` on many real names. `LineSegmenter` also applies the general line breaking rules, so use only its boundaries inside these scripts.
3. Check that `Intl.Segmenter` is available with dictionaries in Cloudflare Workers, Deno and the supported browsers.
4. The Wasm module currently imports only its memory. Decide how hosts that instantiate it directly supply or omit the function.
5. Confirm that labels in other scripts keep the fast path and do not get slower.
