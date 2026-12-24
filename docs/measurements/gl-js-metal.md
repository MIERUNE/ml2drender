---
type: Measurement
title: "Comparing the renderer with MapLibre GL JS on Metal"
status: stable
---

# Comparing the renderer with MapLibre GL JS on Metal

The upstream reference images come from SwiftShader, a software WebGL backend. Some known failures are differences between SwiftShader and real GPUs. To tell those apart from renderer bugs, capture the same fixtures with GL JS in Chrome on a Mac (ANGLE Metal) and compare the renderer with them.

The captures are not checked in. The pixel limits in [known-failures.json](https://github.com/MIERUNE/ml2drender/blob/b8b9f02dd619a5f69e3ce8ae1738e495489f1db0/crates/cli/tests/known-failures.json) already pin each of these cases to its exact upstream difference, so any change in the output shows up there. The Metal comparison only explains such a difference. It never changes a verdict.

## Result (2026-12-22)

GL JS 6.22.0 (`e99b5ba`), Style Spec 27.6.0, Chrome 159.0.8154.108, ANGLE Metal on an Apple M4 Pro. The renderer is main at `a183e15`, native. Pixelmatch uses the fixture threshold. "RGBA" counts pixels with any changed byte.

| Fixture | Renderer vs upstream (px) | Renderer vs Metal (px) | RGBA vs Metal (px) | Metal vs upstream (px) |
|---|---:|---:|---:|---:|
| `combinations/symbol-translucent--fill-translucent` | 4 | 0 | 15 | 4 |
| `symbol-placement/line-overscaled-debug` | 86 | 0 | 1,733 | 86 |
| `text-field/formatted-images` | 7 | 0 | 68 | 7 |
| `visibility/symbol/visible` | 352 | 0 | 0 | 352 |
| `icon-text-fit/image-in-text` | 1,534 | 1,523 | 2,049 | 107 |

For the first four, GL JS itself misses the upstream image by the same amount on Metal. Their causes are recorded in `known-failures.json`. In `icon-text-fit/image-in-text`, GL JS falls back to a local font because the requested glyph range is absent from the upstream assets. This PBF-only run lacked a fallback. The [optional local fonts](host-glyphs.md#local-fonts-in-ci) now cover that case.

Matching a SwiftShader-specific reference can move the output away from real GPUs. Snapping inline image quads made `text-field/formatted-images` match upstream exactly, but it moved the output 7 px away from Metal, so that change was not adopted.

## Globe text near the poles (2026-12-22)

For `projection/globe/collision-text-point-pole-to-pole`, the GL JS 6.22.0 capture at `e99b5ba` used Chrome 159.0.8154.113 on the same M4 Pro with ANGLE Metal. Against `81568e1`, correcting texture coordinates and SDF smoothing for perspective reduces the upstream difference from 27 to 18 pixels. The fixture allows 16, so this remains a known failure. The anchor visibility and debug box drawing rules are unchanged.

The native renderer's pixelmatch difference from Metal falls from 7 to 0. With the correction, native and WASI SIMD both have 216 pixels with some RGBA difference from Metal. Metal itself differs from the upstream image by 18 pixels. With `b98c084` merged, both native and WASI SIMD report 18 shared mismatches and zero positions unique to either renderer. At all 18 positions the two RGBA values match exactly. Seven corners receive a second blue blend in the upstream image and seven receive none. At the remaining four pixels (x = 9 or 246, y = 110 or 145, origin at top left), the renderer and Metal have opaque white where upstream has a transparent globe edge. None of the 18 positions is on the glyphs.

To check this, compare the red pixels in the upstream `diff.png` with the same positions in `actual.png` and the captured `metal.png`. Keep the original 16-pixel allowance. The result is specific to this capture and renderer. An equal count alone can hide different locations. In the same run on `projection/globe/background-pattern`, both images had 80 mismatches against upstream, of which only 75 were shared.

To repeat the comparison, use the fixture ID above in the capture and render commands below.

## Making captures

Use a clean local GL JS checkout at the commit listed in `fixtures/VERSION`, with its development dependencies installed and generated TypeScript sources available. The script loads Puppeteer, Rolldown and pngjs from that checkout. It uses the installed Google Chrome by default. Set `CHROME_PATH` to choose a different executable. To use a local Style Spec source tree, set `STYLE_SPEC` to the absolute path of its `src/index.ts`.

```sh
# From the ml2drender workspace on macOS
GLJS=/absolute/path/to/maplibre-gl-js
captures=$(node scripts/capture-metal.mjs "$GLJS") &&
  ML2D_METAL_DIR="$captures" pnpm test:render

# Capture and compare other static cases
captures=$(node scripts/capture-metal.mjs "$GLJS" background-color/default) &&
  ML2D_METAL_DIR="$captures" pnpm test:render:wasm background-color/default
```

Without fixture IDs, the script captures the nine cases in the table below and `icon-text-fit/image-in-text`. It uses a fresh browser page for each case, blocks network requests, waits for static maps to go idle and checks the actual WebGL renderer. A fallback to SwiftShader produces an error. It handles static fixtures with simple size, pixel ratio, threshold and collision debug options. For zoom replays it accepts `fadeDuration` and sequences of `setZoom`, bare waits and numeric waits ending in a wait. A bare wait checks map loading. A numeric wait forces a render after the requested delay, including zero. Other operations and combinations with collision debug are rejected. Each run writes a new `target/gl-js-metal-*` directory with `manifest.json` (GL JS commit, Chrome version, renderer, Style Spec version, cases and missing glyph ranges) and one `metal.png` per case. The script prints the directory only after all captures succeed.

## Reading a comparison

With `ML2D_METAL_DIR` set, `summary.md` in `target/test-report/render` (native) or `target/test-report/wasm/render` (WASI) gains a **GL JS / Metal** section. Each row shows the Pixelmatch count against the selected upstream image, the count against Metal, the full-frame HyAB RMSE against Metal, the RGBA count, GL JS on Metal against the same upstream image and the intersection of the two upstream mismatch masks (`shared_upstream_px` in `metal.json`). Pixelmatch applies antialiasing detection to each pair independently. A count of zero can still hide small color changes or antialiased edges, which the RGBA count and HyAB include. `metal.json` holds the capture metadata and numbers. `metal/<fixture ID>/` holds `actual.png`, the capture as `expected.png`, `diff.png` and `hyab.png`. The runner refuses captures made with another renderer or for other fixtures.

### Grouping upstream failures

The report groups failures from the current upstream run by their actual pixelmatch comparison with Metal. The `upstream_failures` object in `metal.json` lists the IDs under `matched_metal`, `differed_from_metal` and `not_compared`. Missing captures and unusable images go in the last group. Passing fixtures, skips and projected snapshots never enter these lists. The counts in `results.json` and the regression policy are independent of the captures. A match is specific to the tested browser and GPU.

On 2026-12-23 the default capture set on the Mac below grouped eight upstream failures with zero Metal differences and one with a difference. The Rust font table and the optional Chrome glyph overlay produced the same grouping. To reproduce both reports, run the same captures first without the overlay and then with it.

## Checking the remaining nine cases

On 2026-12-23, the [Rust font table](host-glyphs.md#render-comparison-on-2026-12-23) left nine GL JS failures. All nine used the same captures from GL JS 6.22.0 (`e99b5baab`), Style Spec 27.6.0, Chrome 159.0.8154.113 and ANGLE Metal on an Apple M4 Pro. Repeating the native comparison after updating the base from `250562f` to `1387a0c` gave the same counts for every capture. No glyph ranges were missing from these captures.

| Fixture | Renderer vs upstream | Renderer vs Metal | Metal vs upstream |
| --- | ---: | ---: | ---: |
| `combinations/symbol-translucent--fill-translucent` | 4 | 0 | 4 |
| `regressions/mapbox-gl-js#5740` | 4 | 0 | 4 |
| `projection/globe/background-pattern` | 80 | 0 | 80 |
| `projection/globe/collision-icon-text-translate-map` | 21 | 0 | 21 |
| `projection/globe/collision-text-point-pole-to-pole` | 27 | 7 | 18 |
| `projection/globe/icon-text-translate-viewport` | 22 | 0 | 22 |
| `symbol-placement/line-overscaled-debug` | 86 | 0 | 86 |
| `text-field/formatted-images` | 7 | 0 | 7 |
| `visibility/symbol/visible` | 352 | 0 | 352 |

These are pixelmatch counts. A layer breakdown counts one failing image under every layer present, including the background. All three circle failures also contain symbols. The two translated icon cases agree with Metal under pixelmatch. The polar label case still differs at seven pixels.

Both fill cases differ from upstream at the same four locations as Metal. For `#5740` the renderer and Metal both exclude column 1 after the 1,000 ms fade. Pixelmatch marks x = 1 at y = 13, 33, 46 and 52, measured from the top left. For the translucent combination it marks x = 45 at y = 18, 27, 36 and 38. Equal counts can hide different locations. For the globe pattern only 75 of the 80 differences coincide. These positions can be checked by running pixelmatch 8 with `diffMask: true` at the fixture threshold against the same upstream image for both outputs and intersecting the two nontransparent masks.

A trial snapping upright nearest-filtered globe icon vertices to 1/16 px and using f32 screen-space texture gradients brought the viewport case from 22 to 12 differences against upstream, but raised the Metal count from 0 to 20. A change to how debug lines include their endpoints also worsened both globe variable-anchor cases. The renderer retains its existing sampling and corner rules. The GL JS verdicts and regression limits remain in force.

A separate local build on `250562f` combined the font changes with [PR #277](https://github.com/MIERUNE/ml2drender/pull/277) at `8422bf3`. It reduced the polar label case to 18 pixels against upstream and zero against Metal. All 18 positions are shared with Metal. This still exceeds the GL JS allowance of 16. The other eight failures remained at zero against Metal. This comparison used the same capture directory with both builds.

To reproduce, build the optional CLI as described in [host glyphs](host-glyphs.md#reproducing). Use the GL JS and Style Spec checkouts described above. Run the same command on the combined branch to check the polar change.

```sh
captures=$(node scripts/capture-metal.mjs "$GLJS") &&
  ML2D_METAL_DIR="$captures" ML2D_VERIFY_REUSE=1 target/release/ml2drender render-tests
```

## Globe label verification on dc2ac88 (2026-12-23)

This run compares the perspective correction with main at `dc2ac88`, including the compact symbol quads and the GeoJSON and MVT changes. Both builds use the same GL JS 6.22.0 fixtures (`e99b5ba`), `font-faces` and the same Chrome 159.0.8154.113 Metal captures. Stretchable icons retain their individual patches. Each quad derives its SDF flag from its texture. The Wasm icon sampler reads the dimensions from the level it samples.

Nine native image hashes changed, all under `projection/globe/`. HyAB RMSE fell in all nine. The upstream pixelmatch counts dropped from 15 to 8 for `text-point-pole-to-pole` and from 27 to 18 for its collision-debug variant. The latter still exceeds the upstream allowance of 16. Its Metal comparison dropped from 7 to 0 and all 18 upstream mismatches were shared with Metal. The other seven changed images kept their pixelmatch counts.

Native and WASI SIMD agreed on all verdicts. With 391 skips, 1,466 passes, nine known failures and 11 passing projected snapshots, both passed all 1,486 redraw checks. The separate package comparison also covers five terrain variants omitted by the CLI. It reported differences in the nine globe scenes and those five variants. The largest premultiplied channel difference was 52/255. All 14 exceed the 2/255 comparison limit, so `compare-wasm.ts --allow-diff` exits with a failure. The other 2,965 comparisons matched byte for byte. A separate comparison against the perspective build on `c2b7e0f` before the icon sampling change matched all 2,979 images.

### Wasm CPU time

Apple M4 Pro, Node 26.13.0 and Rust 1.100.1. Each row is the median of 120 paired changes in main-thread CPU time. Positive values mean slower draws. The benchmark marks changes under 1% with ⚪ and inconclusive changes with ≈. The seven general workloads had identical initial RGBA. The last three scenes exercise the corrected globe labels. Their medians increased by 0.8–1.5%. A small slowdown remains possible. The Wasm package grew by 7,972 bytes (0.49%) with `gzip -6 -n`.

| Workload | Change vs `dc2ac88` |
| --- | ---: |
| globe world pole z-0.5 | -0.5% ⚪ |
| globe world pole z-0.5 (reuse) | +0.4% ⚪ |
| MVT road lengths, 12 layers | -1.5% ≈ |
| Tokyo 512 Japanese labels | +1.1% ≈ |
| Tokyo 512 Japanese labels (reuse) | -0.7% ⚪ |
| GeoJSON 1024 icons | -0.2% ⚪ |
| GeoJSON 1024 icons (reuse) | -1.3% ≈ |
| `collision-text-line-equator` | +0.8% ⚪ |
| `collision-text-line-pole-to-pole` | +1.3% ≈ |
| `text-point-pole-to-pole` | +1.5% ≈ |

For the three globe scenes, [the redraw script](globe-symbols.mjs) uses the GL JS cameras without collision overlays. It alternates the build order over six warmup rounds and 120 measured rounds per scene. Each round averages 48 redraws per build. It checks each final frame against the same build's first frame. The general benchmark uses its usual two warmups and compares the first frame of each workload between builds.

To reproduce, put a checkout of `dc2ac88` at `../baseline`, install the fixture fonts, and build the package in both checkouts with `cargo build --locked --profile wasm --target wasm32-unknown-unknown -p ml2drender-wasm`. Use the same capture directory for the native runs described above. The general benchmark overlapped a build and image comparisons. Run these commands from the candidate root with the package dependencies installed.

```sh
wasm=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
node scripts/bench.ts base=../baseline head=. --thread-cpu --paired --samples 120 \
  --filter 'Tokyo 512 Japanese|GeoJSON 1024 icons|globe world pole|MVT road lengths'
node docs/measurements/globe-symbols.mjs "../baseline/$wasm" "$wasm"
cargo build --locked --profile wasm --target wasm32-wasip1 -p ml2drender-cli --features font-faces
ML2D_METAL_DIR="$captures" node scripts/render-wasm.ts
node scripts/compare-wasm.ts "../baseline/$wasm" "$wasm" --allow-diff
```
