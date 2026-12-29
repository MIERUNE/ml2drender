---
type: Measurement
title: "Style-declared OpenType fonts"
status: stable
---

# Style-declared OpenType fonts

Measured on macOS arm64 with Rust 1.100.1, Node 26 and GL JS fixtures `e99b5baab`. The initial baseline was `a25cba8` with the SIMD occlusion fix from `b3912f8`. Review checks used `75797ec` after the fix and the updated render quality runner landed in #214. The size comparison uses `28c8c53`, including the collision debug fixtures added by #217.

## Behavior

The `font-faces` Cargo feature is opt-in. Every host can provide files using the same resource loop as for a glyph PBF. Resolution follows the order of `text-font`, then file order within each family. The first requested character selects a file by Unicode range. Failed files and missing characters fall through to subsequent files and then PBF. A style may omit `glyphs`.

The `is-supported-script` expression runs before files are available. It can discover a complex script covered by an explicit style declaration. As the expression receives no font stack, this checks declared coverage across all families. Actual file coverage is checked when each font arrives.

Rust shapes one grapheme cluster at a time with harfrust, including clusters that span formatted sections. The first section owns the cluster's paint. If the font cannot shape a cluster, individually drawable characters survive. Vertical alternates use the OpenType `vert` feature. The outline path uses skrifa light hinting for TrueType and swash for CFF. It generates a 48 px signed distance field with a six-pixel border and a 16 px distance range. The existing placement and collision code works in 24 px glyph units. The renderer uses dictionary word breaks for Thai, Khmer and Myanmar text.

This path has no OS or browser font discovery. It does not shape entire runs across clusters. It accepts single-face TTF, OTF and WOFF2 files. Font collections, WOFF1, browser font substitution and arbitrary variation settings are outside the tested scope.

## Results

The native runner evaluated 1,866 upstream cases with each configuration. With the feature disabled, 1,218 passed, 14 had known failures and 634 were skipped. With the feature enabled, 1,222 passed, 14 had known failures and 630 were skipped. All 11 projected snapshots passed. All 1,243 cases rendered in both builds had identical RGBA hashes. Repeating each render on the same renderer reproduced the original RGBA in all 1,243 default cases and all 1,247 cases with the feature enabled.

