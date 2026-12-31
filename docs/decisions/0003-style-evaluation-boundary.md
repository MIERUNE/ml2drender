---
type: ADR
title: "ADR 0003. Separate style evaluation from rendering"
status: stable
---

# ADR 0003. Separate style evaluation from rendering

Accepted on 2026-12-25

## Context

A renderer may filter features at tile zoom while building geometry, then evaluate paint at fractional camera zoom on several frames. A single pass that combines filtering and paint can force both operations to run again on every camera change.

## Decision

Keep expression semantics, type checking, dependency analysis and incremental style compilation in `ml-style-vm`. The VM can share work within an evaluation plan. The renderer supplies the relevant zoom, state and feature inputs and decides when to run each plan. It owns bucket construction, placement, draw order and the lifetime of results across tiles and frames.

For example, the evaluator reports which state keys an expression reads. The renderer uses that information to decide whether an update affects geometry, paint, placement or picking. If a dependency cannot be ruled out, invalidate conservatively. Keep the query index tied to the presented frame.

For the `sourceFilters` option, the VM compiles source and layer filters separately. The renderer requires both to pass. Combining them into a single `all` expression can change the meaning of a legacy filter. In `["==", "class", "road"]`, `"class"` names a feature property in legacy syntax but denotes a string literal in an expression.

## Alternatives and consequences

Duplicating expression rules in renderer shortcuts risks disagreement on missing properties and type errors. Making the evaluator own tile caches would require it to understand eviction, projection and frame lifetimes.

Check a proposed boundary change at both levels. The [zoom migration](../measurements/integration/filter-zoom-migration.md) checks the pixels produced by the selected zoom interval. In the [Chicago replay](../measurements/integration/typed-paint-frames/README.md), direct columns saved at most 1.06% of median paired frame time. Include conversion, copying and drawing when deciding whether a new evaluator API merits adoption. Track experiments in the [integration roadmap](../issues/renderer-cooperation-and-roadmap.md).
