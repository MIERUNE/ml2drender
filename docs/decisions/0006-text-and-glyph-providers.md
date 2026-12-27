---
type: ADR
title: "ADR 0006. Separate glyph supply from label placement"
status: stable
---

# ADR 0006. Separate glyph supply from label placement

Accepted on 2026-12-25

## Context

A style can refer to remote PBF glyphs, declare downloadable fonts or run in a host with its own text rasterizer. Substituting a font can change advances and collision boxes even when the resulting characters look similar.

## Decision

Use the GL JS-compatible PBF and signed distance field (SDF) path by default, including the built-in Arabic shaping and bidirectional text logic. Keep font parsing optional. With `font-faces`, the renderer can process style-declared fonts in Rust or accept host-prepared horizontal glyphs through `LocalGlyphs`.

Layout uses provider metrics for advances, anchors and collision boxes. Raster drawing uses the matching glyph bitmap when needed. A [backend](../issues/rendering-backends.md) that draws text directly can use the metrics without requiring an SDF bitmap. A change in metrics invalidates dependent layout and placement. Keep quality choices explicit under [ADR 0002](0002-gl-js-compatible-rendering.md).

## Alternatives and consequences

Requiring system fonts or native shaping libraries would limit deployment and make output depend on the host. The current optional path shapes grapheme clusters individually. Scripts that need shaping across clusters remain a limitation. Bitmap resolution and shaping granularity can evolve independently of the provider boundary.

Compare glyph coverage, advances, placement and final pixels when providers change. The [font-face study](../measurements/font-faces.md) and [host glyph measurements](../measurements/host-glyphs.md) cover the two optional inputs. Check [progressive previews](../measurements/progressive-glyph-previews.md) when glyphs arrive after a frame has been drawn.
