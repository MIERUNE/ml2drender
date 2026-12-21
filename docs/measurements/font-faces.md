# Style-declared OpenType fonts

Measured on macOS arm64 with Rust 1.100.1, Node 26 and GL JS fixtures
`e99b5baab`. The initial baseline was `a25cba8` with the SIMD occlusion
fix from `b3912f8`. Review checks used `75797ec` after the fix and the
updated render quality runner landed in #214. The final comparison uses
`28c8c53`, including the collision debug fixtures added by #217.

## Behavior

The `font-faces` Cargo feature is opt-in. Every host can provide files using the
same resource loop as for a glyph PBF. Resolution follows the order of
`text-font`, then file order within each family. The first requested character
selects a file by Unicode range. Failed files and missing characters fall
through to subsequent files and then PBF. A style may omit `glyphs`.

The `is-supported-script` expression runs before files are available. It can
discover a complex script covered by an explicit style declaration. As the
expression receives no font stack, this checks declared coverage across all
families. Actual file coverage is checked when each font arrives.

Rust shapes one grapheme cluster at a time with harfrust, including clusters
that span formatted sections. The first section owns the cluster's paint.
If the font cannot shape a cluster, individually drawable characters survive.
Vertical alternates use the OpenType `vert` feature. The outline path uses
skrifa light hinting for TrueType and swash for CFF. It generates a 48 px
signed distance field with a six-pixel border and a 16 px distance range.
The existing placement and collision code works in 24 px glyph units.
The renderer uses dictionary word breaks for Thai, Khmer and Myanmar text.

This path has no OS or browser font discovery. It does not shape entire runs
across clusters. It accepts single-face TTF, OTF and WOFF2 files. Font
collections, WOFF1, browser font substitution and arbitrary variation settings
are outside the tested scope.

## Results

The native runner evaluated 1,866 upstream cases with each configuration.
With the feature disabled, 1,218 passed, 14 had known failures and 634 were
skipped. With the feature enabled, 1,222 passed, 14 had known failures and
630 were skipped. All 11 projected snapshots passed. All 1,243 cases
rendered in both builds had identical RGBA hashes. Repeating each render
on the same renderer reproduced the original RGBA in all 1,243 default
cases and all 1,247 cases with the feature enabled.

The following counts use the GL JS pixelmatch threshold against
`expected-ubuntu.png`. Both native and SIMD Wasm passed all four upstream
cases. All four exceed the separate project defaults of zero differing
pixels and HyAB RMSE at most 0.005. The [per-case limits](../../crates/cli/tests/font-faces.json)
record these four new baselines, rounding RMSE up to six decimals. They only
apply to builds that opt in. An upstream failure still fails the check.

| Case | Native pixels | Wasm pixels | Upstream limit | Native HyAB RMSE |
| --- | ---: | ---: | ---: | ---: |
| `font-faces/complex-scripts` | 30 | 30 | 42 | 0.00881048 |
| `font-faces/vertical-alternates` | 9 | 9 | 100 | 0.00980249 |
| `font-faces/vertical-forms` | 26 | 26 | 52 | 0.00630853 |
| `text-field/formatted-grapheme-sections` | 14 | 14 | 16 | 0.01081504 |

Native and Wasm produced identical RGBA for the first three cases. The last
differed at 5 of 65,536 pixels by at most one channel level. The Wasm test
also checks that a missing combining mark leaves the base letter visible.

## Review checks

The first version selected the first file containing a cluster's base.
A regression test renders `A` plus U+0301 with the Noto Khmer subset first
and Latin second. Only the second file can shape the combination. The label
now matches the all-Latin reference exactly. Resolution tries loaded files
in declaration order before splitting a failed cluster into scalars.

For Arabic, the PBF path has already selected contextual presentation forms
when it requests glyphs. A declaration covering the original Arabic letters
can now satisfy the same request. A loaded face can use the presentation
form directly. If the font only maps the base characters, harfrust receives
the letters with joining context on the relevant side, including the two
letters of a lam-alef ligature. No English language override is applied.
This remains per-cluster shaping. Joining context does not implement all
substitutions and positioning across an entire run.

