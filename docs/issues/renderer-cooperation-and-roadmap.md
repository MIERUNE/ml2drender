---
type: Issue
title: "Renderer integration roadmap"
status: draft
---

# Renderer integration roadmap

This issue tracks the cost and correctness of using style evaluation in ml2drender. The [VM roadmap](https://github.com/MIERUNE/ml-style-vm/blob/main/docs/issues/renderer-cooperation-and-roadmap.md) covers evaluator APIs, compiler optimizations and verification.

## Session validation

[ADR 0004](../decisions/0004-reactivity.md) requires the same acceptance decision for a fresh session, an edit and a replacement. Keep lenient loading for independent renders.

### Decide which findings block publication

A session decides as follows on every path. Independent renders with `MapRenderer` stay lenient.

| Case | Session behavior |
| --- | --- |
| Unknown root field | Accept. Published styles often carry fields such as `id`. |
| Extra field in `transition`, GeoJSON, image or video | Reject. |
| Extra vector, raster or raster DEM field | Accept. TileJSON can add fields and the style specification leaves all three open (`*`). The reference validator still rejects the raster DEM case. |
| Numeric `promoteId`, reversed source zoom bounds or non-object state entry | Accept. Reject a `promoteId` map containing a non-string value. |
| Source type outside the style specification, such as `wat` | Reject. A valid video source is accepted with an `unsupported` diagnostic. |
| VM error or invalid inline geometry | Reject before publication. Preserve the [overlay exception](../map-sessions.md#scoped-overlays) for a layer awaiting its local source. Continue checking that layer's expressions. |

The VM lists the known fields and reports others only from `lint`. The renderer runs `lint` on a document holding just the `transition` or the field names of one source. This skips the layers and the inline data, and a dotted root key cannot be mistaken for a nested field. `edits::check_source` holds the source rules, so adding a source by an edit and checking a whole style give the same answer.

### Prioritize reuse of compiled layers

In `510948d`, [`CompiledStyle::check`](../../crates/core/src/lib.rs) calls VM `validate` and discards the compiled layers. [Building the renderer](../../crates/core/src/style/mod.rs) compiles them again. The [Wasm measurements](../measurements/map-session/validation.md#cost-of-two-separate-calls) put both calls near 1.6–1.7 ms each for a 175-layer style. First prototype carrying validated layers into renderer construction. Measure submission through editor initialization, including copies and peak memory. Keep the caller's base and overlay IDs intact. [Fragment validation](../../packages/ml2drender/src/overlays.ts) can replace unchanged inline data with empty geometry, so a checked fragment cannot stand in for the full source.

GeoJSON expressions can compile three times on a full load. After validating the document, the renderer calls [`edits::check_source`](../../crates/core/src/edits.rs) on each source, then compiles again when building the renderer. Extract the inline geometry check as cleanup. The source-only probe took under 0.01 ms per call. Keep `Source::parse` for new sources and reuse compiled options for data-only edits. Consider `Source::parse_with_lint` only if source additions need warning-based rejection.

### Verify each path

[`checkDeclarationScope`](../../packages/ml2drender/tests/session.ts) runs the cases above in Wasm and Node as an initial submission, as an edit from two different styles, as a forced replacement and in an overlay. It compares outcomes and diagnostics, and checks that a rejected update keeps the presented frame and a valid submission waiting behind it.

Count filter and cluster expression compilations separately during validation and renderer construction. Test a large inline collection for copies and peak Wasm memory. A data-only edit with unchanged options should compile no source expressions.

## Renderer API priorities

Compare the existing host integration with the migrated one on identical inputs. Include host work such as resource preparation, copies and cache management. Allow small changes to the calling code under the [proposed migration policy](../decisions/0004-reactivity.md#decision). For short-lived renderers, measure initialization, time to the first tile and peak memory with overlapping requests. For interactive sessions, measure full frame time and peak memory. Compare ordered feature indices, paint values and final pixels before timing. Include worker transfers when the host uses them.

### Paint columns and paired endpoints

In the [Chicago replay](../measurements/integration/typed-paint-frames/README.md), direct f64 columns preserved every paint value and pixel. Across 21 frames the median paired time fell by 0.08–1.06%. The single road layer used one zoom per draw. Repeat with several data-driven layers before changing how buckets store paint. For composite values, check both zoom endpoints and keep the filter zoom fixed at the tile zoom.

### Feature-state changes

Compare sparse updates with a full redraw. Include feature ID lookup, buffer updates and delivery in the timing. Check that unrelated layers keep their cached results when one state key changes.

## Renderer inputs

Measure how often changes to global state invalidate layout and paint. Check script support with real labels and compare the resulting glyph requests. For projection transitions, verify bucket reuse at both ends of each zoom interval and through the transition.