After merging the layer edits on `7774d8d` (#213), both native builds rendered 56 additional GL JS cases. Repeating the release runs below gave 1,274 passes and 578 skips by default, and 1,278 passes and 574 skips with `font-faces`. The same 14 known failures stayed within their limits. Including 11 projected snapshots, all 1,299 shared cases had identical statuses and RGBA hashes across builds. The four cases below account for all additions. Reuse checks passed for all 1,299 and 1,303 cases respectively.

The following counts use the GL JS pixelmatch threshold against `expected-ubuntu.png`. Both native and SIMD Wasm passed all four upstream cases. All four exceed the separate project defaults of zero differing pixels and HyAB RMSE at most 0.005. The [per-case limits](https://github.com/MIERUNE/ml2drender/blob/b8b9f02dd619a5f69e3ce8ae1738e495489f1db0/crates/cli/tests/font-faces.json) record these four new baselines, rounding RMSE up to six decimals. They only apply to builds that opt in. An upstream failure still fails the check.

| Case | Native pixels | Wasm pixels | Upstream limit | Native HyAB RMSE |
| --- | ---: | ---: | ---: | ---: |
| `font-faces/complex-scripts` | 30 | 30 | 42 | 0.00881048 |
| `font-faces/vertical-alternates` | 9 | 9 | 100 | 0.00980249 |
| `font-faces/vertical-forms` | 26 | 26 | 52 | 0.00630853 |
| `text-field/formatted-grapheme-sections` | 14 | 14 | 16 | 0.01081504 |

Native and Wasm produced identical RGBA for the first three cases. The last differed at 5 of 65,536 pixels by at most one channel level. The Wasm test also checks that a missing combining mark leaves the base letter visible.

## Review checks

The first version selected the first file containing a cluster's base. A regression test renders `A` plus U+0301 with the Noto Khmer subset first and Latin second. Only the second file can shape the combination. The label now matches the all-Latin reference exactly. Resolution tries loaded files in declaration order before splitting a failed cluster into scalars.

For Arabic, the PBF path has already selected contextual presentation forms when it requests glyphs. A declaration covering the original Arabic letters can now satisfy the same request. A loaded face always receives the logical text instead: the letters with joining context on the relevant side, the two letters of a lam-alef ligature with the lam's marks between them, and base marks instead of mark presentation forms. Fonts often lack those forms, and Noto Naskh Arabic draws them on a tatweel. No English language override is applied. This remains per-cluster shaping. Joining context does not implement all substitutions and positioning across an entire run.

The optional Wasm check uses an explicitly supplied local font and `hb-subset` to remove the presentation-form mappings in memory. With macOS Arial, five labels (بب, بيت, بلا, لا, سلام) produced identical RGBA with an unrestricted font, a U+0600–06FF declaration and the corresponding subset. All three variants requested one file per renderer and reproduced their first frame on redraw. Before the fix, the restricted declaration requested no font for these labels and left them blank. The equivalence check is specific to a font whose presentation forms correspond to its GSUB substitutions.

```sh
node scripts/test-font-faces.ts '/System/Library/Fonts/Supplemental/Arial.ttf'
```

Normal and vertical glyphs now use the same selected face and compare directly even if the caller holds the last reference to the normal mask. The prior immediate lookup did not reproduce an eviction between those two calls. The test explicitly evicts the normal bitmap before comparison.

WOFF2 directory lengths use minimal 32-bit UIntBase128 on both targets. When all tables are untransformed, the decoder writes each table straight into its final aligned location in the sfnt. It checks the stream length, rejects duplicate tags and rebuilds the directory and checksums. Transformed tables still go through a bounded Brotli preflight because the reconstruction library reads to EOF without an output cap. It receives only the checked compressed stream.

TrueType and CFF masks validate control points, command limits, placement and byte lengths. The swash checks run after outline extraction. They do not bound the work inside the font libraries.

## Costs

| Wasm profile with default encoders and SIMD | Bytes | gzip -9 bytes |
| --- | ---: | ---: |
| Default, based on `28c8c53` | 4,037,824 | 1,452,197 |
| `font-faces`, based on `28c8c53` | 9,287,297 | 4,399,336 |

### WOFF2 decoding

The 16 MiB Noto Serif CJK file in the two vertical tests contains untransformed tables. The old implementation decompressed them twice. All seven WOFF2 fixtures produced byte-identical sfnt data with the old implementation, the new path and the reference decoder. The CJK result contains 24,573,840 bytes.

The fixtures contain no TrueType file with untransformed `glyf` and `loca`. A unit test re-encodes each fixture's reference sfnt with every table untransformed and checks that the single pass keeps every table and checksum. It lays tables out in stream order. The reference decoder moves `loca` after `glyf`, so these outputs are equivalent but not byte-identical.

fontTools 4.60.2 also encoded twelve system fonts (ten TrueType from macOS `Supplemental`, two Noto CFF) three ways: its defaults, no table transforms, and with `hmtx` transformed. All defaults and untransformed files decoded, and their faces loaded. None was rejected for its `totalSfntSize`, though transformed TrueType output differs from that field by up to 19,020 bytes. Both decoders reject transformed `hmtx`, which `woff2-patched` does not support. These files are not committed. To repeat this, run `fontTools.ttLib.woff2.compress(src, dst, transform_tables=...)` with the default set, `set()` and `{"glyf", "loca", "hmtx"}`, then pass each file to `decode::sfnt` and `woff2_patched::convert_woff2_to_ttf`.

A native `rustc -O` harness called `decode::sfnt` from the two revisions before and after the single-pass change with the same input slice and 32 MiB limit. After checking the output once, it timed eight pairs with alternating order, excluding file I/O, comparisons and freeing the result. Median wall times for that file were 494 ms and 248 ms. The machine was also running builds, so these timings are indicative.

The following comparison used the earlier opt-in Wasm build on `75797ec` and the current opt-in build on `28c8c53`. It includes two intervening changes to the renderer. Each of six pairs ran the same JS script in fresh Node processes with the module order reversed every pair. Times are median first views with a fresh renderer, local files and a precompiled module. Memory is the Wasm linear memory size after that view, before encoding a PNG. The script excludes network delay, JS heap usage and parallel workers.

| Case | Earlier | Current | Earlier memory | Current memory |
| --- | ---: | ---: | ---: | ---: |
| Complex scripts | 55.0 ms | 52.2 ms | 7.00 MiB | 7.00 MiB |
| Vertical alternates | 462.2 ms | 225.0 ms | 77.00 MiB | 49.50 MiB |
| Vertical forms | 459.1 ms | 214.3 ms | 77.00 MiB | 49.50 MiB |
| Formatted sections | 3.2 ms | 3.2 ms | 5.19 MiB | 5.19 MiB |

The per-renderer limits are 32 MiB per file, 96 MiB of retained decoded font bytes and a second-chance glyph lookup cache of 8,192 entries or 4 MiB of bitmap storage, whichever fills first. A lookup marks an entry for one more sweep. Eviction swaps the victim out without shifting the other entries. Active symbol buckets can keep evicted glyphs alive. Font metadata, shaping, decoding and temporary rasterization buffers also consume memory. Process peak memory was not measured. The host controls which font URLs and file bytes to provide.

Labels whose characters no declared face covers keep the PBF fast path. Thai, Myanmar and Khmer text still takes the full path for word breaks. In a native release build, 20,000 Latin point labels in one 512 px tile took 16.3 ms to lay out and render with no `font-faces`. With a face for `Noto Sans Regular` limited to `U+0900-097F`, they took 29.4 ms before this check and 16.8 ms after it. Each figure is the best of five renders after the glyph and font requests failed. The outputs of all 1,866 render cases were unchanged.

### Decoding files in parts

`Renderer::provide_part(url, part, total)` accepts a file in ordered parts. Calling `provide(url, None)` ends an interrupted transfer. A full response through `provide` also discards the partial buffer for that URL. A later request for the same resource starts at byte zero. For a declared font, untransformed WOFF2 tables, including every CFF font, pass through the streaming brotli decoder straight into the final sfnt. Only the header and table directory, at most 1,968 bytes, are buffered. Transformed `glyf` and plain sfnt files are collected and decoded at the end as before. The JS package recognizes WOFF2 by the `wOF2` signature in the response and copies files larger than 1 MiB into WASM in 1 MiB parts. All other responses use a single `provide` call. Splitting a GeoJSON file would keep a transfer buffer alongside the copy reassembled by the core.

The 16 MiB Noto Serif CJK fixture shows the effect of streaming.

| Measurement | Whole file | 1 MiB parts |
| --- | ---: | ---: |
| Native peak heap while loading and drawing | 44.77 MiB | 29.78 MiB |
| Native live heap after drawing | 24.59 MiB | 24.59 MiB |
| Wasm linear memory after the first view | 49.50 MiB | 34.56 MiB |

The remaining peak is the 23.4 MiB decoded sfnt, which the outlines need, about 5.4 MiB of brotli decoder state and one part. The images were identical. First-view times stayed within run-to-run variation (222–233 ms before, 218–229 ms after, three runs each).

The native column uses a counting global allocator around `Renderer::provide` or `provide_part` and the first render of a one-label style. It excludes the host's own copy of the file and counts a renderer-owned copy of each input, as the WASM bindings make one. The WASM column is `memory.buffer.byteLength` after `renderTile` of the same style through `MapRenderer` with a `font-faces` module. `scripts/test-font-faces.ts` reports the same 34.56 MiB for both vertical cases. A unit test decodes every WOFF2 fixture, its decoded sfnt and an untransformed re-encoding in parts as small as one byte and compares them with whole-file decoding, including truncated, extended and over-limit input.

As a control, I compared the JS wrapper at `3187518` with WOFF2-only chunking, using the same default Wasm module and fresh renderers under Node 26.13 on macOS arm64. A single GeoJSON point padded with whitespace to 8 MiB used 10.56 MiB with chunking and 9.50 MiB with one copy. For a 1,416,794-byte collection of 8,000 points the peaks were 15.06 and 14.69 MiB. The GL JS `tiles/osm/1-0-0.pbf` fixture stayed at 7.25 MiB. In each pair the first render produced identical RGBA.

### Default Wasm build and repeated draws

The Bright view at z16.5 and 17° bearing reached 167 Wasm pages (10.4 MiB) on `7774d8d` and 232 pages (14.5 MiB) on `5263911`. The extra 65 pages appeared on the third draw. The 1024 × 1024 RGBA output used a different buffer address on that draw. Memory then stayed flat.

The default build now processes sources before compiling layers and creates the PBF text string after line breaking. Together these restored the 167-page peak. Restoring just one of the two allocation orders still reached 232 pages. All five builds produced identical pixels. Timing differences were inconclusive.

To reproduce, build each checkout with `cargo build --locked -p ml2drender-wasm --profile wasm --target wasm32-unknown-unknown`. With the fixtures and TypeScript installed in the current checkout, run `node scripts/bench.ts base=../base head=. --filter 'bright z16[.]5' --paired --thread-cpu --samples 15`. For the two intermediate builds, apply only the change in `crates/core/src/lib.rs` or only the one in `crates/core/src/symbol/shaping.rs` to `5263911`.

## Reproduction

In a fresh checkout, `sh scripts/fetch-fixtures.sh` populates the fixtures. If the pinned GL JS and real-world fixtures are already present, only `python3 scripts/fetch-font-faces.py` is needed. It checks the Fontsource package hashes from the matching GL JS lockfile and extracts six Noto subsets with their licenses.

```sh
cargo test --release --locked -p ml2drender -p ml2drender-cli --features font-faces
ML2D_VERIFY_REUSE=1 cargo run --release --locked -p ml2drender-cli --features font-faces -- render-tests
cargo build --locked -p ml2drender-wasm --profile wasm --target wasm32-unknown-unknown --features font-faces
node scripts/test-font-faces.ts
file=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
wc -c "$file"
gzip -n -9 -c "$file" | wc -c
```

The Wasm script calls the public JS API and the native CLI's `compare` command. It reads the local fixtures and, optionally, the supplied Arabic font. For the default build, save `target/test-report/render` first, omit `--features font-faces` from the Cargo commands and skip the Wasm font script. Compare case IDs, upstream status and RGBA hashes across the two render reports.
