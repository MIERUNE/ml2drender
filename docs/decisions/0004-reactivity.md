---
type: ADR
title: "ADR 0004. Reactive map sessions, two-layer API split, and cache lifecycle"
status: stable
---

# ADR 0004. Reactive map sessions, two-layer API split, and cache lifecycle

Accepted on 2026-12-30

## Context

A tile server can render several independent views of one style at once. An interactive map has one camera over time. Its next declaration can arrive while resources are loading, and a click must still target the frame on screen.

Both workflows use the [pure Rust software renderer](0001-pure-rust-sans-io-core.md) today. A future [GPU backend](../issues/rendering-backends.md) could support the same workflows. This decision leaves the choice of rendering backend open.

## Decision

Keep two public APIs over a shared backend. `MapRenderer` produces independent, complete outputs without sharing camera or animation state between requests. `MapSession` owns one viewport, reconciles complete declarations and preserves visual continuity. The session composes scoped overlays into one style for the [evaluator](0003-style-evaluation-boundary.md). Framework adapters submit committed state and leave camera control to the host.

Preserve the workflows and their observable guarantees as the API evolves. When a small, tested migration in the host unlocks a measured reduction in rendering time or peak memory, prefer the faster or smaller design even if it changes constructors, options or method signatures. Independent renders must remain usable with request-scoped resources, bounded retention and a reusable Wasm instance. Both APIs must let the host batch requests, cache bytes and distinguish missing data from failed acquisition.

Keep style edits and continuous frames out of `MapRenderer`. Its deprecated members for them leave in 2.0, after their [remaining users have moved](../issues/map-renderer-slimming.md).

Apply one session policy to initial styles, incremental edits and replacements. The [style evaluator](0003-style-evaluation-boundary.md) diagnoses declarations and expressions. The renderer checks source support and inline geometry. A declaration must receive the same decision regardless of the update path. Apply the newest valid declaration atomically. Keep earlier pending candidates when a newer one could fail independently. Returning to the applied declaration cancels pending changes. If a patch has a stale base or an unsupported edit, rebuild from the captured declaration.

By default, an invalid overlay rejects the entire submission. With `overlayErrorPolicy: 'retain-last-valid'`, the session keeps the last applied version of that scope, or omits a new one, and publishes the rest as a single effective declaration. Report every retained or omitted scope. Invalid base styles and ambiguous scope identities still block publication. Compare settled pixels and hits against the effective declaration. The React and Svelte packages default to `retain-last-valid`, because separate components own the overlays and one of them must not stop the others.

A scope is retained as a whole, including its sources, state and selection. While its layers are invalid, a new selection in the same scope does not apply. It catches up with the next valid declaration. Applying parts of an invalid scope would show a combination that nobody declared.

Reuse each result while its inputs remain valid. A revision orders updates but cannot by itself establish which geometry, placement or pixels changed. When dependencies are uncertain, recompute. Given the same resources, settled pixels and hit tests must match a fresh session. During animation, preserve compatible transitions and compare against a replay of the same timed inputs.

Feature state belongs to a feature ID within a scoped source, also after the data is replaced, as in GL JS and in a fresh session. With `generateId`, IDs follow the order of the features, so removing one can move a selection to another. Recommend stable IDs or `promoteId` for selections. The session does not guess whether an ID changed its meaning.

If a frame is updated in parts, [spatial invalidation](../issues/spatial-invalidation.md) must cover both the old and new effects of a change, including any indirect changes to label placement, compositing and hit tests.

During progressive rendering, display available data and report individual resource failures separately. The host owns resource acquisition and chooses the retry policy. The renderer must allow recovery from transient failures without an unrelated state change.

Distinguish a failed request from a confirmed missing resource. By default (`retryPolicy: 'backoff'`), a later draw may request a failed resource again, but only after a delay that grows from 1 to 60 seconds. With `'manual'`, redrawing never does. `session.retryFailed()` retries at once in either case. The session itself never wakes up to retry. A host that wants a map at rest to recover on its own schedules a draw, as `createBrowserMap` and the framework packages do. Release obsolete demand and cancel a shared download only when its last consumer leaves. Ignore late results from cancelled requests.

Applying a declaration advances the revision. Rendering can produce several frames for that revision as resources arrive or animations advance. Only successful presentation advances the visible frame, its coordinates and its hit tests together. Keep loading status separate and isolate subscriber failures.

Keep presentation independent of CPU pixel access. A display frame identifies its revision, sequence, view, dimensions, source credits and redraw state. Consumers can explicitly request an image. The software renderer also offers synchronous RGBA access. A backend that draws to a surface should be able to present without a readback.

Prepare asynchronously before committing. Check ownership and freshness immediately before the synchronous display operation. Publish the camera and hit index together when that operation returns successfully. This boundary records the host's acceptance of the frame. It makes no guarantee about physical display timing or recovery from a later device failure.

Control memory residency independently of resource freshness. Refresh expired data in place while retaining usable content. Use a monotonic host clock for resource freshness, and a separate animation clock for deterministic playback.

Expired tiles, images, TileJSON and GeoJSON are refreshed in place. Within a session, sprites and glyphs are immutable per URL. To change them, publish them under a new URL and submit a style that names it. They rarely change, and revalidating them would mean comparing sheets and glyph ranges and rebuilding every label that uses them.

## Alternatives and consequences

A single mutable map would couple independent renders to a camera timeline. Recreating the backend whenever data expires would discard useful tiles and interrupt fades. Sharing the backend instead requires explicit cache invalidation and a clear distinction between the applied revision, completed frames and the frame on screen.

Check the [migration scenarios](../issues/interactive-map-roadmap.md#migration-scenarios) before changing either API. Compare [incremental GeoJSON edits](../measurements/structural-edits/geojson-submit.md) with full replacement and [session replay](../measurements/map-session/README.md) with identical timed inputs. Exercise delayed resources, rejected updates and failed presentations. Check the previous frame's queries until the next presentation succeeds.

Before acceptance, [one application was written in React and in Svelte](../issues/reactivity.md#trial-in-an-application) to exercise overlays, basemap switches with late tiles, selections, invalid input and retries together. The [session fuzzer](../../packages/ml2drender/tests/session-fuzz.ts) compares edited sessions with fresh ones, including which declarations they accept. The [shared session tests](../../packages/ml2drender/tests/session.ts) cover pending submissions, failed presentations and disposal in both bindings.

Acceptance fixes these principles, not the exact API. Track [interactive workflows](../issues/interactive-map-roadmap.md), [validation details](../issues/renderer-cooperation-and-roadmap.md#decide-which-findings-block-publication) and [reconciliation](../issues/session-reconciliation.md) separately.
