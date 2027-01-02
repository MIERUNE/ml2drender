---
type: Issue
title: Rendering backends and an interactive terminal map
status: draft
---

# Rendering backends and an interactive terminal map

The [terminal map](../../examples/terminal/README.md) is an experimental second consumer of the rendering pipeline. The backend interface and recording format are still open questions. The existing CPU renderer remains the default and must continue to work in pure Rust and WebAssembly without a GPU.

## Composing a projection with pitch and terrain

The WebGPU prototype supports explicit PROJJSON viewports at 0–60 degrees of pitch, including elevated GeoJSON lines, extrusions and terrain. The globe uses its own terrain mesh and camera. The [software perspective entry point](../../examples/webgpu-prototype/README.md#software-perspective) supports terrain, elevated GeoJSON lines and buildings in Mercator, explicit PROJJSON, globe and transition views. Its globe camera streams the elevation grids into an output-sized depth buffer and reuses the tilted map for ground color. Roofs and walls reuse that depth buffer and the ground picture for translucent faces. Both backends resample host grids on the globe to keep coarse cells from cutting through the sphere.

The projected camera takes its target from the inverse projection of the output center and samples the DEM there. The Mercator source cover can have a different center, bearing and pixel ratio. The square root of the absolute projection Jacobian determinant gives the local vertical scale in device pixels per meter. This preserves area scale locally even when the two axes have different scales. A target without a valid inverse or height scale cannot support a 3D scene.

The warp applies perspective after bearing. Its inverse mesh covers the tilted footprint before requesting tiles. Raster tiles and fading parents select mip levels independently from neighboring output pixels. A change in pitch invalidates screen positions while preserving CRS geometry.

For 3D surfaces, the camera adds elevation before pitch and clips at the near plane before perspective division. A regular Mercator grid can have irregular spacing in the output CRS. Rust projects its vertices, building faces and elevated lines into the same screen and depth coordinates for WebGPU and queries. The ground texture already shows the tilted map. The fragment shader and point queries use the nearest surface depth to recover an untilted ground position, then project that position into the texture at zero relative height.

The globe and transition share a camera for buildings and elevated lines. In explicit CRS views, partially visible building and terrain triangles are clipped at the projection boundary before the near plane. This uses four temporary vertices and keeps the one-row terrain traversal. Curved cuts are approximated by chords and a triangle whose vertices all fall outside the domain is omitted.

Both backends place viewport-aligned text, icons and circles on Mercator, globe and explicit CRS terrain. The anchor follows the terrain height. In an explicit CRS, the projected ground can fold over itself, so Rust checks visibility with a depth map of at most 512 × 512 samples. Placement and picking share that check. Map-aligned marks remain part of the ground texture.

Remaining work includes expanding the source cover and texture for terrain relief and projecting ground shadows and ambient occlusion. The current texture covers the footprint of the tilted plane. Steep terrain can bring points outside it into view.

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

Buildings and terrain are meshes. Offer two forms for the layers on the ground:

| Form | Result | Suited to |
| --- | --- | --- |
| Image (first) | One picture from the CPU renderer, used as the texture of the terrain mesh, with [feature IDs in textures](#ids-for-the-ground-image). It keeps the style order, patterns and blur, and cannot flicker. | Faithful appearance, small files, picking |
| Meshes | Fills as triangles, lines as ribbons whose width is converted to meters at the reference zoom, and points. Overlapping features all remain. Report patterns, dashes and blur that are lost. Raster layers stay in the image. | Editing and reusing shapes |

| Concern | Starting point |
| --- | --- |
| Line widths, text sizes and zoom expressions depend on zoom | Evaluate them at the reference zoom |
| Buildings are cut at tile edges, which can leave internal walls | [Join the pieces](#join-tile-pieces-for-export) before building walls |
| Mercator scale varies with latitude, and world coordinates exceed `f32` precision | Use meters around a local origin |
| Labels have no viewpoint for placement | Omit them at first, or export only positions and text |

The [WebGPU prototype](../../examples/webgpu-prototype/README.md#buildings-and-terrain) evaluates `fill-extrusion` and builds roof and wall triangles. Export still needs geometry in local meters before projection, joined tile pieces, a terrain mesh from DEM tiles and a GLB writer. The export does not test reuse of GPU buffers while zoom or pitch changes, so it does not replace a GPU prototype.

### Terrain and draping

Simplify the DEM to a height tolerance in meters, so that plains need few triangles and hills keep their shape. Cesium's [quantized-mesh](https://github.com/CesiumGS/quantized-mesh) terrain tiles use such irregular meshes, but they are a separate file format that cannot be embedded in glTF and has no feature properties.

Try [MARTINI](https://github.com/mapbox/martini) first. Its regular hierarchy of triangles makes it quick to find the triangle under a point. It needs a square grid of 2^k+1 samples, so resample the DEM of the whole area into one grid. Simplifying each tile alone can open cracks at the edges. [Delatin](https://github.com/mapbox/delatin) usually needs fewer triangles and accepts other grid sizes, but finding a triangle needs a separate index.

- **Image:** give the terrain vertices texture coordinates. No cutting is needed.
- **Fills and lines as meshes:** cut them along the terrain triangles and interpolate the height at each new vertex. Every piece then lies in the plane of one triangle. Raise each style layer by a small offset to avoid flicker, including on flat ground, and check it from far away.
- **Buildings:** raise the whole building by the height at one point and extend the walls down to the lowest ground under the outline, so that no gap shows on a slope.

A full-coverage fill adds about as many triangles as the terrain itself, so the tolerance controls the size of both. Keep `f32` positions at first. [`KHR_mesh_quantization`](https://github.com/KhronosGroup/glTF/tree/main/extensions/2.0/Khronos/KHR_mesh_quantization) allows 16-bit positions, but must be listed in `extensionsRequired`, so readers without it cannot open the file. Make it a later option.

### Feature IDs and properties

Write each map feature and its properties with the two extensions that [3D Tiles 1.1](https://docs.ogc.org/cs/22-025r4/22-025r4.html) uses, so that a picked building still has its attributes:

- [`EXT_mesh_features`](https://github.com/CesiumGS/glTF/tree/3d-tiles-next/extensions/2.0/Vendor/EXT_mesh_features) gives every vertex a feature ID in `_FEATURE_ID_0`.
- [`EXT_structural_metadata`](https://github.com/CesiumGS/glTF/tree/3d-tiles-next/extensions/2.0/Vendor/EXT_structural_metadata) stores typed columns in a property table. The feature ID is the row number.

Both specifications still say "Draft", and their Khronos pull requests ([#2082](https://github.com/KhronosGroup/glTF/pull/2082), [#2151](https://github.com/KhronosGroup/glTF/pull/2151)) were open on 2027-01-03. List them in `extensionsUsed` and leave them out of `extensionsRequired`, so that readers without support still show the meshes.

Cover buildings, fills, lines and points. Use one class and one table per source layer, shared by every style layer that draws it. Map properties as follows:

| Source data | Output |
| --- | --- |
| Row number | `UNSIGNED_SHORT` padded to 4 bytes, or `FLOAT` for more than 65,536 rows. `FLOAT` is exact up to 2^24, and `UNSIGNED_INT` is not allowed for vertex attributes. Split larger tables. |
| Source feature ID | A separate column, when present. MVT IDs are 64-bit integers, and GeoJSON IDs can be strings. |
| Property name such as `name:ja` | Property IDs allow only ASCII letters, digits and `_`, and cannot start with a digit. Generate a unique ID and keep the original in `name`. |
| Numbers, strings, booleans | `SCALAR`, `STRING` and `BOOLEAN` columns |
| Key with mixed types, arrays or objects | `STRING`, with arrays and objects as JSON |
| Value missing from some features | A `noData` value that does not occur in the column. `BOOLEAN` has no `noData`, so use an `ENUM` with a third value. |

A source feature is one row, even with several polygons. Joining decides which pieces belong to it. `export_vector` ignores source IDs and can merge touching buildings with equal properties. The export instead joins pieces that meet at a tile edge by ID, and by equal properties only where the other tile has no feature with the same ID. The [open check on joining](#join-tile-pieces-for-export) remains for tilesets without common IDs.

Lines also need joining, which is new work. Until then, a line cut at a tile edge has one row per piece.

#### IDs for the ground image

Features in the ground image have no vertices of their own, so store their IDs in textures on the terrain mesh. Each set of feature IDs refers to one property table. Write one set per source layer, with `nullFeatureId` where the layer draws nothing. Features of different source layers can then overlap. Within a source layer, the topmost feature wins.

IDs are little-endian bytes in chosen channels and cannot be blended. They need a drawing pass without antialiasing, a lossless image and nearest filtering. Two channels hold 65,535 features beside the null value. Measure how many textures a typical basemap needs, and let the caller choose the source layers.

#### Placing the file

glTF has no field for a map CRS. Return the local origin and its CRS alongside the file, so that the host can place it on a globe or write a 3D Tiles `tileset.json`. Tilesets stay outside the first version.

### Checking a first version

To check a first version, open an area with buildings across a tile edge in Blender. Confirm the heights, scale, orientation, wall normals and alignment between the ground image and the meshes. Repeat on a steep slope and check for gaps under buildings, cracks in the terrain and flicker between draped layers.

Then run the [3D Tiles validator](https://github.com/CesiumGS/3d-tiles-validator) on the GLB with `--tileContentFile`, which checks both extensions. Pick a building and a road in CesiumJS, in both forms, and compare their properties with the source, including a Japanese property name, a missing value and a building joined from two tiles. Record the triangle count and file size at several height tolerances, with and without the property tables and ID textures.

## Height and occlusion

The [WebGPU experiment](../../examples/webgpu-prototype/README.md#visibility-and-limits) shares depth across building layers and a host-supplied height grid. The executor keeps the indexed elevation grid across camera changes, draws visible blocks in one pass and can reuse north-up building and shadow buffers during turns. Point queries intersect the displayed grid and projected building triangles to exclude buildings hidden by a ridge or another building. The [draped map](../../examples/webgpu-prototype/README.md#ground-fills-and-roads) composes surface layers including circles, labels and icons into a viewport-sized texture, with bearing and pitch active together. It samples that texture on the visible ground and maps point queries back into the flat index. The host can [join decoded XYZ elevation tiles](../../examples/webgpu-prototype/README.md#camera-and-elevation-input) with parent fallback. Next, extend tile coverage beyond the flat viewport, choose terrain detail as the camera moves and place screen-facing labels after occlusion. The [camera replay](../../examples/webgpu-prototype/README.md#cost-of-camera-and-scene-changes) measures preparation and uploads through submission. Measure CPU mesh generation, pick projection and retained offscreen geometry in dense building scenes before caching additional data.

- Define height and occlusion rules at the interface. Keep the depth buffer private to each backend.
- Backends resolve pixel visibility. Shared placement and picking need a point visibility query so that a hidden label cannot block another candidate or receive a click. Terrain and building occlusion need separate tests.
- **Flat-plane `pitch` without depth**: tilting a flat 2D map needs no depth buffer (draw in style order and clip above the horizon behind `sky`). Main requirements beyond `pitch = 0` are frustum multi-zoom tile coverage, near-plane and horizon clipping, perspective-correct (`1/w`) varying interpolation or triangle subdivision, `*-pitch-alignment` / `*-pitch-scale` with pitched label planes, and bypassing affine scroll-blitting. A minimal prototype can reuse the existing `reproject::Warp` path without affecting `pitch = 0` SIMD paths.
- **Lazy CPU depth buffer for extrusions, terrain and future 3D meshes**: `fill-extrusion` practically requires a depth buffer for concave/courtyard self-occlusion, overlapping `fill-extrusion-base` geometry and single-pass translucent `fill-extrusion-opacity`. Allocate depth storage lazily only when a scene includes extrusions, terrain or 3D meshes (512² is 1 MiB at `f32` or 512 KiB at `u16`), and measure the Wasm high-water mark after switching back to 2D. Once perspective projection and lazy depth storage exist, the same pure-Rust CPU triangle rasterizer can also draw draped terrain and low-to-medium poly 3D meshes (e.g. future MapLibre `model` / glTF landmark layers) for GPU-less static snapshots and headless tests, while dense 3D Tiles and 60 fps interactive PBR belong on a GPU backend.
- **Ambient occlusion**: the WebGPU demo approximates contact shading with wall and ground distance bands. Measure mesh and mask costs before enabling it for dense city scenes. For concave corners, narrow streets and general 3D meshes, an optional screen-space ambient occlusion (SSAO) pass over the same depth buffer—computed at half resolution with a depth-aware separable bilateral blur using `fearless_simd`—is feasible on CPU for static exports or high-quality modes when the extra frame cost is acceptable.

The [shared camera experiment](../measurements/tilted-camera.md) draws CPU buildings in Mercator views at pitches from 0 to 60 degrees with a lazy depth buffer. Its [shadow strips](../../crates/core/src/render/extrusion/field.rs) follow the sunlight on the map and survive camera moves. Buildings with different opacities can cast overlapping shadows on ground, roofs and walls. CPU buildings on a globe remain open. The [software perspective experiment](software-perspective.md) supports terrain in Mercator with limited coverage. Tiles keep the method below.

### Lighting for independently rendered tiles

Adjacent tiles must agree at their edges even when rendered in separate requests. For flat Mercator tiles, keep an orthographic view at `pitch = 0`. Vertical walls then have zero projected area. Pitched interactive views can handle walls and depth separately.

Use the existing scanline fills to record the visible roof height per pixel and layer. For sloped roofs, derive `z(x, y)` from `fill-extrusion-roof-*` over the whole building footprint before clipping to a tile. Use that surface for both shading and casting shadows. Apply `fill-extrusion-opacity` once after resolving roof visibility within the layer.

- **Direct light and shadows.** For buildings that extend down to the ground, sweep the height buffer away from the light. At each step, lower the incoming shadow by the drop along the light ray (`shadow_h -= Δh`). A surface below that height is in shadow. Carry `max(shadow_h, height)` forward. Independent scanlines can run in SIMD, with $O(W \times H)$ work over the padded grid. Scale the loss of direct light by `light.shadow-intensity`. Raised structures need height intervals to let light pass underneath.
- **Ambient light and ground AO.** Use `light.ambient-color` and `light.ambient-intensity` for the light that remains in shadow. Estimate ground contact from the distance to nearby walls using `fill-extrusion-ambient-occlusion-ground-{intensity,radius}`. Fade the effect as the base rises and avoid counting the same corner twice.

Apply ground AO only to ambient light and directional shadows only to direct light. For each color channel, let `A` and `D` be the ambient and direct contributions on unobstructed ground, `ao` the fraction of ambient light that reaches the ground, and `s` the shadow coverage. Multiply the ground color by `(A * ao + D * (1 - s * shadow_intensity)) / max(A + D, ε)`. This keeps direct sunlight intact near a wall and avoids attenuating ambient light twice in shadow.

Cap shadow reach at low sun angles. Include enough neighboring geometry toward the light for that reach and on all sides for the AO radius. Check seams by comparing separately rendered tiles with a single render of the same area, including a roof crossing an edge and a shadow cast from outside the tile.

Global illumination is out of scope. The Style Spec defines `fill-extrusion-color` as a map color and supplies no physical material parameters for light bouncing between surfaces. Inferring those properties could introduce color shifts the style author did not choose. Reflected light would also make it harder to bound the neighboring data each tile needs.

#### Roof coverage and cost

A local CPU prototype reused the triangle scanlines to fill the height buffer. For layers with only flat roofs, it stored a roof ID per pixel, omitted the normal buffer and precomputed each roof's colors in full sun and full shade. The sweep skipped shadow coverage calculations once the incoming shadow fell below ground level.

For smoother silhouettes, the prototype combined 3×3 coverage masks across triangles and adjacent roofs with a bitwise OR before applying opacity. This avoids cracks along shared edges and double blending on internal diagonals. Each mask costs two bytes per padded pixel. The sweep still uses one height per pixel, sampled at the center. The mask smooths the outer silhouette but leaves steps between adjacent roofs of different heights unchanged. Check a translucent roof split into triangles and a narrow roof that covers only off-center samples.

On Apple Silicon, the scanline and lighting changes reduced render time by 8.7–16.0% across seven cases and preserved the PNG bytes in all five scenes. With silhouette antialiasing enabled, times ranged from 0.5% faster to 4.2% slower than the original prototype. These are median paired changes over 24 runs per case. Execution order alternated and timings excluded PNG encoding. On a 768×768 tile with 1,514 buildings, median redraw time went from 17.70 ms to 14.97 ms, or 18.53 ms with antialiasing. Wasm performance and peak memory remain unmeasured.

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

## Candidate: a GPU backend on WebGPU

The browser part exists as a [prototype](../../examples/webgpu-prototype/README.md) with its own measurements and limits. Its frame format is private, and a public backend is still undecided. A [native replay](../measurements/wgpu-replay/README.md) draws solid fills and lines on Metal, including incremental paint changes and an update without presentation. Changes to geometry and other layer types still need verification. The proposal is to target WebGPU first and reach Metal through it. A backend written directly against Metal would serve only Apple platforms.

- **In browsers**, WebGPU already runs on Metal on Apple platforms.
- **In native apps**, [`wgpu`](https://github.com/gfx-rs/wgpu) offers an API based on WebGPU on Metal, Vulkan and D3D12, and accepts the same WGSL shaders. The Swift package could draw to a `CAMetalLayer` through it.

| Part | Role |
| --- | --- |
| Core | Prepare tiles, place labels and build meshes. Emit buffers and an ordered list of draw commands. No dependency on a GPU API. |
| Shaders | One WGSL source shared by every host. |
| Browser host | Execute the commands from TypeScript with `navigator.gpu`. |
| Native host | Execute the same commands with `wgpu` in a separate crate. |

Using `wgpu` in the browser too would leave one executor to maintain. It would also bring in wasm-bindgen, which the [Wasm crate](../../crates/wasm) avoids, and enlarge the module. The cost of the split is a command format that Rust and TypeScript must keep in step. Keep it private until both executors can replay the same scene, as with the [display list](#optional-display-list).

The TypeScript executor is not expected to be slower. Wasm cannot call WebGPU directly, so `wgpu` also goes through JavaScript, once for each call. A command list crosses the boundary a few times per frame. `queue.writeBuffer` can read vertices from a view of Wasm memory, so the list adds no copy. Measure this before relying on it.

A Metal executor can be added later for the same commands. Reasons to do so would be the size of `wgpu` in an app, a measured overhead, or close integration with existing Metal drawing.

### Limits

- The gain is in interactive maps. A still image must be read back from the GPU, so the CPU renderer may stay faster for small ones.
- Tile preparation and label placement stay on the CPU and do not get faster.
- GPU output differs between devices and from the CPU renderer. Judge it by the render-test tolerances. Hashes and snapshots stay specific to the CPU renderer.
- The CPU renderer remains the default. Many serverless hosts have no GPU.

### Editing speed

Pursue fast editing on this backend. Retained buffers let an edit upload only what changed, and a [prototype without tiles](../measurements/untiled-batches.md) prepared an edit of one polygon among 100,000 in 0.02 ms. The CPU renderer has to draw and pick an edit correctly. Work on still images also makes it faster in motion, which is welcome but not a goal of its own.

### First prototype

Draw solid fills and plain lines in a flat view with WebGPU in the browser. Use the [fill experiment](#follow-up-experiment-on-fills-without-a-framebuffer) to decide where core hands over geometry. The first Metal replay uses the same buffers, commands and WGSL through `wgpu`. Paint edits reuse the mesh even after a skipped presentation. Next verify changes to geometry and clipping across tiles.

1. Keep unchanged vertex buffers on the GPU. A pan or zoom that needs no new tiles or layout should upload only the camera and other small uniforms.
2. Compare with the CPU renderer on the same recorded pan and zoom. Report main-thread time for the Wasm core, command execution and uploads separately, along with GPU time and peak memory.
3. Compare the images with the render-test references for the supported layers.
4. Record the size added to the Wasm module, the JavaScript bundle and a native app.

Continue to circles and symbols only if the pan and zoom results justify a second backend. The questions in the next section need answers before this becomes a session API.

## Open questions for GPU / surface sessions

Separating display presentation from CPU RGBA readback (`DisplaySession` / `DisplayFrame`) leaves three backend-specific questions open before implementing a GPU or surface backend:

- **Releasing skipped frames**: when a rendered GPU frame is overtaken before `presentFrame()` (or never presented), relying on garbage collection can hold swapchain textures or command resources too long. Decide whether `DisplayFrame` needs an explicit `dispose()` / release hook or automatic retirement once a newer frame is rendered/presented.
- **Supplying the rendering target**: decide how a host passes and resizes a surface or canvas (e.g. WebGPU `GPUCanvasContext`, native window handle, or offscreen texture) without leaking platform surface types into core or breaking headless sessions.
- **Incremental and dirty-region updates on GPU surfaces**: decide how partial invalidation interacts with GPU presentation (whether cached GPU vertex/tile buffers redraw the viewport cheaply on every frame, or whether swapchain preservation / scissor-rect updates are needed for large scenes).

## Checks before adoption

- Test cursor anchoring at nonzero bearing and after resizing the map pane.
- Compare incremental terminal updates with a full redraw, especially when a wide label disappears or is replaced by a narrow one.
- Measure frame time, peak memory and bytes written during pan and zoom.
- Compare CPU render-test verdicts, image hashes and WASM benchmarks before and after extracting any shared drawing code.
