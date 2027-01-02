---
type: Issue
title: Rendering backends and an interactive terminal map
status: draft
---

# Rendering backends and an interactive terminal map

The [terminal map](../../examples/terminal/README.md) is an experimental second consumer of the rendering pipeline. The backend interface and recording format are still open questions. The CPU renderer remains the default and must continue to work in pure Rust and WebAssembly without a GPU.

WebGPU is no longer a candidate: `createBrowserMap` draws [flat maps and globes with it](../../README.md#draw-with-webgpu) as an experimental option. What a session still has to pass on to it is in the [interactive map roadmap](interactive-map-roadmap.md). The [full record at `28125bad6`](https://github.com/MIERUNE/ml2drender/blob/28125bad6/docs/issues/rendering-backends.md) keeps the design notes of the parts that have landed.

## Composing a projection with pitch and terrain

Both backends tilt explicit PROJJSON views and globes and draw buildings, terrain and elevated GeoJSON lines on them, with labels and circles standing on the ground. On the CPU this is the [software perspective](software-perspective.md) pass. Two rules hold for any further backend.

- **Scale of heights.** The square root of the absolute Jacobian determinant of the projection at the target gives device pixels per meter. A target without a valid inverse or height scale cannot support a 3D scene.
- **Order of transformations.** Add the elevation first, then apply bearing, pitch and the near plane. A change of pitch invalidates screen positions but keeps the geometry in CRS units.

Ground shadows and ambient occlusion on terrain, and ground that steep relief brings into view from outside the picture, remain open.

## First experiment — a terminal map

Draw streets and rivers with Unicode Braille dots, use ANSI background colors for land and water, and place readable names and emoji over the map. A Braille cell contains two columns of four dots, so a 160 × 50 cell viewport provides a 320 × 200 dot grid. Use the actual cell aspect ratio when available.

Each cell has one foreground and one background color. Where several features cross a cell, use style draw order to resolve competing colors. A text label or icon occupies whole cells. Measure its display width before collision detection, including wide CJK characters and emoji sequences. Reserve both cells of a wide glyph and clear both when it moves. Offer plain ASCII and monochrome fallbacks.

Use ordinary MapLibre expressions for the choice of symbol. For example, a terminal-oriented style could set `text-field` to this expression when its data has a `class` property.

```json
["match", ["get", "class"], "railway", "🚉", "hospital", "🏥", "cafe", "☕", "park", "🌳", "•"]
```

### Interaction

| Input | Behavior |
| --- | --- |
| Wheel up / down | Zoom around the pointer in fractional steps |
| Left drag | Pan |
| Right drag | Rotate around the view center |
| Click | Inspect the feature under the pointer |
| Double click | Zoom in at the pointer |
| Arrow keys or `wasd`, `+` / `-` | Pan and zoom without a mouse |
| `b`, `l`, `q` | Toggle Braille, toggle labels, quit |

The CLI captures mouse events in terminal cell coordinates. Detect double clicks in the host. Keep keyboard controls available and restore terminal settings on exit or error.

For wheel zoom, subtract the map pane's origin and use the center of the reported cell as the anchor. Convert it to map coordinates with the old camera. Apply the zoom, then adjust the camera center so the same map point projects back to the same cell. Account for bearing and cell aspect ratio. Coalesce wheel events before drawing and avoid assuming precise trackpad deltas.

The host owns input, time, resource loading and terminal output. Follow the progressive redraw model of [`Renderer::render_frame`](../../crates/core/src/lib.rs). Show available data while resources load, redraw on arrival even if the camera has stopped, and write only changed runs of cells. Keep terminal I/O out of core.

## Assumptions exposed by the terminal renderer

The CLI can convert a finished RGBA image to Braille or consume a [Scene](../../crates/core/src/scene.rs). The latter records operations inside CPU drawing code. Five observations constrain a future interface.

| Observation | Implication for the boundary |
| --- | --- |
| A projected fill disappeared when the CPU scanned its boundary and skipped the triangle loop. | Emit the polygon before choosing how to rasterize its interior. |
| Triangulation introduces internal diagonals. Drawing every triangle edge would expose them. | Preserve original rings, holes and explicit outlines separately from the mesh. |
| SDF quads lose the original text. The terminal needs grapheme clusters and cell widths, including for text without PBF glyphs. | Have the output supply its metrics before layout, and its snapping rule before placement. |
| Hillshade needs sampled pixels. Converting the entire frame to two colors per cell can turn a road into a solid background. | Allow a raster surface at a specific point in layer order. Keep later strokes and labels separate. |
| Vector mode still runs CPU rasterization. The CLI uses frame alpha at the globe horizon and a terrain snapshot for shaded maps. | Make pixel production an explicit dependency. Measure the cost of rasterization separately from shared preparation. |

Placing labels with SDF metrics and testing them again in cells caused two problems. A label rejected by the second test left a gap because its other candidates were gone, and picking could disagree with the visible cells. The [first layout experiment](#first-layout-experiment) replaced the second test by supplying cell metrics before placement.

## Terminal rendering gaps

The [capture loop](../../crates/core/src/lib.rs) marks layers that drew something needing pixels with `SceneItem::RequiresRaster`. A visible dashed line or a fill group at 25% opacity can switch the whole frame to Hybrid. The CPU already computes those pixels. The tradeoff is that unrelated roads lose the vector backend's stroke detail for that frame.

| Open question | Test |
| --- | --- |
| Can a backend composite a single layer and keep nearby layers as paths? | Overlap two opaque polygons in one translucent group. Apply opacity once and compare the overlap with the rest of the group. Preserve dash phase across tile boundaries. |
| How should a cell represent a partially covered label? | A later opaque solid fill currently suppresses a label if it covers any occupied cell center. Test translucent groups, patterned fills, lines, circles, raster overlays and icons. Captured frames omit symbol text, so Hybrid shows only terminal labels. Images inside text are omitted too. |
| Can a consumer clip without a color buffer? | Compare a transparent map interior with points outside the globe. Preserve nonrectangular tile ownership when projecting adjacent tiles. |
| Which feature did the user actually see? | Compare the CPU feature index with the final cells for wide labels, hidden candidates and overlapping roads. Preserve feature identity through batching and test the frame currently on screen. |
| Can the host distinguish approximations from omitted operations? | Track sprite icons, line caps and joins, blur and other effects beyond the current raster marker. Check whether the host can choose a cheaper fallback. |
| How far does an edit propagate? | Toggle one feature, replace a label and change an offscreen feature. Compare affected cells, bytes written and placement work with a full redraw. |

## Where to separate drawing from preparation

The two stages below are a working hypothesis. Choose the stage per layer. An SVG or terminal renderer could consume projected ground paths and still need the original height data for buildings.

Prepared layers can retain tile coordinates, paths, text and reusable meshes. A GPU consumer could retain these across camera changes and update transforms independently. The CPU can keep using its existing buckets. Consumers such as the terminal and SVG can use screen-space commands after projection and placement. SVG would also test dash phase, patterns, clipping and compositing.

Share style evaluation, tile selection, projection, and placement logic where possible. Let each output supply its own text metrics and position snapping. The key boundary is before geometry loses information needed by another output.

- [FillBucket](../../crates/core/src/render/fill.rs) retains rings and triangle indices. Its rings are cut at tile edges, so SVG needs them [joined](#join-tile-pieces-for-export) first.
- [LineGeom](../../crates/core/src/render/line.rs) can replace raw lines with tessellated geometry. Expose paths before that conversion for path consumers.
- [Symbol drawing](../../crates/core/src/symbol/draw.rs) can use placed glyphs and icons. Keep label text available for terminal output. SDF glyph images alone cannot supply vector font outlines.

Try a private drawing interface that borrows batches of paths, circles, symbols and images, with clipping and layer compositing. CPU and GPU implementations can reuse prepared meshes. A GPU backend should cache buffers across frames and present directly to a surface when possible. SVG can emit editable paths. Leave PDF page size, margins, legends and page layout to the embedding application.

## Optional display list

A display list records ordered drawing operations for replay. There is no single interchange format assumed here. Useful precedents include [SkPicture](https://api.skia.org/classSkPicture.html), [Cairo recording surfaces](https://cairographics.org/manual/cairo-Recording-Surfaces.html) and [Vello Scene](https://docs.rs/vello/latest/vello/struct.Scene.html).

Make recording an optional consumer of the same batches. A self-contained recording must own its geometry and resources. Holding references to all frame buckets would defeat early eviction with `set_keep_buckets(false)`. Preserve layer order, clips, blend groups and optional feature IDs. A recording captures a particular view and placement result. A camera change can require new layout and placement. Defer a stable wire format until two consumers can replay the same scene.

## Join tile pieces for export

SVG and glTF exports should contain whole features, without cuts at internal tile edges. Cuts can show as hairlines in SVG, restart dashes, add line caps and leave walls inside buildings. They also make the result harder to edit.

Make joining a shared step that only exports use. It runs on source geometry before projection, stroking, triangulation and wall generation. The CPU, GPU and terminal renderers keep working tile by tile. Joining holds the pieces from every tile of a source layer at once, so measure its peak memory on dense tiles.

`export_vector` in [lib.rs](../../crates/core/src/lib.rs), used by `getTile`, already joins polygons this way but only clips lines to each tile.

| Geometry | Rule |
| --- | --- |
| Polygons | Start from the `getTile` method, which takes the union of cut pieces with equal source layer and properties. It ignores IDs because some tilesets assign them per tile. |
| Lines | New work. Clip each piece to its tile, then connect ends that meet on a shared edge and have equal source layer, properties and direction. Leave the ends separate when more than one match is possible. |
| Points | Keep the copy in the tile that contains the point and drop buffer copies. |

Equal properties do not prove that two pieces came from the same feature. Touching buildings with the same attributes can merge if both cross a tile edge. Check how often this happens in real tiles, and whether shared edges or stable IDs can separate them. Coordinates rounded differently in neighboring tiles may also need a small tolerance.

Features still end at the boundary of the exported area. Choose whether glTF closes buildings there with a wall or includes the whole building.

Test a polygon with a hole across four tiles, a dashed line across several edges, lines that cross exactly on an edge, and touching buildings with equal and different heights.

## Candidate: SVG export

SVG output is a still image of one view, for printing, editing and embedding. It belongs with `MapRenderer`. Animation is out of scope: draw transitions and fades in their settled state, and use the raster renderer for moving maps and video frames. See [Resolution-independent SVG export](svg-export.md) for the detailed design, text-mode trade-offs, binary-size constraints, and verification plan.

## Candidate: glTF export

A binary glTF (GLB) file could carry a styled map into Blender, three.js and other 3D tools. This is an export for a chosen area and reference zoom, closer to `getTile` than to drawing a view. It has no camera, so it would show whether prepared geometry still depends on the screen. The reader resolves occlusion, so the exporter needs no depth buffer.

Start with the ground as an image from the CPU renderer, and add buildings and terrain as meshes. Drawing the ground layers into one image avoids coplanar meshes that flicker and keeps their style order.

| Concern | Starting point |
| --- | --- |
| Line widths, text sizes and zoom expressions depend on zoom | Evaluate them at the reference zoom |
| Buildings are cut at tile edges, which can leave internal walls | [Join the pieces](#join-tile-pieces-for-export) before building walls |
| Mercator scale varies with latitude, and world coordinates exceed `f32` precision | Use meters around a local origin |
| Labels have no viewpoint for placement | Omit them at first, or export only positions and text |

The [WebGPU prototype](../../examples/webgpu-prototype/README.md#buildings-and-terrain) evaluates `fill-extrusion` and builds roof and wall triangles. Export still needs geometry in local meters before projection, joined tile pieces, a terrain mesh from DEM tiles and a GLB writer. The export does not test reuse of GPU buffers while zoom or pitch changes, so it does not replace a GPU prototype.

To check a first version, open an area with buildings across a tile edge in Blender. Confirm the heights, scale, orientation, wall normals and alignment between the ground image and the meshes.

## Height and occlusion

- Define height and occlusion rules at the interface. Keep the depth buffer private to each backend, and allocate it on the CPU only for scenes with buildings, terrain or meshes.
- Backends resolve pixel visibility. Shared placement and picking need a point visibility query so that a hidden label cannot block another candidate or receive a click. Terrain and building occlusion need separate tests.
- Global illumination is out of scope. The style specification gives buildings a map color and no physical material, so reflected light would shift colors the author chose. It would also make it harder to bound the neighboring data a tile needs.

### Lighting for independently rendered tiles

Adjacent tiles must agree at their edges even when rendered in separate requests.

- Tiles stay orthographic at pitch 0, where vertical walls have no area.
- Shade and cast shadows from the roof height over the whole footprint, before clipping to a tile. Apply `fill-extrusion-opacity` once, after resolving which roof is visible within the layer.
- Cap the reach of shadows at low sun angles, and include the neighboring buildings within that reach and within the radius of ambient occlusion.
- Ambient occlusion dims only ambient light, and shadows only direct light. Otherwise a wall would dim sunlit ground, and shadow would be counted twice.

Check seams by comparing separately rendered tiles with one render of the same area, including a roof across an edge and a shadow cast from outside the tile. One height per pixel leaves steps between adjacent roofs of different heights.

## Spatial indexes for drawing

A hierarchy can help drawing as well as retrieval. The two uses share bounds but not purpose or lifetime. [Hierarchical sources](source-abstraction.md#hierarchical-sources) covers what to fetch. Drawing would use an index to skip batches outside the view, find what a dirty region touches, choose groups of triangles or points for the GPU, and test rays for picking and label occlusion.

- **Reuse source bounds.** Before culling a batch, transform its bounds into the test space and allow for strokes, translations and halos. Keep candidates when a safe bound is unavailable. Build a finer index only when a batch is too coarse, and only once something needs it. Drawing without an index must give the same result.
- **Keep the draw order.** An index selects candidates. In 2D they must return to style and feature order before painting, so a Morton or Hilbert order cannot become the paint order. Opaque 3D geometry with a depth buffer can be reordered more freely. Translucent geometry generally needs back-to-front order.
- **Share the displayed set.** Decide once which parents and children a frame shows. Publish the camera, batch revisions, masks and picking results together when presentation succeeds. A failed presentation leaves the previous frame pickable.
- **Separate lifetimes.** An index over batch-local coordinates can survive camera changes. One over screen positions, as for label collisions, usually cannot.

In the 2D [point experiments](../measurements/spatial-candidates.md), a linear coordinate scan gave most of the saving on a narrow strip, and an index did not help when nearly every point was visible. A separate unpublished 2D prototype suggests that repeatedly repainting a small region over many features in one tile can justify a local index. These preliminary results come from synthetic data. The benefit of indexing real map tiles remains open.

Compare against a linear scan on real tiles. Report absolute frame time with picking on and off, how often the index is used, its construction cost, the number of frames needed to recover that cost and the memory retained until eviction.

[Spatial indexes for 2D and 3D](spatial-indexes.md) compares candidate structures and outlines how to measure CPU selection and GPU transfer costs.

## First layout experiment

The terminal now passes [`TextCells`](../../crates/core/src/scene.rs), which holds the cell size and a function that returns the column count of each grapheme. Core treats graphemes as glyphs without bitmaps, so the existing line breaking and line layout apply. Placement snaps each candidate box to whole cells before testing it. Collision, picking and drawing then share that box.

- Words stay whole when a name wraps, and a zero-width space takes priority as a break point.
- A label that loses a collision can move to another `text-variable-anchor` position.
- Picking matched the displayed label in every cell of 24 dense layouts, including rotated and globe views.
- Capturing with cells requests no glyphs. Ordinary RGBA shaping and its render-test hashes are unchanged.

**The boundary needs two inputs from each output: metrics and position snapping.** SVG needs no snapping, so font advances alone may be enough. That is untested.

Several gaps remain:

- One em is one row whatever `text-size` says. `symbol-spacing` shrinks with the text, but icon collision boxes keep their pixel size.
- Vector mode reserves space for icons it does not draw.
- The terminal hides labels covered by a later opaque fill after placement, so they still reserve space.
- Vertical, rotated and line-following text becomes horizontal. Colors of individual `format` sections are ignored.

## Follow-up experiment on fills without a framebuffer

Start with solid fills in a flat view. Borrow projected rings, explicit outlines, clipping information and paint in style order before the CPU chooses a scan or triangle pass. Have the CLI consume these batches without allocating the CPU color target. Compare the resulting cells with the current Vector path for holes, shared tile edges and overlapping layers. Then test globe clipping with a coverage mask independent of frame alpha.

Keep a record of unsupported operations such as patterned fills, dashed strokes and sprite icons. Check that the caller can identify affected layers and choose a fallback. For CPU output, require unchanged render-test verdicts and image hashes and check the existing WASM benchmarks. Measure time and peak memory on the terminal path before extending the experiment to lines or symbols.

## Drawing with WebGPU outside the browser

The core prepares tiles, labels and meshes and emits buffers with an ordered list of draw commands. It does not depend on a GPU API. The browser host runs the commands from TypeScript, which avoids wasm-bindgen and a larger module. The cost is a private command format that Rust and TypeScript must keep in step.

A native app could run the same commands and WGSL with [`wgpu`](https://github.com/gfx-rs/wgpu) in a separate crate, on Metal, Vulkan or D3D12. The [native replay](../measurements/wgpu-replay/README.md) draws solid fills and lines on Metal this way, including paint changes and an update without presentation. Changes to geometry and other layer types still need verification. Keep the format private until both hosts can replay the same scenes, as with the [display list](#optional-display-list). A backend written directly against Metal would serve only Apple platforms, so consider it only for the size of `wgpu` in an app, a measured overhead, or close integration with existing Metal drawing.

- Tile preparation and label placement stay on the CPU and do not get faster.
- A still image must be read back from the GPU, so the CPU renderer may stay faster for small ones. Many serverless hosts have no GPU at all.
- GPU output differs between devices. Judge it by the tolerances of the render tests. Hashes and snapshots stay specific to the CPU renderer.

Work on the speed of edits goes to this backend. Retained buffers let an edit upload only what changed, and a [prototype without tiles](../measurements/untiled-batches.md) prepared an edit of one polygon among 100,000 in 0.02 ms. The CPU renderer has to draw and pick an edit correctly. Work on still images also makes it faster in motion, which is welcome but not a goal of its own.

## Open questions for GPU / surface sessions

In browsers the worker draws on its own offscreen canvas and hands an `ImageBitmap` to the page. The session closes bitmaps of frames that are never presented, and WebGPU redraws the whole view from retained buffers. A native surface leaves two questions.

- **Supplying the target.** How does a host pass and resize a native window surface without platform types in the core or broken headless sessions?
- **Skipped frames.** Does a frame that is overtaken before it is presented need an explicit release, where no `ImageBitmap` owns its memory?

## Checks before adoption

- Test cursor anchoring at nonzero bearing and after resizing the map pane.
- Compare incremental terminal updates with a full redraw, especially when a wide label disappears or is replaced by a narrow one.
- Measure frame time, peak memory and bytes written during pan and zoom.
- Compare CPU render-test verdicts, image hashes and WASM benchmarks before and after extracting any shared drawing code.
