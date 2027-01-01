---
type: Measurement
title: Linked ml2drender Wasm size and rendering speed
status: stable
---

# Linked ml2drender Wasm size and rendering speed

Measured on 2026-12-23 on macOS arm64 with Rust 1.100.1 and Node 26.13.0. Each row measures one locally built `ml2drender_wasm.wasm` including the style VM. All sizes are bytes. JavaScript, fixtures and runtime memory are excluded. The compressed sizes assume static compression.

| Renderer | Style VM | Build | Raw | gzip 9 | Brotli 11 |
|---|---|---|---:|---:|---:|
| v1.0.0 (`dac657a`) | `1cea486` | Default | 3,364,545 | 1,222,271 | 900,363 |
| `cdb97b0` before #326 | `9736dc9` | Default | 4,817,896 | 1,723,367 | 1,240,570 |
| `3df5552` | `92af9b2` | Default | 4,833,696 | 1,728,717 | 1,245,104 |
| `3df5552` | `92af9b2` | No JPEG or WebP encoding exports | 4,763,726 | 1,704,449 | 1,229,637 |
| `3df5552` | `92af9b2` | No JPEG or WebP decoding | 4,548,428 | 1,635,470 | 1,175,532 |
| `3df5552` | `92af9b2` | No JPEG or WebP decoding or encoding exports | 4,477,253 | 1,611,010 | 1,161,931 |
| `3df5552` | `92af9b2` | Size optimization (`s`) | 3,575,579 | 1,394,227 | 1,037,018 |
| `3df5552` | `92af9b2` | Local path control | 4,832,160 | 1,727,898 | 1,245,657 |
| `3df5552` | `0f1f175` | Local path update | 4,856,879 | 1,737,296 | 1,252,795 |

Since v1.0.0 the default build grew by 1,469,151 bytes raw and 506,446 bytes with gzip. The Wasm code section grew from 3,007,676 to 4,444,323 bytes. The data section grew from 352,048 to 382,552 bytes. Changes after `cdb97b0` account for 5,350 bytes of the gzip increase. Updating only the style VM added 9,398 gzip bytes in the separate local path comparison.

## Image decoding

For the two decoder experiments, remove the JPEG and WebP branches of `Image::decode` and the private `decode_jpeg` and `decode_webp` functions in `crates/core/src/image.rs` in a disposable copy of `3df5552`. Keep PNG unchanged. Build once with defaults and once with `--no-default-features`. Both modules passed WebAssembly validation. The first retained all three encoding exports and the second retained only PNG.

Omitting JPEG and WebP decoding saved 93,247 gzip bytes relative to the default build, or 93,439 bytes relative to the Pages build when starting without the encoding exports. These experimental modules cannot decode JPEG or WebP input. The figures exclude any browser decoder integration, RGBA upload code, or changes in runtime memory and rendering speed.

### Browser decoding speed

We separately tested browser decoding in Chrome 159 on macOS arm64 on 2026-12-23. A dedicated worker compared the default `3df5552` module with an instrumented build accepting straight RGBA8. Both use the same premultiplication and mip generation. The WebCodecs path creates one `ImageDecoder` per tile and copies the first frame directly into preallocated Wasm memory with `VideoFrame.copyTo`. The Canvas control uses `createImageBitmap`, a reused 2D OffscreenCanvas, `getImageData` and a copy into Wasm.

Each cell gives the median elapsed milliseconds for **four uncached tiles through rendered RGBA readback** in two separate runs. Each run warmed up eight rounds and measured 40, rotating and reversing method order. Run two reversed the case order. The view is a synthetic 2×2 arrangement with one tile per quadrant. Timing starts after the renderer requests its tiles and includes decoder setup, transfers, texture creation, drawing and reading back the full frame. It excludes downloads, Wasm compilation, renderer creation and screen presentation.

| Input | Wasm | Canvas serial | WebCodecs serial | WebCodecs four concurrent |
|---|---:|---:|---:|---:|
| JPEG 256 | 3.46 / 3.34 | 3.52 / 3.31 | 3.22 / 2.97 | 2.74 / 2.58 |
| JPEG 512 | 13.18 / 13.13 | 12.93 / 12.83 | 11.93 / 11.84 | 10.03 / 9.95 |
| WebP 256 | 8.42 / 8.25 | 5.82 / 5.70 | 5.56 / 5.41 | 3.30 / 3.23 |
| WebP 512 | 32.15 / 32.27 | 22.07 / 22.31 | 21.49 / 21.57 | 12.82 / 12.89 |

