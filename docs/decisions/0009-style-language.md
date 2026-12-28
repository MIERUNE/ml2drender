---
type: ADR
title: "ADR 0009. Style language and extensions"
status: draft
---

# ADR 0009. Style language and extensions

## Context

Maps should keep their styling when a host changes how it [supplies features](0008-source-access.md) or a renderer changes how it [draws them](../issues/rendering-backends.md). Existing MapLibre styles also give us editors, test cases and a [GL JS reference](0002-gl-js-compatible-rendering.md).

## Proposed decision

Use the MapLibre Style Spec as the common language for map appearance. Preserve compatibility while allowing the engine to support capabilities beyond the spec. Backends may choose where and when to evaluate expressions as long as they preserve the style's semantics. For example, a WebGPU backend may interpolate values in a shader.

Consider these options in order.

1. Express the appearance with standard properties and expressions.
2. Translate other authoring formats or composite symbols into standard layers. The adapter maps diagnostic paths, incremental edits and query results back to the original document. The renderer and the VM see only the expanded style.
3. Use host or renderer APIs for data access, edit permissions, cache policy and backend selection.
4. Extend the style only for visual rules that standard layers cannot express.

Keep formats such as GeoParquet behind the [source boundary in ADR 0008](0008-source-access.md). If an authoring format declares a custom source type, the host adapter gives it a distinct namespace, requires explicit opt-in and validates the declaration. The adapter keeps the original declaration and translates it into a supported source before rendering. The VM's `Source::Unsupported` retains only the type name.

Give each visual extension a distinct namespace and a feature flag that is off by default. Preserve the meaning of standard declarations. Enabling an extension must leave styles that do not use it unchanged. Define a conversion to a valid GL JS style, document any loss of appearance and test both the extension and its fallback with reference images.

Keep renderer-specific names, feature flags and drawing rules in ml2drender. The renderer rejects disabled or unsupported declarations in its extension namespace and reports their original paths. It extracts enabled declarations before passing the standard style to [ml-style-vm](0003-style-evaluation-boundary.md). For an extension that uses standard expressions, the renderer supplies the property specification to `compile_property_expression`. The VM owns expression semantics, type checking and dependency analysis. Use only operators defined by the Style Spec.

[ADR 0003](0003-style-evaluation-boundary.md) divides responsibility for style evaluation between the VM and the renderer. This ADR defines the common style language and when to extend it. The VM's [ADR 0001 on host independence](https://github.com/MIERUNE/ml-style-vm/blob/main/docs/decisions/0001-host-independence.md) explains why renderer-specific rules stay with the host.

## Evidence and consequences

In a local probe, ml-style-vm 0.2.1 compiled a `case` expression against a caller-supplied number property and reported its `feature-state` dependency. The same probe found that linting an unknown root field produced a warning while an unknown background paint property produced an error. [Validation also varies by scope in GL JS](../measurements/map-session/validation.md#declaration-checks). An unknown-property diagnostic alone cannot enforce opt-in.

The renderer must account for extension values and enabled capabilities when reusing compiled styles. A first implementation may recompile the style on extension edits and omit transitions if it documents those limits. Verify that initial submission, edits and replay produce the same result. This proposal introduces no extension or registration API.

## Alternatives

A separate style model for each backend would duplicate validation and editing rules. Adding renderer flags to the VM would couple other consumers to one renderer. Consider a generic registration API only if several consumers need the same mechanism.
