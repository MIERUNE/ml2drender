---
type: Issue
title: "Renderer integration roadmap"
status: draft
---

# Renderer integration roadmap

This issue tracks the cost and correctness of using style evaluation in ml2drender. The [VM roadmap](https://github.com/MIERUNE/ml-style-vm/blob/main/docs/issues/renderer-cooperation-and-roadmap.md) covers evaluator APIs, compiler optimizations and verification.

## Session validation

[ADR 0004](../decisions/0004-reactivity.md) proposes the same acceptance decision for a fresh session, an edit and a replacement. Keep lenient loading for independent renders.

### Decide which findings block publication

For strict sessions, **accept unknown root fields** and keep any lint warning advisory. The [reference checks](../measurements/map-session/validation.md#declaration-checks) accepted a root `id` in all three sample styles. Rejecting every `UnknownProperty` would exclude them. Use the declaration scope supplied by the VM. A dotted root key can look like a nested field in a formatted diagnostic path.

| Case | Proposed session behavior |
| --- | --- |
| Extra field in `transition`, GeoJSON, image or video | Reject the field when the VM can identify its scope. |
| Extra vector or raster field | Allow TileJSON extensions. Check raster DEM separately because the reference validator rejects the tested field and the VM currently omits that warning. |
| Numeric `promoteId`, reversed source zoom bounds or non-object state entry | Accept with advisory lint findings. Reject a `promoteId` map containing a non-string value. |
| Unrecognized source type such as `wat` | Reject if the host does not support it. A valid video declaration can also yield `Source::Unsupported`, so check the actual kind. |
| VM error or invalid inline geometry | Reject before publication. Preserve the [overlay exception](interactive-map-api.md#why-scopes-precede-feature-picking) for a layer awaiting its local source. Continue checking that layer's expressions. |

### Prioritize reuse of compiled layers

In `510948d`, [`CompiledStyle::check`](../../crates/core/src/lib.rs) calls VM `validate` and discards the compiled layers. [Building the renderer](../../crates/core/src/style/mod.rs) compiles them again. The [Wasm measurements](../measurements/map-session/validation.md#cost-of-two-separate-calls) put both calls near 1.6–1.7 ms each for a 175-layer style. First prototype carrying validated layers into renderer construction. Measure submission through editor initialization, including copies and peak memory. Keep the caller's base and overlay IDs intact. [Fragment validation](../../packages/ml2drender/src/overlays.ts) can replace unchanged inline data with empty geometry, so a checked fragment cannot stand in for the full source.

GeoJSON expressions can compile three times on a full load. After validating the document, the renderer calls [`edits::check_source`](../../crates/core/src/edits.rs) on each source, then compiles again when building the renderer. Extract the inline geometry check as cleanup. The source-only probe took under 0.01 ms per call. Keep `Source::parse` for new sources and reuse compiled options for data-only edits. Consider `Source::parse_with_lint` only if source additions need warning-based rejection.

### Verify each path

Extend [`checkValidation`](../../packages/ml2drender/tests/session.ts) in Wasm and Node with the cases above. Exercise initial submission, successful incremental application, [fallback after an edit fails](../../packages/ml2drender/src/session.ts) and forced replacement. Compare outcomes and public diagnostic paths. A rejected update must preserve the applied style, camera, presented queries and any valid pending fallback. Check recovery with a valid update and compare settled pixels with a fresh session.

Count filter and cluster expression compilations separately during validation and renderer construction. Test a large inline collection for copies and peak Wasm memory. A data-only edit with unchanged options should compile no source expressions.

## Renderer API priorities

Compare the existing host integration with the migrated one on identical inputs. Include host work such as resource preparation, copies and cache management. Allow small changes to the calling code under the [proposed migration policy](../decisions/0004-reactivity.md#decision). For short-lived renderers, measure initialization, time to the first tile and peak memory with overlapping requests. For interactive sessions, measure full frame time and peak memory. Compare ordered feature indices, paint values and final pixels before timing. Include worker transfers when the host uses them.

### Paint columns and paired endpoints

In the [Chicago replay](../measurements/integration/typed-paint-frames/README.md), direct f64 columns preserved every paint value and pixel. Across 21 frames the median paired time fell by 0.08–1.06%. The single road layer used one zoom per draw. Repeat with several data-driven layers before changing how buckets store paint. For composite values, check both zoom endpoints and keep the filter zoom fixed at the tile zoom.

### Feature-state changes

Compare sparse updates with a full redraw. Include feature ID lookup, buffer updates and delivery in the timing. Check that unrelated layers keep their cached results when one state key changes.

## Renderer inputs

Measure how often changes to global state invalidate layout and paint. Check script support with real labels and compare the resulting glyph requests. For projection transitions, verify bucket reuse at both ends of each zoom interval and through the transition.