The optional Wasm check uses an explicitly supplied local font and
`hb-subset` to remove the presentation-form mappings in memory. With
macOS Arial, five labels (بب, بيت, بلا, لا, سلام) produced identical
RGBA with an unrestricted font, a U+0600–06FF declaration and the
corresponding subset. All three variants requested one file per renderer
and reproduced their first frame on redraw. Before the fix, the restricted
declaration requested no font for these labels and left them blank.
The equivalence check is specific to a font whose presentation forms
correspond to its GSUB substitutions.

```sh
node scripts/test-font-faces.ts '/System/Library/Fonts/Supplemental/Arial.ttf'
```

Normal and vertical glyphs now use the same selected face and compare
directly even if the caller holds the last reference to the normal mask.
The prior immediate lookup did not reproduce an eviction between those
two calls. The test explicitly evicts the normal bitmap before comparison.

WOFF2 directory lengths use minimal 32-bit UIntBase128 on both targets.
The bounded Brotli preflight remains because the decoder reads to EOF and
does not expose an output cap. It receives only the checked compressed
stream. TrueType and CFF masks validate control points, command limits,
placement and byte lengths. The swash checks run after outline extraction.
They do not bound the work inside the font libraries.

## Costs

| Wasm profile with default encoders and SIMD | Bytes | gzip -9 bytes |
| --- | ---: | ---: |
| Initial default | 4,032,087 | 1,448,048 |
| Initial `font-faces` | 9,273,056 | 4,392,350 |
| Reviewed `font-faces` on #214 | 9,279,242 | 4,394,891 |

Each initial Node case used a fresh renderer, local files and a precompiled Wasm
module. The script sampled the linear memory size after the first view and
before encoding a PNG. Timings are indicative single observations. The
reviewed build reproduced these four memory sizes and pixel counts. Its
timings varied under concurrent builds, so no speedup is inferred.

| Case | First view | Wasm linear memory |
| --- | ---: | ---: |
| Complex scripts | 52.1 ms | 7.00 MiB |
| Vertical alternates | 416.4 ms | 77.00 MiB |
| Vertical forms | 391.1 ms | 77.00 MiB |
| Formatted sections | 2.9 ms | 5.19 MiB |

Each vertical case loaded the 16 MiB Noto Serif CJK WOFF2 file. The
implementation checks the Brotli output length in a bounded pass before
the decoder expands it again. The measurements exclude network delay,
JS heap usage and parallel workers.

The per-renderer limits are 32 MiB per file, 96 MiB of retained decoded
font bytes and a second-chance glyph lookup cache of 8,192 entries or 4 MiB of
bitmap storage, whichever fills first. A lookup marks an entry for one more
sweep. Eviction swaps the victim out without shifting the other entries.
Active symbol buckets can keep
evicted glyphs alive. Font metadata, shaping, decoding and temporary
rasterization buffers also consume memory. Process peak memory was not measured.
The host controls which font URLs and file bytes to provide.

Labels whose characters no declared face covers keep the PBF fast path.
Thai, Myanmar and Khmer text still takes the full path for word breaks.
In a native release build, 20,000 Latin point labels in one 512 px tile took
16.3 ms to lay out and render with no `font-faces`. With a face for
`Noto Sans Regular` limited to `U+0900-097F`, they took 29.4 ms before
this check and 16.8 ms after it. Each figure is the best of five renders
after the glyph and font requests failed. The outputs of all 1,866 render
cases were unchanged.

## Reproduction

In a fresh checkout, `sh scripts/fetch-fixtures.sh` populates the fixtures.
If the pinned GL JS and real-world fixtures are already present, only
`python3 scripts/fetch-font-faces.py` is needed. It checks the Fontsource
package hashes from the matching GL JS lockfile and extracts six Noto
subsets with their licenses.

```sh
cargo test --release --locked -p ml2drender -p ml2drender-cli --features font-faces
ML2D_VERIFY_REUSE=1 cargo run --release --locked -p ml2drender-cli --features font-faces -- render-tests
cargo build --locked -p ml2drender-wasm --profile wasm --target wasm32-unknown-unknown --features font-faces
node scripts/test-font-faces.ts
file=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
wc -c "$file"
gzip -n -9 -c "$file" | wc -c
```

The Wasm script calls the public JS API and the native CLI's `compare`
command. It reads the local fixtures and, optionally, the supplied Arabic
font. For the default build, save
`target/test-report/render` first, omit `--features font-faces` from the Cargo
commands and skip the Wasm font script. Compare case IDs, upstream status
and RGBA hashes across the two render reports.
