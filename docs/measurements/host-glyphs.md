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

## Glyphs drawn from Noto in CI

A host without its own rasterizer can draw entries in Rust.
`LocalFont::new(bytes)` decodes an OpenType, TrueType or WOFF2 font and
`LocalGlyphs::insert_from_font(stack, text, &font)` draws one grapheme with
the declared-font rasterizer. The bitmap and metrics have the layout above.
It returns `Ok(false)` when the font cannot draw the grapheme.

The `font-faces` render-test runner uses this path by default.
`crates/cli/tests/local-glyphs.json` maps the three font stacks of the six
local-glyph cases to the OFL Noto subsets that `scripts/fetch-font-faces.py`
installs, and lists the 22 graphemes in those cases. No test IDs, placement data or
reference images reach the renderer. The table is the same for every case.
Only the 400 weight is installed, so the `Open Sans Semibold` stack also uses it.

The table compares rendering against the GL JS `e99b5baab` images (2026-12-22, base `59c54a5`).

| Case | Without host glyphs | Noto in Rust | Chrome TinySDF (macOS) |
| --- | --- | --- | --- |
| text-local-glyphs/complex-script | fail, diff 0.02347 | **pass**, 57 px | pass, 0 px |
| symbol-placement/point-polygon-high-zoom | fail, diff 0.00026 | **pass**, 19 px | pass, 40 px |
| is-supported-script/filter | fail, diff 0.02100 | fail, diff 0.01343 | pass, 0 px |
| is-supported-script/layout | fail, diff 0.03809 | fail, diff 0.01343 | pass, 0 px |
| regressions/mapbox-gl-native#11729 | fail, diff 0.00925 | fail, diff 0.00433 | pass, 0 px |
| icon-text-fit/image-in-text | fail, diff 0.09363 | fail, diff 0.04272 | fail, 107 px |

"diff" is the GL JS fraction of differing pixels. The Chrome column is the
earlier browser-atlas prototype and is not run in CI. The two passing cases
have [local glyph limits](../../crates/cli/tests/local-glyph-limits.json)
that replace the two known failures in `font-faces` builds. Both cases stay
in the common coverage list. The default PBF-only build keeps its existing
limits. All other cases render identical images with and without the Noto table.

The [declared font cases](../../crates/cli/tests/font-faces.json) are separate.
`scripts/test-font-faces.ts` verifies that each one actually requests a
WOFF2 file. The two local glyph cases get their glyphs from the host.

On macOS arm64 the native and WASI SIMD runners with `font-faces` agreed on
all 1,877 outcomes, including skips and projected snapshots. Both measured
57 and 19 differing pixels for the two new passes. The RGBA hashes for
`complex-script` differed between targets (HyAB RMSE 0.01654609 and
0.01654607). Within each build, all 1,486 redraws matched the first frame.

The reference images draw the bold Devanagari and Khmer cases with a heavier
face. Its advances match Noto 400, but the outlines differ. The 600 and 700
`@fontsource` weights increased the difference: Devanagari 0.01440 and
0.02045, Khmer 0.01161 and 0.01207. Outline emboldening of the 400 weight
(0.5 to 2 texels, as in browser synthetic bold) gave at best 0.00934 and
0.00325. Neither change was adopted.

### Reproducing

```sh
sh scripts/fetch-fixtures.sh
cargo build --release --locked -p ml2drender-cli --features font-faces
ML2D_VERIFY_REUSE=1 target/release/ml2drender render-tests          # Noto table
ML2D_LOCAL_GLYPHS= target/release/ml2drender render-tests           # no host glyphs
```

To repeat the Noto comparison on WASI SIMD, run the same CLI under Node.

```sh
cargo build --locked -p ml2drender-cli --features font-faces --profile wasm --target wasm32-wasip1
node scripts/render-wasm.ts
```

`ML2D_LOCAL_GLYPHS` set to a path replaces the Noto table with a JSON object
mapping font stack strings to arrays of records. A record has `text`,
`metrics`, `data` (a byte array), and the padded bitmap `width` and `height`.
An empty value disables host glyphs. Expect the two cases above to fail
against their font-faces limits when host glyphs are disabled.
