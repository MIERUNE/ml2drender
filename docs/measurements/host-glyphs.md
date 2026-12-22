# Host-provided glyphs

The optional `font-faces` build accepts a host's precomputed SDF bitmaps.
The host owns font selection, rasterization, and the right to use those fonts.
No fonts, reference images, or platform drawing libraries are bundled.
Hosts can also draw the entries in Rust from a font they supply.

## Input

In the Wasm package, compile the module with `font-faces` and pass the table
when initializing the renderer. For example, given a bitmap for a single glyph
with an 8 × 8 ink box at 24 px per em, the padded 2× bitmap is 28 × 28.

```ts
const renderer = await MapRenderer.init(style, {
  wasm,
  localGlyphs: [{
    stack: 'Test', text: 'दे',
    metrics: { width: 8, height: 8, left: 0, top: -14, advance: 10 },
    data: sdf, // Uint8Array, 28 * 28 bytes
  }],
});
```

In Rust, add records using `LocalGlyphs::insert(stack, text, metrics, data)`
and pass the table to `CompiledStyle::compile_with_local_glyphs(json, &table)`.
Use `Renderer::from_style` for a new renderer or `set_compiled_style` to
replace a snapshot. An empty table has the same behavior as ordinary compilation.

- The key is a nonblank, comma-joined font stack and one horizontal grapheme
  cluster, at most 256 UTF-8 bytes, with no control characters. Matching is
  exact. The last entry for a key wins.
- Supply GL JS StyleGlyph metrics at 24 px per em. Width and height are
  unpadded multiples of half a pixel from 0 to 250. Left, top and advance
  are finite with absolute value at most 512.
- The bitmap contains one unsigned distance byte per texel in row-major
  order at 48 px per em. Include six texels of padding on each side, giving
  `(2 * width + 12) * (2 * height + 12)` bytes. No per-row padding.
- JS copies the input before awaiting module initialization. A module without
  the feature rejects a nonempty table at initialization. Invalid records
  fail when the style is compiled, normally on the first render.

## Selection and lifetime

Declared font faces get first choice. For a single character supported by
PBF, an available range takes precedence even if that range omits the
character. Missing endpoints, failed ranges, and complex clusters can use a
host glyph. Progressive frames wait for the selected declared font or the
ordinary character's PBF range to finish loading before using a fallback.
An unrelated pending range does not block other glyphs.

JS `setStyle` keeps the snapshot supplied to `MapRenderer.init`. A new
renderer can use another snapshot. In Rust, use `set_compiled_style` to
install a style with its own snapshot. Calling `set_style` with plain JSON
compiles a style without host glyphs.

Inline GeoJSON filters can evaluate `is-supported-script` during compilation.
That expression has no stack parameter, so it recognizes a supplied cluster
from any stack. Drawing still looks up the exact stack. The renderer does
not request new local glyphs as tiles arrive. Initialize a new snapshot to
add characters. Applications should bound the table to the labels they need.
Vertical alternates remain a feature of declared fonts.

## Checking the optional path

Run the Rust workspace tests with `--features font-faces`. After building
the optional CLI and Wasm targets as described in the README, run
`node scripts/test-font-faces.ts` to check both declared fonts and an
in-memory synthetic glyph. The latter tests mutation of caller buffers,
separation between cached styles, and rejection of truncated bitmaps.

## Local fonts in CI

A host can use `LocalFont::new(bytes)` to decode an OpenType, TrueType or
WOFF2 font. `LocalGlyphs::insert_from_font(stack, text, &font)` draws one
grapheme in Rust and returns `Ok(false)` if it cannot be drawn. By default
this uses the declared-font rasterizer. Two optional settings change the
ink mask while retaining the shaped advances.

- `with_unhinted_outlines()` draws the original outlines at 48 px per em
  with quarter-texel vertical positioning.
- `with_synthetic_bold()` strokes the outline at 1/32 em and composites
  the fill over it. It also uses the quarter-texel vertical grid.

The `font-faces` runner uses the same [font table](../../crates/cli/tests/local-glyphs.json)
for the entire suite. It lists three stacks and 22 graphemes. The regular
Latin fallback uses unhinted Arimo 400, which has Arial-compatible metrics.
The semibold stack uses Noto Sans Devanagari and Khmer 400 with synthetic
bold. The regular Devanagari stack uses the default rasterizer.
`scripts/fetch-font-faces.py` verifies the pinned Fontsource packages and
installs the OFL subsets and their licenses. The fonts for styles with
[declared faces](../../crates/cli/tests/font-faces.json) remain unchanged.

