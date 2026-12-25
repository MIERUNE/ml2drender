---
type: ADR
title: "ADR 0004. Reactive map sessions, two-layer API split, and cache lifecycle"
status: draft
---

# ADR 0004. Reactive map sessions, two-layer API split, and cache lifecycle

## Context

A tile server can render several independent views of one style at once. An interactive map has one camera over time. Its next declaration can arrive while resources are loading, and a click must still target the frame on screen.

## Decision

Keep two public APIs over a shared backend. `MapRenderer` produces independent, complete outputs without sharing camera or animation state between requests. `MapSession` owns one viewport, reconciles complete declarations and preserves visual continuity. The session composes scoped overlays into one style for the [evaluator](0003-style-evaluation-boundary.md). Framework adapters submit committed state and leave camera control to the host.

Validate initial styles, incremental edits and replacements under the same strict session rules. Apply each update atomically against its base revision. On a stale base or unsupported edit, rebuild from the complete captured declaration. Apply the newest valid declaration. A newer submission may replace pending work only when rejection cannot lose a valid update. Returning to the applied declaration cancels pending changes. Given the same resources, settled pixels must match a fresh session. Preserve transitions for compatible layers and sources across rebuilds.

During progressive rendering, display available data, report individual resource failures separately and bound retries. Applying a declaration advances the revision. Rendering can produce several frames for that revision as resources arrive or animations advance. Only successful presentation advances the visible frame, its coordinates and its hit tests together. Keep loading status separate and isolate subscriber failures.

Control memory residency independently of resource freshness. Refresh expired data in place while retaining usable content. Use a monotonic host clock for freshness and retries, and a separate animation clock for deterministic playback.

## Alternatives and consequences

A single mutable map would couple independent renders to a camera timeline. Recreating the backend whenever data expires would discard useful tiles and interrupt fades. Sharing the backend instead requires explicit cache invalidation and a clear distinction between accepted, rendered and presented revisions.

Compare [incremental GeoJSON edits](../measurements/structural-edits/geojson-submit.md) with full replacement and [session replay](../measurements/map-session/README.md) with identical timed inputs. Exercise delayed resources, rejected updates and failed presentations. Check the previous frame's queries until the next presentation succeeds.

Track [reactivity gaps](../issues/reactivity.md), [source identity](../issues/session-reconciliation.md) and [interactive workflows](../issues/interactive-map-roadmap.md) separately.
