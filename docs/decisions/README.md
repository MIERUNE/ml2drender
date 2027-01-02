---
type: Guide
title: Architecture decisions
---

# Architecture decisions

| ADR | Decision | Status |
| --- | --- | --- |
| [0001](0001-pure-rust-sans-io-core.md) | Keep the rendering core portable with pure Rust and Sans-IO. | Accepted 2026-12-25 |
| [0002](0002-gl-js-compatible-rendering.md) | Keep GL JS-compatible rendering by default and add opt-in quality options. | Accepted 2026-12-22 |
| [0003](0003-style-evaluation-boundary.md) | Separate style evaluation from rendering. | Accepted 2026-12-25 |
| [0004](0004-reactivity.md) | Reactive map sessions, two-layer API split, and cache lifecycle. | Accepted 2026-12-30 |
| [0005](0005-projection-independent-rendering.md) | Separate source tiles from the output projection. | Accepted 2026-12-25 |
| [0006](0006-text-and-glyph-providers.md) | Separate glyph supply from label placement. | Accepted 2026-12-25 |
| [0007](0007-host-bindings.md) | Keep rendering semantics consistent across host bindings. | Accepted 2026-12-25 |
| [0008](0008-source-access.md) | Separate data access from rendering. | Draft |
| [0009](0009-pitched-views.md) | Tilt views with one camera for every backend. | Accepted 2027-01-02 |
| [0010](0010-interactive-editing.md) | Support editing without owning it. | Draft |

New decisions use the next available number in this directory and a short slug. Keep numbers stable even when a decision changes.

Include the context, alternatives, decision, evidence and consequences. Link the originating [issue](../issues/README.md) and update the [bundle index](../index.md) when the decision is accepted.
