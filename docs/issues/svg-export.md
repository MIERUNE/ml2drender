---
type: Issue
title: Resolution-independent SVG export
status: draft
---

# Resolution-independent SVG export

Can `ml2d-render` emit editable, resolution-independent SVG maps from the same MapLibre style, projected CRS (PROJJSON), and label placement as its CPU RGBA output, without bloating the standard Wasm module?

High-DPI raster exports already verify print parity up to 600 dpi in [examples/parcels](../../examples/parcels/README.md), but print production, CAD/DTP handoff, technical reports, and accessible web graphics need crisp vector geometry and selectable text. A GPU rasterizer cannot produce an editable vector document; a pure-Rust CPU core that already evaluates styles, projects vector geometry in `f64`, joins split polygons, and resolves symbol collisions is uniquely positioned to share one source of truth between raster and SVG outputs.

## Scope and boundaries

SVG export produces a **still image of one settled view** through `MapRenderer` (and the CLI for verification), supporting both Mercator `View` and `ProjectedView` (PROJJSON). Animations, fades, and live interaction are out of scope: draw transitions in their settled state and use `MapSession` for interactive views.

Page layout—margins, legends, scale bars, north arrows, title blocks, and PDF pagination—belongs in the embedding application, as stated in [Why ml2drender](../vision.md#where-the-application-takes-over). The renderer emits a self-contained `<svg>` fragment with a predictable `viewBox` in CSS pixels (and optional physical `width`/`height` or scale metadata derived by the host).

## What the core already provides

Checked at `6ccf335b8`.

- **Style evaluation and layer order.** Compiled layers, filters, paint/layout expressions, and `globalState` / `featureState` evaluation are already shared across backends.
- **Projected geometry and domain clipping.** `reproject.rs` subdivides edges against screen-space tolerance, splits at projection seams, and clips rings along the projection boundary.
- **Polygon joining across tiles.** `export_vector` in [`crates/core/src/export.rs`](../../crates/core/src/export.rs) already unions polygons cut by internal tile borders using `i_overlay`, grouped by source layer and properties.
- **Pluggable text metrics.** [`TextCells`](../../crates/core/src/scene.rs) proved that symbol shaping and collision placement can accept non-SDF metrics without disturbing ordinary RGBA render-test hashes.

## Design questions to resolve

### 1. Joining tile pieces without artifacts

Internal tile borders cause hairlines between adjacent fills, restart `line-dasharray`, add unwanted `line-cap` ends, and split features into awkward fragments for downstream editors. [Rendering backends](rendering-backends.md#join-tile-pieces-for-export) defines the shared pre-projection joining rules:

- **Polygons.** Reuse the `export_vector` `i_overlay` union per `(source_layer, properties)` and measure how often touching polygons with identical attributes merge unintentionally on real tiles (such as adjacent buildings).
- **Lines.** Clip to each tile, then connect endpoints that meet on a shared tile edge with matching source layer, properties, and direction; leave ambiguous junctions (> 2 incident segments) separate.
- **Points.** Keep the copy inside the owning tile and drop buffer duplicates.

### 2. Text and label fidelity

Decide between two output modes—or expose a choice—because print/DTP and web editing have opposite preferences:

| Mode | Output | Trade-off |
| --- | --- | --- |
| **Editable `<text>` / `<textPath>`** | Native SVG text positioned at placed anchors or curved line paths, with `paint-order="stroke fill"` for halos | Small files, selectable/editable in Inkscape or Illustrator, but exact wrapping depends on installed fonts matching the PBF/OpenType metrics used during placement |
| **Outlined `<path>`** | Vector glyph contours (from `font-faces` / `skrifa`) | Exact visual match regardless of viewer fonts and identical halo geometry, but larger files and non-editable text |

Start with `<text>` / `<textPath>` using the existing PBF glyph advances so SVG export works without `font-faces`, and check how much visual drift occurs against CPU RGBA on Latin, CJK, Arabic/RTL, and curved road labels. Evaluate outlined paths as a follow-up when `font-faces` is enabled.

### 3. Non-vector layers and shader effects

Not every MapLibre layer maps cleanly to SVG primitives. Keep vector layers editable and fall back cleanly for pixel-driven effects:

| Layer or property | Initial SVG representation | Open check |
| --- | --- | --- |
| `background`, `fill`, `line`, `circle` | `<rect>`, `<path>`, `<circle>` with exact `fill-rule="evenodd"` or winding, `stroke-dasharray`, `stroke-linecap`, `stroke-linejoin`, `opacity` | Verify `line-offset`, `line-gap-width`, `circle-stroke-*`, and `circle-blur` (Gaussian `<filter>` vs soft radial gradient) |
| `fill-pattern`, `line-pattern`, `symbol` icons | `<defs>` containing `<pattern>` or `<image>` encoded as base64 PNG from the resolved sprite | Keep CRS-locked pattern origin and integer-zoom scale matching `pattern.rs` |
| `raster`, `hillshade`, `color-relief`, `heatmap` | Render that layer (or contiguous run of raster-only layers) with the CPU rasterizer and embed as a clipped `<image href="data:image/png;base64,...">` | Avoid duplicating raster resampling or DEM shading logic in SVG |
| `fill-extrusion`, `sky`, `pitch > 0` | Report as unsupported initially, or rasterize via CPU when explicitly opted in | Keep initial SVG focused on flat Mercator and projected CRS views |

### 4. Document structure, precision, and clipping

- Group output by style layer (`<g id="layer-id" opacity="...">`) so editors can toggle or restyle layers directly, and optionally emit `data-feature-id` when feature IDs are present.
- Apply `<clipPath>` for the viewport and projection domain edge so geometries extending past the border stay clean without corrupting stroke joins at the frame edge.
- Format coordinates with bounded decimal precision (for example, 0.01 CSS px) to keep output size reasonable without introducing visible jitter at 600 dpi.

### 5. Binary size and packaging

Under [ADR 0009](../decisions/0009-pitched-views.md#alternatives-and-consequences), a feature that adds more than 10% to the gzipped standard Wasm module should be considered for a separate one, and flat 2D rendering must not get slower. Gate SVG export behind an opt-in Cargo feature (`svg-export`) during prototyping. Measure its raw and `gzip -9` Wasm delta before deciding whether it belongs in the standard build, behind a feature flag, or in an on-demand module under [Optional Wasm modules](wasm-modules.md).

## Order of work

1. **CLI prototype for flat vector layers.** Emit `<svg>` for `background`, `fill`, `line`, and `circle` in both Mercator and `ProjectedView`, reusing `export_vector` polygon joining and adding line-edge joining.
2. **Visual and structural verification.** Rasterize the generated SVG in headless Chrome (or a pure-Rust SVG rasterizer in tests) and compare against CPU RGBA on `examples/parcels` (`EPSG:6677` 1:500) and a curated subset of MapLibre render-tests covering holes, dashes, caps, joins, and clipping.
3. **Symbols and icons.** Emit collision-resolved point and line labels (`<text>` / `<textPath>`) and sprite icons (`<image>`), verifying label positions against CPU RGBA.
4. **Patterns and raster-layer embeds.** Support `fill-pattern`, `raster`, `hillshade`, and `color-relief` via `<pattern>` and embedded PNG layers so mixed basemap + vector styles export intact.
5. **Public API and bindings.** Measure Wasm size and peak memory, then design `renderSvg` (or `toSvg` / `MapRenderer` export option) consistently across Rust, `@ml2d/render`, `@ml2d/render-node`, Python, and Swift under [ADR 0007](../decisions/0007-host-bindings.md).

## Acceptance criteria

- A polygon with a hole spanning four tiles exports as a single closed `<path>` with no internal seam.
- A dashed road crossing tile borders preserves dash phase across the seam without spurious end caps.
- A projected `EPSG:6677` parcel map with lot numbers matches the CPU 300 dpi raster reference when rasterized, while keeping parcel boundaries editable as `<path>` elements and lot numbers readable as text.
- Enabling `svg-export` does not alter any existing RGBA render-test hash or regress 2D benchmark timings.
