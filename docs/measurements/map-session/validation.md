---
type: Measurement
title: Session validation and compilation costs
status: stable
---

# Session validation and compilation costs

The [local probe](validation.ts) compared `validateStyleMin` from `@maplibre/maplibre-gl-style-spec` 26.4.4 with the Wasm session at `22c9dda` using VM 0.2.0. It ran on macOS arm64 with Node 24.22.1. The [integration roadmap](../../issues/renderer-cooperation-and-roadmap.md#session-validation) tracks policy proposals separately.

## Declaration checks

Each test submitted the same target to three fresh sessions. The first started empty. The second already held a minimal style, so eligible source additions could use an edit. The third held a style with a different root `name`, forcing replacement. All 16 targets had the same final outcome across the three histories. The probe checks submission only. It records the planned edit and cannot distinguish a successful edit from a subsequent fallback to replacement.

| Target | Reference validator | Wasm session |
| --- | --- | --- |
| Extra root field or root `id` | Accept | Apply |
| Extra field in `transition`, GeoJSON, image, video or raster DEM | Reject | Apply |
| Extra vector or raster field | Accept | Apply |
| Vector `promoteId: 1` or `minzoom: 10, maxzoom: 2` | Accept | Apply |
| Vector `promoteId: {"a": 42}` | Reject | Reject |
| Source `type: "wat"` | Reject | Apply |
| Non-object state entry, empty or missing vector tile templates | Accept | Apply |

All three local 175-layer styles (Streets, Gray and Dark) contained a root `id` and passed the reference validator. The source tests used no referencing layers. Applying a declaration says nothing about the renderer's ability to draw that source.

### After closing the nested sections

On 2027-01-02 sessions began rejecting unknown source types and extra fields in `transition`, GeoJSON, image and video, following the [decided policy](../../issues/renderer-cooperation-and-roadmap.md#decide-which-findings-block-publication). The same probe ran on a change to `1332d581c` with VM 0.2.4 and Node 26.13.0. All 16 targets still agreed across the three histories. Raster DEM is the only remaining difference from the reference validator.

`validate_style` then checked 1,845 styles with the Wasm before and after: 1,840 upstream test styles, four public styles and the browser demo's style. Only four results changed, all upstream tests whose source has the runtime-only type `canvas`. Medians went from 0.97 to 0.98 ms for OpenFreeMap Liberty and from 50.5 to 51.9 ms for 20,000 inline points, both close to the noise, and from 0.08 to 0.19 ms for 50 GeoJSON sources. The Wasm grew from 5,125,930 to 5,140,436 bytes, or from 1,949,321 to 1,956,044 bytes with `gzip -9`.

## Cost of two separate calls

The probe preloaded UTF-8 JSON into Wasm memory and alternated the order of `validate_style` and `style_compile`. Times are medians of 200 calls per export after 40 warmups. Each call includes JSON parsing. Handle disposal, input transfer, resource loading and drawing were outside the timer.

| Input | JSON bytes | Validation ms | Compilation ms |
| --- | ---: | ---: | ---: |
| Streets, 175 layers | 95,981 | 1.692 | 1.609 |
| Same document with an empty layer array | 1,404 | 0.007 | 0.007 |
| One empty GeoJSON collection with a filter and a cluster property, no layers | 216 | 0.006 | 0.006 |

Removing layers also removes their JSON and the work of checking their declarations. This comparison identifies where to investigate. It cannot isolate expression compilation or predict the saving from sharing compiled layers. Measure a complete session submission with editor initialization before claiming a speedup.

## Reproduction

Run from the renderer checkout under test with dependencies installed and Wasm built. When testing a historical revision, use the path to the probe in the documentation checkout. The optional argument supplies a local style for the first two timing rows. Without it the probe still runs all declaration checks and the GeoJSON timing. It makes no network requests.

```sh
node docs/measurements/map-session/validation.ts /path/to/streets.json
```

## First frame with inline points

On 2026-12-28 the [initialization probe](initialization.ts) compared separate validation and renderer creation with a checked constructor on macOS arm64, Node 26.13.0 and VM 0.2.2. The new constructor checks the document and builds the index from the same parsed sources. It still runs the VM's document validation and layer compilation. This experiment measures the effect of sharing the JSON parse and source handling, including one fewer serialization and transfer from JS.

The baseline Wasm was built at `d2d3dbef`. The candidate was based on `89cae385`, with no intervening changes to the Wasm or core crates. Both ran with the candidate JS host. Every pair used two fresh sessions and precompiled Wasm modules. The order alternated. The probe used an 800 × 480 view at zoom 10, immutable input, feature queries, inline circles and a local park loader. Named points also carried a string and a numeric rank. The 300-point case used 50 pairs after 10 warmups. Each larger case used 12 pairs after two warmups.

| Points | Median submit, ms | Median through first render, ms | Maximum Wasm linear memory after render, MiB |
| --- | ---: | ---: | ---: |
| 300 | 1.37 → 1.06 | 2.07 → 1.73 | 3.81 → 3.81 |
| 50,000 | 162.32 → 113.19 | 175.16 → 125.95 | 71.38 → 71.56 |
| 50,000 with attributes | 199.96 → 140.75 | 216.89 → 157.87 | 92.88 → 93.25 |

Both timers start immediately before submission. The second includes submission, resource loading and rendering. Neither includes generating points, sending them to a Worker, presenting the image or querying. All pairs matched byte for byte in RGBA and returned the same center query. Linear memory is the instance's buffer size and excludes the JS heap. The two large cases traded up to 0.38 MiB of extra linear memory for a 27–28% reduction in time through the first render.

With the same candidate Wasm on both sides and the new export hidden on one side, the two large cases took 174.37 → 125.10 ms and 214.93 → 157.49 ms. The measured path applies to an unchanged initial base. Sessions that compose overlays or inject source filters still check the original declarations separately.

Run the following from the checkout with dependencies installed. Omit the final argument to compare both paths in one build.

```sh
pnpm build:wasm
node --expose-gc docs/measurements/map-session/initialization.ts /path/to/baseline.wasm
```

The columns give point count, presence of attributes, path, median submission time, median time through rendering and maximum linear memory in MiB after submission and rendering.
