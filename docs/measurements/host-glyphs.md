# Host-provided glyphs

The optional `font-faces` build accepts a host's precomputed SDF bitmaps.
The host owns font selection, rasterization, and the right to use those fonts.
No fonts, reference images, or platform drawing libraries are bundled.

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

For a local render-suite comparison, set `ML2D_LOCAL_GLYPHS` to the path of a
JSON object mapping font stack strings to arrays of records. A record has
`text`, `metrics`, `data` (a byte array), and the padded bitmap `width` and
`height`. Use the same table for all cases. The option is limited to the
`font-faces` test runner. Normal CI has no host table and retains the existing
expectations.
