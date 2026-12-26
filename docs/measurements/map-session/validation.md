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
