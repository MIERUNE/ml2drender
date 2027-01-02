---
okf_version: "0.3"
title: ml2drender knowledge bundle
description: Renderer design proposals, integration studies, and measurements of rendering performance and image quality.
license: BSD-3-Clause
---

# Guides

This bundle follows the latest published [Open Knowledge Format specification](https://github.com/open-knowledge-format/open-knowledge-format/blob/main/SPEC.md). The `okf_version` field identifies the version used by these records. See [Maintaining the records](README.md#maintaining-the-records) for upgrades.

* [Why ml2drender](vision.md) - Use one map definition for interactive editing, server images and projected tiles.
* [What to work on next](focus.md) - See which open issues come first and why.
* [What a map session guarantees](map-sessions.md) - Rely on submission outcomes, the displayed frame and its queries.
* [ml2drender documentation](README.md) - Find the project documentation and record conventions.
* [ml2drender reports and tools](measurements/README.md) - Browse measurements, image comparisons, and reproduction tools.
* [Renderer integration](measurements/integration/README.md) - Trace style evaluation from decoded tiles to rendered frames.

# Architecture decisions

* [ADR 0001](decisions/0001-pure-rust-sans-io-core.md) - Accepted 2026-12-25 · Keep the rendering core portable with pure Rust and Sans-IO.
* [ADR 0002](decisions/0002-gl-js-compatible-rendering.md) - Accepted 2026-12-22 · Keep GL JS-compatible rendering by default and add opt-in quality options.
* [ADR 0003](decisions/0003-style-evaluation-boundary.md) - Accepted 2026-12-25 · Separate style evaluation from rendering.
* [ADR 0004](decisions/0004-reactivity.md) - Accepted 2026-12-30 · Reactive map sessions, two-layer API split, and cache lifecycle.
* [ADR 0005](decisions/0005-projection-independent-rendering.md) - Accepted 2026-12-25 · Separate source tiles from the output projection.
* [ADR 0006](decisions/0006-text-and-glyph-providers.md) - Accepted 2026-12-25 · Separate glyph supply from label placement.
* [ADR 0007](decisions/0007-host-bindings.md) - Accepted 2026-12-25 · Keep rendering semantics consistent across host bindings.
* [ADR 0008](decisions/0008-source-access.md) - Draft · Separate data access from rendering.
* [ADR 0009](decisions/0009-pitched-views.md) - Accepted 2027-01-02 · Tilt views with one camera for every backend.
* [ADR 0010](decisions/0010-interactive-editing.md) - Draft · Support editing without owning it.

# Open design issues

* [Issue index](issues/README.md) - Find open questions, the next checks, and supporting measurements.
