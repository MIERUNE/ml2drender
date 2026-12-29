---
type: ADR
title: "ADR 0004. Reactive map sessions, two-layer API split, and cache lifecycle"
status: draft
---

# ADR 0004. Reactive map sessions, two-layer API split, and cache lifecycle

## Context

A tile server can render several independent views of one style at once. An interactive map has one camera over time. Its next declaration can arrive while resources are loading, and a click must still target the frame on screen.

Both workflows use the [pure Rust software renderer](0001-pure-rust-sans-io-core.md) today. A future [GPU backend](../issues/rendering-backends.md) could support the same workflows. This decision leaves the choice of rendering backend open.

## Decision

Keep two public APIs over a shared backend. `MapRenderer` produces independent, complete outputs without sharing camera or animation state between requests. `MapSession` owns one viewport, reconciles complete declarations and preserves visual continuity. The session composes scoped overlays into one style for the [evaluator](0003-style-evaluation-boundary.md). Framework adapters submit committed state and leave camera control to the host.

Preserve the workflows and their observable guarantees as the API evolves. When a small, tested migration in the host unlocks a measured reduction in rendering time or peak memory, prefer the faster or smaller design even if it changes constructors, options or method signatures. Independent renders must remain usable with request-scoped resources, bounded retention and a reusable Wasm instance. Both APIs must let the host batch requests, cache bytes and distinguish missing data from failed acquisition.

Apply one session policy to initial styles, incremental edits and replacements. The [style evaluator](0003-style-evaluation-boundary.md) diagnoses declarations and expressions. The renderer checks source support and inline geometry. A declaration must receive the same decision regardless of the update path. Apply the newest valid declaration atomically. Keep earlier pending candidates when a newer one could fail independently. Returning to the applied declaration cancels pending changes. If a patch has a stale base or an unsupported edit, rebuild from the captured declaration.

By default, invalid overlays reject the entire submission. An editor can opt into
`overlayErrorPolicy: 'retain-last-valid'` to resolve a failed overlay against its
last applied scope before publishing a single effective declaration. Report every
retained or omitted scope. Invalid base styles and ambiguous scope identities still
block publication. Compare settled pixels and hits against the effective declaration.

Reuse each result while its inputs remain valid. A revision orders updates but cannot by itself establish which geometry, placement or pixels changed. When dependencies are uncertain, recompute. Given the same resources, settled pixels and hit tests must match a fresh session. During animation, preserve compatible transitions and compare against a replay of the same timed inputs.

If a frame is updated in parts, [spatial invalidation](../issues/spatial-invalidation.md) must cover both the old and new effects of a change, including any indirect changes to label placement, compositing and hit tests.

During progressive rendering, display available data and report individual resource failures separately. The host owns resource acquisition and retry policy. The renderer must allow recovery from transient failures without imposing a retry schedule or requiring an unrelated state change.

Distinguish a failed request from a confirmed missing resource. Redrawing alone must not restart a failed request. Release obsolete demand and cancel a shared download only when its last consumer leaves. Ignore late results from cancelled requests.

Applying a declaration advances the revision. Rendering can produce several frames for that revision as resources arrive or animations advance. Only successful presentation advances the visible frame, its coordinates and its hit tests together. Keep loading status separate and isolate subscriber failures.

Keep presentation independent of CPU pixel access. A display frame identifies its revision, sequence, view, dimensions, source credits and redraw state. Consumers can explicitly request an image. The software renderer also offers synchronous RGBA access. A backend that draws to a surface should be able to present without a readback.

Prepare asynchronously before committing. Check ownership and freshness immediately before the synchronous display operation. Publish the camera and hit index together when that operation returns successfully. This boundary records the host's acceptance of the frame. It makes no guarantee about physical display timing or recovery from a later device failure.

Control memory residency independently of resource freshness. Refresh expired data in place while retaining usable content. Use a monotonic host clock for resource freshness, and a separate animation clock for deterministic playback.

## Alternatives and consequences

A single mutable map would couple independent renders to a camera timeline. Recreating the backend whenever data expires would discard useful tiles and interrupt fades. Sharing the backend instead requires explicit cache invalidation and a clear distinction between the applied revision, completed frames and the frame on screen.

Check the [migration scenarios](../issues/interactive-map-api.md#migration-scenarios) before changing either API. Compare [incremental GeoJSON edits](../measurements/structural-edits/geojson-submit.md) with full replacement and [session replay](../measurements/map-session/README.md) with identical timed inputs. Exercise delayed resources, rejected updates and failed presentations. Check the previous frame's queries until the next presentation succeeds.

Track [adoption questions for ADR 0004](../issues/reactivity.md), [source identity](../issues/session-reconciliation.md) and [interactive workflows](../issues/interactive-map-roadmap.md) separately.
