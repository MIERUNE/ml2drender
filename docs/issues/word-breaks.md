---
type: Issue
title: Line breaks in Thai, Lao, Khmer and Burmese
status: draft
---

# Line breaks in Thai, Lao, Khmer and Burmese

These scripts put no spaces between words, so a label can only wrap where a dictionary or a model finds a word boundary. `@ml2drender/wasm` asks the host's `Intl.Segmenter`. The other packages have neither by default and draw a long name on one line. It then collides with more neighbors, and a different set of labels can appear. In Bangkok on Americana, MapLibre GL JS 6.23.1 breaks "โรงพยาบาลรามาธิบดี" into two lines and they do not.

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

## Direction

The core has one narrow entry point, `Renderer::set_word_breaker`. It takes a function that returns the byte offsets where words start, and asks it only about labels too long for one line with text in these scripts. Each distribution chooses the implementation:

| Distribution | Implementation |
| --- | --- |
| Rust, Python, Swift and the Node.js addon | A `word-breaks` Cargo feature with `LineSegmenter::new_dictionary`. `font-faces` enables it. |
| `@ml2drender/wasm` | `Intl.Segmenter` through the synchronous import `ml2drender.word_starts` (done) |
| Hosts with neither | One line, as today |

A Cargo feature alone does not serve npm users, who receive a built module. Shipping the dictionary to everyone would add about a third to the download, and a second module would multiply builds and tests. A general plugin interface is not needed for this: line breaking is the only behavior to replace so far, and `loadGlyphs` and `imageDecoder` already cover fonts and images.

## `Intl.Segmenter` in the Wasm package

Measured on 2026-12-31 against the same commit without it. The module grew by 1.9 KB after gzip. Node.js 26.13.0, Chrome, Bun, the JavaScriptCore of macOS and workerd split five names in the four scripts in the same places. The first label took 8 ms in Node.js, which loads the segmenter then, and later ones about 6 µs each.

Five public styles were drawn in Bangkok, Vientiane, Phnom Penh and Yangon at two zoom levels with `lineBreaking: 'gl-js'`. Of the 40 pictures, 16 changed, and all 16 came closer to GL JS 6.23.1. In Bangkok on OpenFreeMap Liberty at zoom 15.2, pixels that differ by more than 64 fell from 2.56% to 1.37%. Much of the rest comes from GL JS drawing these scripts with local fonts.

An 800×600 render of Bangkok retired 3–4% more instructions, with different labels on the map. Berlin stayed within the difference between two runs of the same module.

A host that instantiates the module directly has to supply `ml2drender.word_starts`. Returning 0 keeps one line, as `@ml2drender/testing` does.

## Next checks

1. Separate `word-breaks` from `font-faces`, switch to the line dictionary and measure the linked modules. The figures above come from a minimal module.
2. Compare breaks with `Intl.Segmenter` on many real names. `LineSegmenter` also applies the general line breaking rules, so use only its boundaries inside these scripts.
3. Check the dictionaries of `Intl.Segmenter` in Deno and Firefox.
4. The Wasm build with `font-faces` still carries the word dictionary for labels with declared fonts. It could ask the host too.
