---
type: Measurement
title: "Host-provided glyphs"
status: stable
---

# Host-provided glyphs

The optional `font-faces` build accepts a host's precomputed SDF bitmaps. The host owns font selection, rasterization, and the right to use those fonts. No fonts, reference images, or platform drawing libraries are bundled. Hosts can also draw the entries in Rust from a font they supply.

## Input

In the Wasm package, compile the module with `font-faces` and pass the table when initializing the renderer. For example, given a bitmap for a single glyph with an 8 × 8 ink box at 24 px per em, the padded 2× bitmap is 28 × 28.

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

In Rust, add records using `LocalGlyphs::insert(stack, text, metrics, data)` and pass the table to `CompiledStyle::compile_with_local_glyphs(json, &table)`. Use `Renderer::from_style` for a new renderer or `set_compiled_style` to replace a snapshot. An empty table has the same behavior as ordinary compilation.

- The key is a nonblank, comma-joined font stack and one horizontal grapheme cluster, at most 256 UTF-8 bytes, with no control characters. Matching is exact. The last entry for a key wins.
- Supply GL JS StyleGlyph metrics at 24 px per em. Width and height are unpadded multiples of half a pixel from 0 to 250. Left, top and advance are finite with absolute value at most 512.
- The bitmap contains one unsigned distance byte per texel in row-major order at 48 px per em. Include six texels of padding on each side, giving `(2 * width + 12) * (2 * height + 12)` bytes. No per-row padding.
- JS copies the input before awaiting module initialization. A module without the feature rejects a nonempty table at initialization. Invalid records fail when the style is compiled, normally on the first render.

## Selection and lifetime

Declared font faces get first choice. For a single character supported by PBF, an available range takes precedence even if that range omits the character. Missing endpoints, failed ranges, and complex clusters can use a host glyph. Progressive frames wait for the selected declared font or the ordinary character's PBF range to finish loading before using a fallback. An unrelated pending range does not block other glyphs.

In JS, a session keeps the glyphs of its `localGlyphs` option when its style changes, and each `MapRenderer` keeps those given to `init`. A new session or renderer can use others. In Rust, use `set_compiled_style` to install a style with its own snapshot. Calling `set_style` with plain JSON compiles a style without host glyphs.

Inline GeoJSON filters can evaluate `is-supported-script` during compilation. That expression has no stack parameter, so it recognizes a supplied cluster from any stack. Drawing still looks up the exact stack. The renderer does not request new local glyphs as tiles arrive. Initialize a new snapshot to add characters. Applications should bound the table to the labels they need. Vertical alternates remain a feature of declared fonts.

## Checking the optional path

Run the Rust workspace tests with `--features font-faces`. After building the optional CLI and Wasm targets as described in the README, run `node scripts/test-font-faces.ts` to check both declared fonts and an in-memory synthetic glyph. The latter tests mutation of caller buffers, separation between cached styles, and rejection of truncated bitmaps.

## Local fonts in CI

A host can use `LocalFont::new(bytes)` to decode an OpenType, TrueType or WOFF2 font. `LocalGlyphs::insert_from_font(stack, text, &font)` draws one grapheme in Rust and returns `Ok(false)` if it cannot be drawn. By default this uses the declared-font rasterizer. Two optional settings change the ink mask while retaining the shaped advances.

- `with_unhinted_outlines()` draws the original outlines at 48 px per em with quarter-texel vertical positioning.
- `with_synthetic_bold()` uses the same vertical grid, strokes the outline at 0.03 em and composites the fill over it. It increases partial coverage once per complete grapheme, before the distance transform.

