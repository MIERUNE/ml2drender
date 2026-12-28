---
type: ADR
title: "ADR 0009. Style language and extensions"
status: draft
---

# ADR 0009. Style language and extensions

## Context

Maps should keep their styling when a host changes how it [supplies features](0008-source-access.md) or a renderer changes how it [draws them](../issues/rendering-backends.md). Existing MapLibre styles also give us editors, test cases and a [GL JS reference](0002-gl-js-compatible-rendering.md).

## Proposed decision

Use the MapLibre Style Spec as the common language for map appearance. Compatibility with the Style Spec is a strength of the engine. Its expressive power is not the engine's upper limit. Prefer standard properties and expressions. A host can translate another authoring format into ordinary layers. Keep data access, edit permissions, cache policy and backend selection in host or renderer APIs.

An adapter that expands another format into standard layers owns the mapping back to it, including diagnostic paths, incremental edits and query results. The renderer and the VM see only the expanded style.

Only extend the style for a visual rule that standard layers cannot express. Give each extension a distinct namespace and require explicit opt-in. Preserve the meaning of standard declarations. Define a conversion to a valid GL JS style, document any loss of appearance and test both the extension and its fallback with reference images.

Put each extension behind a feature flag that is off by default. Enabling it must not change the output of a style that does not use it. Do not add source types as style extensions. A host that reads another format supplies its features through the boundary in [ADR 0008](0008-source-access.md).

Keep renderer-specific names, feature flags and drawing rules in ml2drender. The renderer rejects disabled or unsupported declarations in its extension namespace and reports their original paths. It extracts enabled declarations before passing the standard style to [ml-style-vm](0003-style-evaluation-boundary.md). For an extension that uses standard expressions, the renderer supplies the property specification to `compile_property_expression`. The VM owns expression semantics, type checking and dependency analysis. Use only operators defined by the Style Spec.

[ADR 0003](0003-style-evaluation-boundary.md) decides which component evaluates a style. This ADR decides which language styles are written in and how it may grow. The VM's [host independence decision](https://github.com/MIERUNE/ml-style-vm/blob/main/docs/decisions/0001-host-independence.md) sets the same boundary from its side.

## Evidence and consequences

In a local probe, ml-style-vm 0.2.1 compiled a `case` expression against a caller-supplied number property and reported its `feature-state` dependency. The same probe found that linting an unknown root field produced a warning while an unknown background paint property produced an error. [Validation also varies by scope in GL JS](../measurements/map-session/validation.md#declaration-checks). An unknown-property diagnostic alone cannot enforce opt-in.

The renderer must account for extension values and enabled capabilities when reusing compiled styles. A first implementation may recompile the style on extension edits and omit transitions if it documents those limits. Verify that initial submission, edits and replay produce the same result. This proposal introduces no extension or registration API.

## Alternatives

A separate style model for each backend would duplicate validation and editing rules. Adding renderer flags to the VM would couple other consumers to one renderer. Consider a generic registration API only if several consumers need the same mechanism.
