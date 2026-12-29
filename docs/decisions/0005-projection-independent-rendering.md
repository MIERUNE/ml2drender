---
type: ADR
title: "ADR 0005. Separate source tiles from the output projection"
status: stable
---

# ADR 0005. Separate source tiles from the output projection

Accepted on 2026-12-25

## Context

A projected output tile can cross many source tiles. Its local scale can vary across the image. Choosing style zoom from the center of each tile could give adjacent tiles different line widths or label sizes at their shared edge.

## Decision

Accept PROJJSON for projected views. Keep the output tile grid separate from the coordinate reference system. Use east and north coordinate order at the rendering boundary. Projection operates on the supplied geographic coordinates without a datum transformation.

Derive style zoom from the output resolution using the equatorial Web Mercator scale convention for OGC scale denominators. Tiles at one grid level share a style zoom. Source tile selection and intermediate raster resolution can vary with coverage and memory constraints.

Project vector geometry directly into the output view, subdividing edges where curvature matters. Apply pixel widths and place labels in that view. For raster and DEM layers, sample the source at positions mapped from output pixels or warp an intermediate Mercator image. Preserve the direct Mercator path when no reprojection is requested.

Check geometric shortcuts against the projected shape in screen space. For example, zero bearing alone cannot establish that a projected tile is an axis-aligned rectangle.

## Alternatives and consequences

Warping a finished map would distort glyphs, line widths and patterns. Direct vector projection requires explicit handling of projection boundaries, world copies and clipping. Cache projected geometry only across compatible projections and subdivision scales.

Check neighboring tiles, bearing, antimeridian crossings and projection limits with projected snapshots. Compare [fill edge reuse](../measurements/projected-fill-pruning.md) and [projection batches](../measurements/wasm-projection-rows.md) against the same geometry before accepting a shortcut.
