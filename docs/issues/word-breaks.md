---
type: Issue
title: Line breaks in Thai, Lao, Khmer and Burmese
status: draft
---

# Line breaks in Thai, Lao, Khmer and Burmese

These scripts put no spaces between words, so a label can only wrap where a dictionary or a model finds a word boundary. `@ml2drender/wasm` asks the host's `Intl.Segmenter`. The other packages have neither by default and draw a long name on one line. It then collides with more neighbors, and a different set of labels can appear. In Bangkok on Americana, MapLibre GL JS 6.23.1 breaks "โรงพยาบาลรามาธิบดี" into two lines and they do not.

GL JS asks `Intl.Segmenter` for word boundaries. Line breaking does not depend on how a font is supplied, so the `word-breaks` feature, which does the same with ICU4X, is separate from `font-faces`.

## Cost of each source of word boundaries

Measured on 2026-12-31 with `icu_segmenter` 2.4 in a minimal release module for `wasm32-unknown-unknown`, relative to the same module without a segmenter. The default renderer module is 1.98 MB after gzip. Seven place names in the four scripts were split with each method and compared with `Intl.Segmenter` in Node.js 26.13.0.

| Method | Added after gzip | Boundaries |
| --- | ---: | --- |
| `WordSegmenter::new_dictionary`, used by `word-breaks` | 2.23 MB | Same as `Intl.Segmenter` in the seven names |
| `LineSegmenter::new_dictionary` | 0.67 MB | Same as `Intl.Segmenter` in the seven names |
| `WordSegmenter::new_lstm` | 0.32 MB | Some fall inside words, as in "รามาธิบ\|ดี" |
| `Intl.Segmenter` from the host | None for data | Reference |

The word dictionary also covers Chinese and Japanese, which do not need it for line breaks. Seven names are too few to judge quality. They only rule out the model as an exact replacement.

A wider comparison used 13,890 names from vector tiles of public maps, and counted only boundaries between two characters of these scripts. The names where each ICU4X dictionary segmenter differs from `Intl.Segmenter` in Node.js 26.13.0:

| Script | Names | `WordSegmenter` | `LineSegmenter` |
| --- | ---: | ---: | ---: |
| Thai | 9,571 | 2,437 | 2,436 |
| Khmer | 1,877 | 414 | 369 |
| Burmese | 1,502 | 301 | 302 |
| Lao | 940 | 208 | 208 |

The two are about equally close, so the smaller line dictionary loses nothing. In the differences we looked at, ICU4X more often splits inside a syllable when the dictionary lacks a word, as in "ဂျမာ\|း" and "เฎ\|า\|ะ". The core therefore ignores a break before a combining mark or the vowel sign am. Other vowel letters that cannot start a line, such as "า", still can.

## Direction

The core has one narrow entry point, `Renderer::set_word_breaker`. It takes a function that returns the byte offsets where words start, and asks it only about labels too long for one line with text in these scripts. Each distribution chooses the implementation:

| Distribution | Implementation |
| --- | --- |
| Rust, Python, Swift and the Node.js addon | The `word-breaks` Cargo feature. Except in the core crate, `font-faces` enables it. Off by default. |
| `@ml2drender/wasm` | `Intl.Segmenter` through the synchronous import `ml2drender.word_starts` (done) |
| Hosts with neither | One line, as today |

A Cargo feature alone does not serve npm users, who receive a built module. Shipping the dictionary to everyone would add about a third to the download, and a second module would multiply builds and tests. A general plugin interface is not needed for this: line breaking is the only behavior to replace so far, and `loadGlyphs` and `imageDecoder` already cover fonts and images.

## `Intl.Segmenter` in the Wasm package

Measured on 2026-12-31 against the same commit without it. The module grew by 1.9 KB after gzip. Node.js 26.13.0, Chrome, Bun, the JavaScriptCore of macOS and workerd split five names in the four scripts in the same places. The first label took 8 ms in Node.js, which loads the segmenter then, and later ones about 6 µs each.

Five public styles were drawn in Bangkok, Vientiane, Phnom Penh and Yangon at two zoom levels with `lineBreaking: 'gl-js'`. Of the 40 pictures, 16 changed, and all 16 came closer to GL JS 6.23.1. In Bangkok on OpenFreeMap Liberty at zoom 15.2, pixels that differ by more than 64 fell from 2.56% to 1.37%. Much of the rest comes from GL JS drawing these scripts with local fonts.

An 800×600 render of Bangkok retired 3–4% more instructions, with different labels on the map. Berlin stayed within the difference between two runs of the same module.

The build with `font-faces` asks the host too, so it no longer carries the dictionary. It shrank from 4.99 MB to 2.78 MB after gzip, and its initial memory from 80 to 32 pages. With Noto fonts declared for Thai, Khmer and Burmese, 23 of 24 views of the four cities stayed identical. In the other, one Bangkok label breaks at a better place.

A host that instantiates the module directly has to supply `ml2drender.word_starts`. Returning 0 keeps one line, as `@ml2drender/testing` does.

## Next checks

1. Switch `word-breaks` to the line dictionary and measure the linked packages. The figures above come from a minimal module.
2. Reject more breaks that no dictionary should make: before Thai and Lao vowels that follow a consonant, and after those written before one.
3. Check the dictionaries of `Intl.Segmenter` in Deno and Firefox.
