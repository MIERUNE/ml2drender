---
type: Issue
title: Rendering backends and an interactive terminal map
status: draft
---

# Rendering backends and an interactive terminal map

**Design proposal.** The terminal UI, drawing interface and recording format below are ideas for experiments. The existing CPU renderer remains the default and must continue to work in pure Rust and WebAssembly without a GPU.

## First experiment — a terminal map

Draw streets and rivers with Unicode Braille dots, use ANSI background colors for land and water, and place readable names and emoji over the map. A Braille cell contains two columns of four dots, so a 160 × 50 cell viewport provides a 320 × 200 dot grid. Use the actual cell aspect ratio when available.

Each cell has one foreground and one background color. Where several features cross a cell, use style draw order to resolve competing colors. A text label or icon occupies whole cells. Measure its display width before collision detection, including wide CJK characters and emoji sequences. Reserve both cells of a wide glyph and clear both when it moves. Offer plain ASCII and monochrome fallbacks.

Use ordinary MapLibre expressions for the choice of symbol. For example, a terminal-oriented style could set `text-field` to this expression when its data has a `class` property.

```json
["match", ["get", "class"], "railway", "🚉", "hospital", "🏥", "cafe", "☕", "park", "🌳", "•"]
```

### Interaction

| Input | Proposed behavior |
| --- | --- |
| Wheel up / down | Zoom around the pointer in fractional steps |
| Left drag | Pan |
| Right drag | Rotate around the view center |
| Click | Inspect the feature under the pointer |
| Double click | Zoom in at the pointer |
| Arrow keys or `hjkl`, `+` / `-` | Pan and zoom without a mouse |
| `b`, `l`, `q` | Toggle Braille, toggle labels, quit |

In the CLI, enable mouse capture on supported terminals. For example, [crossterm mouse events](https://docs.rs/crossterm/latest/crossterm/event/struct.MouseEvent.html) carry a column, row and event kind. Detect double clicks in the host. Keep keyboard controls available and restore terminal settings on exit or error.

For wheel zoom, subtract the map pane's origin and use the center of the reported cell as the anchor. Convert it to map coordinates with the old camera. Apply the zoom, then adjust the camera center so the same map point projects back to the same cell. Account for bearing and cell aspect ratio. Coalesce wheel events before drawing and avoid assuming precise trackpad deltas.

The host owns input, time, resource loading and terminal output. Follow the progressive redraw model of [`Renderer::render_frame`](../../crates/core/src/lib.rs). Show available data while resources load, redraw on arrival even if the camera has stopped, and write only changed runs of cells. Keep terminal I/O out of core.

## Where to separate drawing from preparation

Start with a small CLI prototype that converts RGBA to Braille to test input, latency and redraws. To preserve readable labels and feature identity, a second prototype should receive paths and placed symbols before rasterization.

Share style evaluation, tile selection, projection, and placement logic where possible. Let each output supply its own text metrics. The key boundary is before geometry loses information needed by another output.

- [FillBucket](../../crates/core/src/render/mod.rs) retains rings and triangle indices. SVG can use the rings directly.
- [LineGeom](../../crates/core/src/render/line.rs) can replace raw lines with tessellated geometry. Expose paths before that conversion for path consumers.
- [Symbol drawing](../../crates/core/src/symbol/draw.rs) can use placed glyphs and icons. Keep label text available for terminal output. SDF glyph images alone cannot supply vector font outlines.

Try a private drawing interface that borrows batches of paths, circles, symbols and images, with clipping and layer compositing. CPU and GPU implementations can reuse prepared meshes. A GPU backend should cache buffers across frames and present directly to a surface when possible. SVG can emit editable paths. Leave PDF page size, margins, legends and page layout to the embedding application.

## Optional display list

A display list records ordered drawing operations for replay. There is no single interchange format assumed here. Useful precedents include [SkPicture](https://api.skia.org/classSkPicture.html), [Cairo recording surfaces](https://cairographics.org/manual/cairo-Recording-Surfaces.html) and [Vello Scene](https://docs.rs/vello/latest/vello/struct.Scene.html).

Make recording an optional consumer of the same batches. Only a recorder needs to retain geometry and resources beyond the draw call. Preserve layer order, clips, blend groups and optional feature IDs. A recording captures a particular view and placement result. A camera change can require new layout and placement. Defer a stable wire format until two consumers can replay the same scene.

## Checks before adoption

- Test cursor anchoring at nonzero bearing and after resizing the map pane.
- Compare incremental terminal updates with a full redraw, especially when a wide label disappears or is replaced by a narrow one.
- Measure frame time, peak memory and bytes written during pan and zoom.
- Compare CPU render-test verdicts, image hashes and WASM benchmarks before and after extracting any shared drawing code.
