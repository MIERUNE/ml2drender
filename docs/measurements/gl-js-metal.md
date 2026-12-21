# Comparing the renderer with MapLibre GL JS on Metal

The upstream test images vary with the WebGL backend. Native and WASI
render tests compare five fixtures with independent captures from Chrome on a
Mac. The captures live in [crates/cli/tests/gl-js-metal](../../crates/cli/tests/gl-js-metal)
and work offline on Linux as well. Only making new captures requires a Mac.

## Reading a comparison

Run `pnpm test:render` or `pnpm test:render:wasm` with the usual fixtures
installed. Both commands accept a fixture substring. For example, use
`pnpm test:render visibility/symbol/visible` to isolate the icon case.

Open `summary.md` in `target/test-report/render` (native) or
`target/test-report/wasm/render` (WASI). The **GL JS / Metal** section
uses the same frame the runner compared with the official images. Each row
gives the Pixelmatch count against the selected upstream image, the count
against Metal, the full-frame HyAB RMSE against Metal, and the number of
pixels with any RGBA byte changed. The last column compares GL JS on Metal
with the very same upstream image. All three Pixelmatch counts use the
fixture's threshold. A count of zero can still hide small color changes or
antialiased edges. The RGBA count and HyAB include both.

`metal.json` contains the capture metadata and per-case numbers.
`metal/<fixture ID>/` contains the renderer's `actual.png`, the GL JS Metal
capture as `expected.png`, the red/yellow Pixelmatch `diff.png`, and the
grayscale `hyab.png`. The CI artifacts are `test-summary` and `wasm-render-report`.

The supplemental images never compete with the upstream `expected*.png`
files. The upstream pass rate, `results.json` and `hyab.json` stay unchanged.

## Local acceptance of backend differences

The [local policy](../../crates/cli/tests/known-failures.json) marks four
known upstream failures with `allow_metal`. Each has a measured difference
between GL JS on Metal and SwiftShader.

| Fixture | Upstream pixel ceiling | Source of the difference |
|---|---:|---|
| `visibility/symbol/visible` | 352 | Nearest icon sampling |
| `text-field/formatted-images` | 7 | Nearest inline image sampling |
| `combinations/symbol-translucent--fill-translucent` | 4 | Antialiased fill outline |
| `symbol-placement/line-overscaled-debug` | 86 | Collision box edges |

The renderer must stay within the upstream pixel ceiling. For these four
cases the local check can accept a higher upstream HyAB RMSE when the
bundled Metal comparison has zero Pixelmatch mismatches **and** HyAB
RMSE at or below the default 0.005. The summary lists these matches
separately. A single pixel over the upstream ceiling still fails the run.

When Metal misses either limit, is unavailable or is supplied through
`ML2D_METAL_DIR`, the original per-case limits apply. The font fallback
case `icon-text-fit/image-in-text` remains diagnostic only. Missing
fixtures, failed renders and renderer reuse errors retain their checks.

## Making independent captures

The [manifest](../../crates/cli/tests/gl-js-metal/manifest.json) records the
GL JS commit, Chrome version, renderer, Style Spec version, fixture IDs and
missing glyph ranges. The initial set uses the [GL JS 6.22.0 render
fixtures](https://github.com/maplibre/maplibre-gl-js/tree/e99b5baab06c25354812490f9565ebd97b0dd8cf/test/integration/render/tests)
on an Apple M4 Pro. GL JS falls back to a local font for
`icon-text-fit/image-in-text` because the requested range is absent from the
upstream assets. Different system fonts can change that result.

Use a clean local GL JS checkout at the commit listed in `fixtures/VERSION`,
with its development dependencies installed and generated TypeScript sources
available. The script loads Puppeteer, Rolldown and pngjs from that checkout.
It uses the installed Google Chrome by default. Set `CHROME_PATH` to choose a
different executable. To use a local Style Spec source tree, set `STYLE_SPEC`
to the absolute path of its `src/index.ts`. The initial capture used 27.6.0.

```sh
# From the ml2drender workspace on macOS
GLJS=/absolute/path/to/maplibre-gl-js
captures=$(node scripts/capture-metal.mjs "$GLJS") &&
  ML2D_METAL_DIR="$captures" pnpm test:render

# Capture and compare one additional static case
captures=$(node scripts/capture-metal.mjs "$GLJS" background-color/default) &&
  ML2D_METAL_DIR="$captures" pnpm test:render:wasm background-color/default
```

The script uses a fresh browser page for each case, blocks network requests,
waits for the map to go idle and checks the actual WebGL renderer. A fallback
to SwiftShader produces an error. It uses the local test styles and assets
and never reads renderer output. It handles static fixtures with simple
size, pixel ratio, threshold and collision debug options. It rejects
operations, unsupported resources and other test options. Supply multiple
exact IDs to capture them in one run.

Each invocation creates a fresh folder under `target/`. The script prints
its path only after all captures succeed. `ML2D_METAL_DIR` selects this set
for a run. Review the manifest and images together before updating the
checked-in set. Keep all captures outside `fixtures/render/tests`.