For a single 512 px tile, median decode and transfer times were 1.21 / 1.21 ms for Wasm JPEG and 0.93 / 0.92 ms for WebCodecs JPEG. For WebP they were 5.94 / 5.98 ms and 3.32 / 3.34 ms. The single-tile estimate divides each four-tile serial loop by four. The concurrent test reserves all four output buffers before awaiting any decoder, requiring 4 MiB of RGBA storage for four 512 px tiles. A real application must keep the Wasm memory views valid while copies are pending.

WebCodecs matched the Wasm output exactly on these opaque lossy WebP inputs, which Chrome encoded. It did not on tiles from `cwebp` (see [host image decoding](../host-image-decoding.md#why-not-imagedecoder)). The JPEG frames differed in 23.2–23.7% of pixels. Mean absolute error across RGB channels was 0.28–0.29 on a 0–255 scale, with a maximum of 39. The instrumented module's original Rust path matched the unmodified module. Results cover eight satellite samples per format from a single browser and exclude transparent imagery, lossless WebP, elevation data and cached frames.

### Reproduce the browser comparison

Build the default module as below, save it as `main.wasm`, then apply the [benchmark patch](renderer-decode.patch) to a disposable renderer checkout at `3df5552` and rebuild as `testdecode.wasm`. This patch retains both decoders to verify their pixels and introduces a benchmark-only RGBA header. Serve both files with MIME type `application/wasm`, the [worker](renderer-decode.js) as `worker.js`, and the renderer fixtures from `fixtures/render/assets/tiles/*.satellite.png` at the root of a localhost origin. Set Cross-Origin-Opener-Policy to `same-origin` and Cross-Origin-Embedder-Policy to `require-corp`. The worker prepares each format once with Canvas quality 0.85 and shares identical encoded buffers between methods. For the second run reverse both input arrays.

```js
const worker = new Worker('/worker.js');
worker.onmessage = ({data}) => {
    console.log(data);
    if (data.done || data.error) worker.terminate();
};
worker.postMessage({rounds: 40, sizes: [256, 512], types: ['image/jpeg', 'image/webp']});
```

### Integrated browser path

The local ml2drender branch `feat/wasm-browser-codecs` based on `3df5552` enables only `extra-encoders` by default in Wasm. Both npm modules encode JPEG and WebP. The default module uses browser decoding and saves 92,503 gzip bytes (5.35%) compared with the full module. The Pages build omits both optional encoders, saving another 24,693 gzip bytes. Native builds retain both formats for input and output. PNG is always available.

| Wasm build | Cargo options | Raw bytes | gzip level 9 |
|---|---|---:|---:|
| Pages | `--no-default-features` | 4,479,853 | 1,611,961 |
| Default | None | 4,550,961 | 1,636,654 |
| Rust decoders only for JPEG and WebP | `--no-default-features --features jpeg,webp` | 4,764,367 | 1,704,818 |
| Full | `--features jpeg,webp` | 4,834,334 | 1,729,157 |

With dependencies cached, append each row's options to `cargo build --offline --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm`. Measure the target file with the Node.js script below before each rebuild. The local npm tarball with the default and full modules measured 3,448,120 bytes before adding the release README and license.

The TypeScript backend uses a temporary RGBA buffer for each asynchronous copy to avoid retaining a Wasm view across memory growth. It limits concurrency to four decodes per backend. We compared the Pages and full configurations in Chrome 159 with the package API before switching the default. The two runs below report the median paired change in elapsed time from calling `renderView` to obtaining the RGBA result with the browser module relative to the full module.

| Input | First run | Reversed case order |
|---|---:|---:|
| JPEG 256 | −17.1% | −19.2% |
| JPEG 512 | −20.9% | −23.9% |
| WebP 256 | −61.6% | −61.3% |
| WebP 512 | −62.2% | −62.6% |

Use the same worker inputs and fixture preparation above. Run `pnpm build:wasm` and `pnpm build:wasm:full` in the renderer checkout. Measure `packages/ml2drender/wasm/ml2drender_wasm.wasm` and `packages/ml2drender/wasm/ml2drender_full.wasm` with the Node.js script below. Run `pnpm --filter @ml2drender/wasm build` and then `pnpm pack` from `packages/ml2drender` for the local package size. For the original timing comparison, substitute the Pages module for the default module. Supply each compiled module to a separate `MapRenderer.init` before timing, with `cache: { ttlMs: 0, reuseStyle: true }` and an in-memory loader returning sample `x + 2 * y` for a z1 tile. Set the only raster source's tile size to the sample width, both zoom limits to 1 and raster fade duration to zero. Center at [0, 0] with a square viewport twice the tile width and DPR 1. Use zoom 0 for 256 px and zoom 1 for 512 px. Alternate the two renderers each round. Warm up six pairs and measure 41. Check four loads per render, compare the first RGBA buffers and reverse case order in a new worker. WebP matched exactly and JPEG had the same differences as the earlier experiment. A separate run with `ImageDecoder` disabled verified Canvas fallback.

## Function sizes

As a rough attribution, repeat the default builds with `CARGO_PROFILE_WASM_STRIP=false`. Use the name and code sections as in [the function size script](https://github.com/MIERUNE/ml-style-vm/blob/833b0280710a728a5d7ed1e4e47be3052ca1dd3f/docs/measurements/wasm-fn-sizes.mjs). Sum body lengths according to whether the mangled name contains `11ml_style_vm`, either `10ml2drender` or `15ml2drender_wasm`, both groups, or neither. Link-time optimization can inline functions across crate boundaries. These figures describe symbol names in the diagnostic builds and cannot isolate the savings from removing a crate.

| Names in function symbol | v1.0.0 | `3df5552` | Increase |
|---|---:|---:|---:|
| Renderer only | 1,636,738 | 2,613,871 | 977,133 |
| Style VM only | 782,214 | 1,156,305 | 374,091 |
| Both | 88,695 | 146,716 | 58,021 |
| Neither | 495,820 | 521,893 | 26,073 |

## Rendering cost of size optimization

On `3df5552`, changing the entire Wasm profile to `s` saved 334,490 gzip bytes. All 46 cases took longer in both runs. The unweighted median of the 46 reported paired percentage changes in main-thread CPU time was +21.9% and +22.85%. The first run overlapped other builds. The second ran after all builds finished. All first-render RGBA comparisons matched and peak Wasm memory was 18.4 MiB for both variants. This benchmark does not measure browser startup or download time.

## Inlining limit

Measured on 2026-12-29 on macOS arm64 with Node 26.13 on `b75810b8` (`ml-style-vm` 0.2.2), without other changes. LLVM's `-inline-threshold` is 250 by default at `opt-level` 3. Functions marked `#[inline]` keep their own limit of 325, so a lower threshold mostly affects larger and colder functions.

| Build | Raw | gzip 9 | Brotli 11 |
|---|---:|---:|---:|
| Default | 5,093,721 | 1,882,379 | 1,353,388 |
| Threshold 50 and four `#[inline]` hints | 4,348,588 | 1,683,864 | 1,239,188 |

This saves 198,515 gzip bytes (10.5%). The hints mark small functions that the lower threshold left as calls in hot loops: `x4::blend`, `raster::unpremultiply`, `Ctx::eval_environment` and `LatitudeCache::mercator_sin_cos`. All 13,999 images of `scripts/compare-wasm.ts` matched.

In `scripts/bench.ts`, most cases use 2–5% more CPU time. The table gives the time of the default build relative to the smaller one, as the median of paired ratios.

| Case | Default relative to threshold 50 |
|---|---:|
| Bright z14–17, 340 XYZ tiles | −5.2% |
| Bright z14–15, 20 XYZ tiles, new renderer each | −3.1% |
| Bright z14, cold start | −4.4% |
| Bright z15 | −2.2% |
| Hillshade and color relief | −3.7% |
| Raster | −3.0% |
| Bright in LAEA Europe, z15 | −6.2% |
| Translucent fills on a globe | −8.4% |
| GeoJSON with 10,000 unique labels | −7.0% |

Encoding a synthetic 512 px image took 0.89 → 0.99 ms as PNG, 1.13 → 1.26 ms as WebP and 1.95 → 2.05 ms as JPEG.

Alternatives on `73af3c9a`, with gzip sizes from Python's `gzip` at level 9 relative to its default build of 1,861,127 bytes:

| Build | gzip | Change |
|---|---:|---:|
| Threshold 100 | 1,708,315 | −8.2% |
| Threshold 50 | 1,656,820 | −11.0% |
| Threshold 25 | 1,639,593 | −11.9% |
| `opt-level` 2 | 1,817,054 | −2.4% |
| `s` for external crates | 1,764,198 | −5.2% |
| `s` for the core crate only | 1,662,966 | −10.6% |
| `s` for everything | 1,477,265 | −20.6% |

With the core crate at `s`, hillshade and raster cases took 50–65% longer. Threshold 25 was up to 17% slower than the default build. With the hints, thresholds 75 and 100 were not clearly faster than 50.

To reproduce, change `-inline-threshold` in `.cargo/config.toml` and build as [below](#reproduction). To find functions that need `#[inline]`, build both modules with `CARGO_PROFILE_WASM_STRIP=none` and without `--compress-relocations`, run `node --cpu-prof scripts/bench.ts` with a `--filter`, and look for functions that take time only in the smaller module.

### Raising the limit to 100

Measured on 2027-01-01 on `d1d65741`, on the same kind of machine. The module had grown since, and a limit of 100 was now measurably faster than 50. Two source changes go with it. `MeshBuilder::project`, which runs for every polygon, stays a function of its own, because a lower limit moved it into a closure that runs once per bucket. `Ctx::eval_context` no longer copies an environment for each evaluated property.

| Build | Raw | gzip 9 | Brotli 11 |
|---|---:|---:|---:|
| Threshold 50 | 4,952,025 | 1,875,772 | 1,390,994 |
| Threshold 100 and the two changes | 5,080,122 | 1,927,558 | 1,422,996 |

This adds 51,786 gzip bytes (2.8%). CPU time of the second build relative to the first, as the median of paired ratios in two runs on a busy machine:

| Case | First run | Second run |
|---|---:|---:|
| Bright z14–17, 340 XYZ tiles | −3.5% | −4.3% |
| Basic z14–17, 340 XYZ tiles | −1.4% | −1.4% |
| Bright in LAEA Europe, z15 | −2.9% | −2.8% |
| Translucent fills on a globe | −3.9% | −4.0% |

No other case changed clearly. All 18,247 images of `scripts/compare-wasm.ts` matched.

On `3deb46da`, before the source changes, the default limit of 250 was 4–6% faster than 100 on the Bright series and about 11% faster on the globe, for 174,789 more gzip bytes. Limits of 150 and 200 saved 72,781 and 33,012 gzip bytes against the default. With both changes, the Bright series takes 2–3% longer than with the default limit. Setting `opt-level` to `s` for the style VM, `i_overlay` and five other external crates changed the size by less than 1%.

## Reproduction

Build each renderer revision with its lockfile and `.cargo/config.toml` for SIMD128. The default Wasm profile uses optimization level 3, LTO, one codegen unit, aborting panics and stripping. For the Pages variant add `--no-default-features`. For the size variant set `CARGO_PROFILE_WASM_OPT_LEVEL=s`. For the local comparison replace only the style dependency's Git source and revision in `crates/core/Cargo.toml` with paths to the two VM checkouts and adjust the corresponding lockfile source. Checkout paths can affect byte counts.

```sh
cargo build --locked --profile wasm --target wasm32-unknown-unknown -p ml2drender-wasm
node - target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm <<'JS'
const z = require('node:zlib');
const b = require('node:fs').readFileSync(process.argv[2]);
const br = z.brotliCompressSync(b, {params: {[z.constants.BROTLI_PARAM_QUALITY]: 11}});
console.log(b.length, z.gzipSync(b, {level: 9}).length, br.length);
JS
```

Save the default and size builds as `main.wasm` and `small.wasm` respectively. With the renderer fixtures and JavaScript dependencies installed, run the following command twice from the renderer checkout. The default sample counts are 15 pairs for individual cases and 9 for tile series.

```sh
node scripts/bench.ts main=.:main.wasm small=.:small.wasm --paired --thread-cpu --report-only --retry-samples 0
```
