# Comparing the renderer with MapLibre GL JS on Metal

The upstream reference images come from SwiftShader, a software WebGL backend.
Some known failures are differences between SwiftShader and real GPUs. To tell
those apart from renderer bugs, capture the same fixtures with GL JS in Chrome on
a Mac (ANGLE Metal) and compare the renderer with them.

The captures are not checked in. The pixel limits in
[known-failures.json](../../crates/cli/tests/known-failures.json) already pin
each of these cases to its exact upstream difference, so any change in the
output shows up there. The Metal comparison only explains such a difference. It
never changes a verdict.

## Result (2026-12-22)

GL JS 6.22.0 (`e99b5ba`), Style Spec 27.6.0, Chrome 159.0.8154.108, ANGLE Metal
on an Apple M4 Pro. The renderer is main at `a183e15`, native. Pixelmatch uses the
fixture threshold. "RGBA" counts pixels with any changed byte.

| Fixture | Renderer vs upstream (px) | Renderer vs Metal (px) | RGBA vs Metal (px) | Metal vs upstream (px) |
|---|---:|---:|---:|---:|
| `combinations/symbol-translucent--fill-translucent` | 4 | 0 | 15 | 4 |
| `symbol-placement/line-overscaled-debug` | 86 | 0 | 1,733 | 86 |
| `text-field/formatted-images` | 7 | 0 | 68 | 7 |
| `visibility/symbol/visible` | 352 | 0 | 0 | 352 |
| `icon-text-fit/image-in-text` | 1,534 | 1,523 | 2,049 | 107 |

For the first four, GL JS itself misses the upstream image by the same amount on
Metal. Their causes are recorded in `known-failures.json`. In
`icon-text-fit/image-in-text`, GL JS falls back to a local font because the
requested glyph range is absent from the upstream assets. The renderer has no
such fallback, so that case is not a backend difference.

Matching a SwiftShader-specific reference can move the output away from real
GPUs. Snapping inline image quads made `text-field/formatted-images` match
upstream exactly, but it moved the output 7 px away from Metal, so that change
was not adopted.

## Globe text near the poles (2026-12-22)

For `projection/globe/collision-text-point-pole-to-pole`, the GL JS 6.22.0
capture at `e99b5ba` used Chrome 159.0.8154.113 on the same M4 Pro with ANGLE
Metal. Against `81568e1`, correcting texture coordinates and SDF smoothing for
perspective reduces the upstream difference from 27 to 18 pixels. The fixture
allows 16, so this remains a known failure. The anchor visibility and debug box
drawing rules are unchanged.

The native renderer's pixelmatch difference from Metal falls from 7 to 0.
With the correction, native and WASI SIMD both have 216 pixels with some RGBA
difference from Metal. Metal itself differs from the upstream image by 18
pixels. With `b98c084` merged, both native and WASI SIMD report 18 shared
mismatches and zero positions unique to either renderer. At all 18 positions
the two RGBA values match exactly. Seven corners receive a second blue blend
in the upstream image and seven receive none. At the remaining four pixels
(x = 9 or 246, y = 110 or 145, origin at top left), the renderer and Metal
have opaque white where upstream has a transparent globe edge. None of the
18 positions is on the glyphs.

To check this, compare the red pixels in the upstream `diff.png` with the
same positions in `actual.png` and the captured `metal.png`. Keep the original
16-pixel allowance. The result is specific to this capture and renderer.
An equal count alone can hide different locations. In the same run on
`projection/globe/background-pattern`, both images had 80 mismatches
against upstream, of which only 75 were shared.

To repeat the comparison, use the fixture ID above in the capture and render
commands below.

## Making captures

Use a clean local GL JS checkout at the commit listed in `fixtures/VERSION`,
with its development dependencies installed and generated TypeScript sources
available. The script loads Puppeteer, Rolldown and pngjs from that checkout.
It uses the installed Google Chrome by default. Set `CHROME_PATH` to choose a
different executable. To use a local Style Spec source tree, set `STYLE_SPEC`
to the absolute path of its `src/index.ts`.

```sh
# From the ml2drender workspace on macOS
GLJS=/absolute/path/to/maplibre-gl-js
captures=$(node scripts/capture-metal.mjs "$GLJS") &&
  ML2D_METAL_DIR="$captures" pnpm test:render

# Capture and compare other static cases
captures=$(node scripts/capture-metal.mjs "$GLJS" background-color/default) &&
  ML2D_METAL_DIR="$captures" pnpm test:render:wasm background-color/default
```

Without fixture IDs, the script captures the five cases above. It uses a fresh
browser page for each case, blocks network requests, waits for the map to go
idle and checks the actual WebGL renderer. A fallback to SwiftShader produces an
error. It handles static fixtures with simple size, pixel ratio, threshold and
collision debug options and rejects other test options. Each run writes a new
`target/gl-js-metal-*` directory with `manifest.json` (GL JS commit, Chrome
version, renderer, Style Spec version, cases and missing glyph ranges) and one
`metal.png` per case. The script prints the directory only after all captures
succeed.

## Reading a comparison

With `ML2D_METAL_DIR` set, `summary.md` in `target/test-report/render` (native)
or `target/test-report/wasm/render` (WASI) gains a **GL JS / Metal** section.
Each row shows the Pixelmatch count against the selected upstream image, the
count against Metal, the full-frame HyAB RMSE against Metal, the RGBA count,
GL JS on Metal against the same upstream image and the intersection of the two
upstream mismatch masks (`shared_upstream_px` in `metal.json`). Pixelmatch
applies antialiasing detection to each pair independently. A count of zero can still hide
small color changes or antialiased edges, which the RGBA count and HyAB include.
`metal.json` holds the capture metadata and numbers. `metal/<fixture ID>/` holds
`actual.png`, the capture as `expected.png`, `diff.png` and `hyab.png`. The
runner refuses captures made with another renderer or for other fixtures.