The `font-faces` runner uses the same [font table](https://github.com/MIERUNE/ml2drender/blob/b8b9f02dd619a5f69e3ce8ae1738e495489f1db0/crates/cli/tests/local-glyphs.json) for the entire suite. It lists three stacks and 22 graphemes. The regular Latin fallback uses unhinted Arimo 400, which has Arial-compatible metrics. The semibold stack uses the 400 weight of Noto Sans Devanagari and Khmer 2.001 from `notofonts/noto-fonts` at `20bc59189`. The regular Devanagari stack keeps its WOFF2 subset and default rasterizer. `scripts/fetch-font-faces.py` verifies the SHA-512 digests of the TrueType files, their license and the Fontsource packages before installing them. The fonts for styles with [declared faces](https://github.com/MIERUNE/ml2drender/blob/b8b9f02dd619a5f69e3ce8ae1738e495489f1db0/crates/cli/tests/font-faces.json) remain unchanged.

### Render comparison on 2026-12-23

GL JS 6.22.0 (`e99b5baab`), macOS arm64. Counts are pixelmatch differences against the upstream images. The baseline and the updated renderer both use `font-faces` on top of `main` at `1387a0c`. The last column replaces the 14 semibold clusters with TinySDF masks drawn by Chrome 159.0.8154.113 on the same machine. The other two stacks still use Rust. A zero count allows small color and edge differences.

| Case | Baseline | Rust | Rust + Chrome |
| --- | ---: | ---: | ---: |
| text-local-glyphs/complex-script | 57 | 57 | 57 |
| symbol-placement/point-polygon-high-zoom | 19 | 0 | 0 |
| is-supported-script/filter | 220 | 3 | 0 |
| is-supported-script/layout | 220 | 3 | 0 |
| regressions/mapbox-gl-native#11729 | 284 | 5 | 0 |
| icon-text-fit/image-in-text | 700 | 0 | 0 |

The Rust table passes all six cases. `icon-text-fit/image-in-text` meets the default quality limits with HyAB RMSE 0.002553. The [local limits](https://github.com/MIERUNE/ml2drender/blob/b8b9f02dd619a5f69e3ce8ae1738e495489f1db0/crates/cli/tests/local-glyph-limits.json) also require zero pixelmatch differences for the polygon case. The three semibold cases are limited to 3, 3 and 5 differences, below the GL JS allowances of 4, 4 and 16. All six IDs remain in the common coverage list. The PBF-only build retains its own limits.

Across the 1,475 upstream comparisons with `font-faces`, the native pass count rose from 1,462 to 1,466. Five image hashes changed, all with lower pixelmatch counts and HyAB RMSE. The optional Chrome overlay changed three images without changing the number of passes. WASI SIMD matched the native outcomes and the counts in this table. All 11 projected snapshots passed and each of the 1,486 redraws matched the first render within its build. See the [Metal comparison](gl-js-metal.md#checking-the-remaining-nine-cases) for the nine remaining upstream differences.

The default PBF build passed 1,456 of 1,471 upstream comparisons in both revisions. All 1,482 image hashes, including the 11 projected snapshots, were identical between the two native builds.

### Calibrating synthetic bold

Actual Noto weights 600 and 700 changed the shaped advances and increased the pixelmatch difference. Synthetic bold uses the regular face metrics. At 48 px per em the initial 1.5 texel stroke with the declared WOFF2 subsets produced 58 differences for each Devanagari case and 40 for Khmer. Using the 2.001 outlines with the same stroke reduced those counts to 54 and 24. These outlines gave the same results as the regular faces from Ubuntu's `fonts-noto-core` version `20201225-2`.

The final stroke width and edge coverage are empirical. A single curve maps fractional coverage `a` to `1 - (1 - a)^(5/3)` for both scripts. It preserves empty and fully covered pixels. Applying it after composing all marks avoids repeatedly increasing coverage where the marks overlap. With the 0.03 em stroke, varying the exponent from 1.625 through 1.75 kept both scripts within tolerance in the native trials. The resulting default for synthetic bold gave HyAB RMSE 0.004254 for Devanagari and 0.003755 for Khmer. The curve is independent of the fixture, script, paint color and camera. The TinySDF distance transform is unchanged.

### Reproducing

From a checkout with the GL JS fixtures, refresh the fonts, then build the CLI for native and WASI SIMD.

```sh
python3 scripts/fetch-font-faces.py
cargo build --release --locked -p ml2drender-cli --features font-faces
ML2D_VERIFY_REUSE=1 target/release/ml2drender render-tests
cargo build --locked -p ml2drender-cli --features font-faces --profile wasm --target wasm32-wasip1
node scripts/render-wasm.ts
```

For the PBF comparison, build the native CLI without `--features font-faces` in each checkout, using separate Cargo target directories. Run the same `render-tests` command and compare the `status` and `hash` fields by `id` in each checkout's `target/test-report/render/results.json`.

For the optional host comparison, point `GLJS` at the checkout matching `fixtures/VERSION` with its Node dependencies installed. The capture uses its Puppeteer and TinySDF with the installed Chrome on macOS. Set `CHROME_PATH` to select another executable. The page runs offline and uses only the font stacks and grapheme inventory. No fixture IDs, placement data or reference images are involved in selecting glyphs.

```sh
GLJS=/absolute/path/to/maplibre-gl-js
atlas=$(node scripts/capture-local-glyphs.mjs "$GLJS") &&
  ML2D_LOCAL_GLYPH_OVERLAY="$atlas" ML2D_VERIFY_REUSE=1 target/release/ml2drender render-tests &&
  ML2D_LOCAL_GLYPH_OVERLAY="$atlas" node scripts/render-wasm.ts
```

`ML2D_LOCAL_GLYPH_OVERLAY` replaces individual stack and grapheme pairs in the Rust table. `ML2D_LOCAL_GLYPHS` replaces the entire table, and an empty value disables host glyphs. Use one setting at a time. Both accept a path to a JSON object mapping font stacks to arrays of records with `text`, `metrics`, `data` (a byte array) and padded bitmap `width` and `height`. The WASI runner stages a copy of the selected file under its test report directory. Neither the atlas nor platform fonts are shipped.
