---
type: Issue
title: "Renderer integration roadmap"
status: draft
---

# Renderer integration roadmap

This issue tracks the cost and correctness of using style evaluation in ml2drender. The [VM roadmap](https://github.com/MIERUNE/ml-style-vm/blob/main/docs/issues/renderer-cooperation-and-roadmap.md) covers evaluator APIs, compiler optimizations and verification.

## Session validation

[ADR 0004](../decisions/0004-reactivity.md) proposes the same acceptance decision for a fresh session, an edit and a replacement. Keep lenient loading for independent renders.

### Remove duplicate checks first

In `510948d`, [`CompiledStyle::check`](../../crates/core/src/lib.rs) calls VM `validate` on the document. For a valid style it then calls [`edits::check_source`](../../crates/core/src/edits.rs) on every source. That helper checks inline GeoJSON geometry and calls `Source::parse`, compiling GeoJSON filters and cluster properties a second time.

Extract the geometry check and run only that check after document validation. Keep `Source::parse` for newly staged sources and reuse the compiled options for data-only updates. This change can be tested with VM 0.2.0. It removes one redundant pass inside validation. The [subsequent renderer build](../../crates/core/src/style/mod.rs) still needs compiled layers and an editor.

### Decide which findings block publication

| Case | Session responsibility |
| --- | --- |
| VM error, including a malformed `promoteId` map | Reject the candidate. Preserve the [overlay exception](interactive-map-api.md#why-scopes-precede-feature-picking) for a layer awaiting its local source. Continue checking that layer’s expressions. |
| Invalid inline GeoJSON geometry | Reject before building a local index. A URL is checked as a declaration at submission time. |
| Host-defined or unsupported source type | Decide which source types the renderer accepts. A VM parse can succeed with `Source::Unsupported`. An edit the VM cannot represent may trigger a full replacement. |
| Number, boolean or null in `promoteId`, non-object state entry or unknown root field | Decide which lint warnings, if any, a strict session rejects. Preserve valid TileJSON extensions. |

VM 0.2.0 lacks the unknown-field warnings added in [VM #213](https://github.com/MIERUNE/ml-style-vm/pull/213). If the session needs lint findings, evaluate the proposed `Style::parse_with_lint` and `Source::parse_with_lint` together. Select warnings by code and scope. Keep base and overlay IDs in the caller's namespace. Before reusing a parsed result for drawing, check how to retain editor support and how to handle [validation of fragments](../../packages/ml2drender/src/overlays.ts) that omit unchanged inline data. A fragment with placeholder geometry cannot replace the full source.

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