### Render comparison on 2026-12-23

GL JS 6.22.0 (`e99b5baab`), macOS arm64. Counts are pixelmatch differences
against the upstream images. The baseline is the `font-faces` build at
`348c815`. The last column replaces the 14 semibold clusters with TinySDF
masks drawn by Chrome 159.0.8154.113 on the same machine. The other two
stacks still use Rust. A zero count allows small color and edge differences.

| Case | Baseline | Rust | Rust + Chrome |
| --- | ---: | ---: | ---: |
| text-local-glyphs/complex-script | 57 | 57 | 57 |
| symbol-placement/point-polygon-high-zoom | 19 | 0 | 0 |
| is-supported-script/filter | 220 | 58 | 0 |
| is-supported-script/layout | 220 | 58 | 0 |
| regressions/mapbox-gl-native#11729 | 284 | 40 | 0 |
| icon-text-fit/image-in-text | 700 | 0 | 0 |

The Rust table brings three of the six cases within GL JS tolerance.
`icon-text-fit/image-in-text` now meets the default quality limits with
HyAB RMSE 0.002553. The [local limits](../../crates/cli/tests/local-glyph-limits.json)
also require zero pixelmatch differences for the polygon case and cap
both metrics at the improved values for the three remaining failures.
All six IDs remain in the common coverage list. The PBF-only build
retains its own limits. The optional browser run passes all six here.
Results depend on the installed fonts and browser version.

Across the 1,475 upstream comparisons with `font-faces`, the native pass
count rose from 1,462 to 1,463. Only five image hashes changed and each
improved on both metrics. The Chrome overlay changed three more outcomes
for 1,466 passes. WASI SIMD matched the native outcomes and the counts in
the table for each configuration. All 11 projected snapshots passed and
each of the 1,486 redraws matched its first render within each build.
See the [Metal comparison](gl-js-metal.md#checking-the-remaining-nine-cases)
for the remaining nine upstream differences.

Earlier experiments with the actual Noto 600 and 700 weights increased
the pixelmatch difference for both scripts. A synthetic stroke on
the 400 outlines preserves their advances. The remaining differences
are concentrated on the outlines of the platform fallback glyphs.

### Reproducing

From a checkout with the GL JS fixtures, refresh the fonts, then build
the CLI for native and WASI SIMD.

```sh
python3 scripts/fetch-font-faces.py
cargo build --release --locked -p ml2drender-cli --features font-faces
ML2D_VERIFY_REUSE=1 target/release/ml2drender render-tests
cargo build --locked -p ml2drender-cli --features font-faces --profile wasm --target wasm32-wasip1
node scripts/render-wasm.ts
```

For the optional host comparison, point `GLJS` at the checkout matching
`fixtures/VERSION` with its Node dependencies installed. The capture uses
its Puppeteer and TinySDF with the installed Chrome on macOS. Set
`CHROME_PATH` to select another executable. The page runs offline and
uses only the font stacks and grapheme inventory. No fixture IDs, placement
data or reference images are involved in selecting glyphs.

```sh
GLJS=/absolute/path/to/maplibre-gl-js
atlas=$(node scripts/capture-local-glyphs.mjs "$GLJS") &&
  ML2D_LOCAL_GLYPH_OVERLAY="$atlas" ML2D_VERIFY_REUSE=1 target/release/ml2drender render-tests &&
  ML2D_LOCAL_GLYPH_OVERLAY="$atlas" node scripts/render-wasm.ts
```

`ML2D_LOCAL_GLYPH_OVERLAY` replaces individual stack and grapheme pairs
in the Rust table. `ML2D_LOCAL_GLYPHS` replaces the entire table, and an
empty value disables host glyphs. Use one setting at a time. Both accept
a path to a JSON object mapping font stacks to arrays of records with
`text`, `metrics`, `data` (a byte array) and padded bitmap `width` and
`height`. The WASI runner stages a copy of the selected file under its
test report directory. Neither the atlas nor platform fonts are shipped.
