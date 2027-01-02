# WebGPU rendering prototype

A bounded experiment that draws the layers of a style with WebGPU and carries an edit through upload, presentation and picking. Its purpose is to find where the renderer's data does not suit a second consumer. The frame format is private. The executor is part of `@ml2d/render`, where [`createBrowserMap`](../../README.md#draw-with-webgpu) uses it for flat maps.

## Compare with the CPU renderer

Run `pnpm demo` from the repository root and choose **WebGPU · preview** in either pane. Choose **CPU · frames** in the other pane to compare the same style and camera. The URL remembers the choice with `a=webgpu` or `b=webgpu`. The demo builds a separate Wasm module for WebGPU and downloads it only when selected. Each rendering worker draws into an offscreen canvas. Frame times include command submission and omit the wait for GPU completion.

The preview keeps WebGPU active when you switch between Web Mercator, globe and PROJJSON views. An unavailable GPU or a failed initialization falls back to CPU frames. Hover over the skipped layer count to see which layers the prototype omitted and why.

Each WebGPU pane lets Wasm memory grow on demand up to 512 MiB. A dense building layer can exceed the CPU default of 128 MiB while preparing a new set of vertices during a zoom. GPU buffers and JavaScript allocations are additional.

After `pnpm build:wasm` and `pnpm --filter demo-browser build`, run `pnpm --filter demo-browser test:gpu` for the offline comparison in Chrome.

## Standalone prototype

```sh
pnpm install
pnpm --filter demo-webgpu-prototype build:wasm
pnpm --filter demo-webgpu-prototype dev    # drag a corner of the blue parcel
pnpm --filter demo-webgpu-prototype test   # needs Chrome with WebGPU
```

The tests named `stages of a change` report times and check only that the changes run, with few features and repeats. Run `MEASURE=1 node --test --test-name-pattern='stages of a change' tests/drag.test.ts` in this directory to measure among up to 100,000 features.

### GL JS render tests

With the repository fixtures, run the upstream render tests on WebGPU from this directory:

```sh
cargo build --release -p ml2d-cli --features gpu
node tests/render-tests.ts            # or a part of the test IDs as a filter
```

The command line renderer applies the style and the operations of each test and writes its frame. Chrome draws the frames, and the command line renderer compares the pictures with the references and limits of `pnpm test:render`. The report is in `target/test-report/render-webgpu/`. `crates/cli/tests/known-failures-webgpu.json` lists the tests that fail only on WebGPU, with a reason and a [kind](https://github.com/MIERUNE/ml2drender/blob/main/docs/measurements/render-quality.md). Other failures make the command fail. Results depend on the GPU, and the list is for Apple GPUs.

### Berlin building pan benchmark

With the repository fixtures and prototype Wasm built, run `node bench-berlin.mjs` from this directory. It uses local Chrome, or the executable specified by `CHROME`. Four Berlin streets tiles supply the building footprints. Heights are synthesized from OSM IDs as in `scripts/bench.ts`. The view is 1024 × 1024 at zoom 15 with zero pitch.

Each backend has a separate Wasm instance. After an initial frame and five warmup steps, the benchmark measures 31 eastward pans of two pixels each. It excludes view updates and tile loading. CPU time includes the RGBA copy. WebGPU time includes frame preparation, submission and waiting for the queue to finish, without a readback. The table also reports initial and first-pan payload bytes separately, then the count of measured frames with uploads and the largest payload among those frames. These bytes exclude headers and per-frame uniforms. A pan crossing a tile boundary can rebuild a mesh even when subsequent steps reuse it.

`loadCore(url, memoryLimit)` lets Wasm memory grow up to 512 MiB by default. Pass a limit in bytes to override it. GPU buffers and JavaScript allocations have separate budgets.

## Untiled features in a projected view

The prototype can draw fill and line layers directly from projected coordinates. Start with an empty GeoJSON source, set the projected view with the same PROJJSON, and pass an array or synchronous iterable of features with unique string or safe integer IDs. Coordinates are east and north in the units of the CRS. Each successful call returns the revision for the next edit.

```ts
let base = core.batch({ source: 'parcels', crs: JSON.stringify(crs), features });
executor.presentFrom(core);
base = core.batch({ source: 'parcels', base, upsert: [changedParcel], remove: [7] });
executor.presentFrom(core);
```

For large snapshots, supply a generator to avoid holding all the input objects in JavaScript. The bridge sends 256 features per page and commits once. If the iterator throws or a page is invalid, the previous revision stays active. While replacing a live batch the renderer holds both sets of rows until commit.

`presentFrom(core)` drains queued writes, uploads from Wasm synchronously and presents the frame. The payload is valid only during the upload callback. For deferred presentation, `executor.prepare(core.gpuFrame())` keeps an independent copy until `executor.present()`.

A replacement retains the drawing order of an existing ID. An insertion goes at the end. IDs share feature-state keys, so 7 and "7" refer to one feature. A stale revision or duplicate ID rejects the whole edit. Resend the current snapshot to recover. This path feeds WebGPU frames only. CPU rendering still reads the ordinary source, so the prototype does not switch to batches automatically in a browser map.

Run `pnpm --filter demo-webgpu-prototype test:batch` after building the WebGPU Wasm. The [measurements](../../docs/measurements/untiled-batches.md) compare the payloads of a batch and ordinary projected tiles.

## Buildings and terrain

With the dev server running, open [the terrain and buildings demo](buildings.html) at `/buildings.html`. Compare roof profiles at a fixed camera angle, change the ridge direction and rise, or adjust shadows and ambient occlusion (AO). The orange tower keeps a flat roof so you can compare rounded corners with the surrounding pitched roofs. Change bearing while tilted and point at a building, blue transit stop, road, river or parcel to identify it. The orange tower and the other blocks belong to separate layers. The scene uses synthetic GeoJSON and four synthetic elevation tiles.

The prototype evaluates height, base, wall and roof colors, opacity, translation and vertical gradient. Interactive frames use perspective with a single meter scale at the view center. Tile output uses an orthographic view so each tile does not introduce its own perspective.

The core clips vertical walls to the tile and sends one 48-byte instance per wall segment or roof triangle. The vertex shader expands each wall into two triangles in draw order. For a roof triangle the second triangle is degenerate. Picking uses the same triangles. The viewport shader evaluates lighting, the vertical gradient and wall AO from the base colors, roof normals and wall heights.

### Experimental extrusion styles

Set `fill-extrusion-roof-shape` in layout to `flat`, `skillion`, `gabled`, `hipped`, `half_hipped`, `pyramidal`, `mansard`, `gambrel`, `saltbox`, `round` or `dome`. The demo uses a feature property for mixed roofs. Layout also sets `fill-extrusion-roof-direction` in degrees clockwise from north and `fill-extrusion-rounded-corner-distance` in meters for flat roofs. With no explicit direction the longest outer edge determines the ridge orientation.

Paint sets `fill-extrusion-roof-color` and `fill-extrusion-roof-height`. The rise comes out of the total height and cannot extend below the base. An omitted rise defaults to 35% of the shorter projected footprint span along the roof axes. A `null` rise or direction uses the same default as an omitted property. A zero rise produces a flat top. The mesh splits footprint triangles at changes of slope and uses the same profile along walls, including courtyard edges. For `round` and `dome` the core computes vertex normals from the slope of the roof in meters. The GPU interpolates the packed normals and normalizes them before shading. This smooths lighting without changing the silhouette, shadow geometry or picking. Pitched roofs with creases retain a constant normal per face. Domes and pyramids follow the radial distance from the centroid to each edge when every edge faces outward from the centroid. Other footprints use oriented bounds. Clipping can change the ridge or the eaves.

Open **Building light and AO radii** in the demo to change the sun position, colors, intensity and contact distances. The root `light` controls direction, direct and ambient color and intensity, and `shadow-intensity`. The prototype applies the same luminance adjustment, ambient defaults and color lift as the CPU renderer. Shadow strength is zero by default. The renderer projects roof and wall triangles onto the map at the building's base elevation, then drapes the result on the terrain. On a flat map a second mask records the highest caster along each light ray, so a taller building can shade a lower roof. The mask uses two bytes per device pixel and is allocated only while shadows are active. It covers the map that is in view, in the distance of a tilted map too, and treats nonzero caster opacity as solid. Prelit orthographic tiles darken the whole roof color. Perspective views attenuate only direct light. With a terrain grid, shadows fall on the ground only because the buildings have different foundation elevations.

Set `fill-extrusion-ambient-occlusion-wall-intensity` and `-wall-radius` to darken the ambient contribution near the foot of a wall. The corresponding `-ground-intensity` and `-ground-radius` add a contact band around grounded footprints. Both radii are in meters. This local approximation ignores nearby occluders. A shared R8 mask takes the maximum of ground AO and cast shadows so overlapping triangles never darken the same pixel twice. It costs one byte per device pixel when active, plus one more while caching the unchanged part of a mask. Neither effect adds a query target.

### Software perspective

The experimental Rust features `perspective` and `gpu-prototype` include the software camera. Call `prepare_perspective_at_pitch(pitch)` on a viewport, then poll `needs()` and supply resources until settled. For terrain in Mercator and on the globe, call `settle_gpu_ground()` before each poll so the cover can follow the elevations. Draw with `render_at_pitch(pitch)` or `render_at_pitch_ms`. The prototype's Wasm wrapper exposes `core.renderPerspective()` and uses this path in `render()` and `renderAt()` for terrain, elevated lines, and visible buildings on the globe or in tilted PROJJSON views. The regular 2D build is unchanged.

| Viewport at 0–60° pitch | Software | WebGPU |
| --- | --- | --- |
| Mercator | Terrain, buildings and elevated lines | Terrain, buildings and elevated lines |
| Explicit PROJJSON | Terrain, buildings and elevated lines | Terrain, buildings and elevated lines |
| Globe and transition | Terrain, buildings and elevated lines | Terrain, buildings and elevated lines |

In all three views, both backends place viewport-aligned text and icons at the height of their anchors. Map-aligned text and icons follow the ground. Circles do the same by their `circle-pitch-alignment`. Hills hide the upright ones behind them, and point queries use the same test. The software renderer shares placement across the two passes and draws upright labels and circles straight into the output, below or above buildings by the order of the layers. Fills and lines above such a layer still end up below it, since they are part of the ground picture. In a PROJJSON view, where the projected ground can fold over itself, the test reads a depth map of at most 512 × 512 samples, so a hill's edge hides marks less precisely.

In Mercator, the software renderer draws the ground picture with the tilted camera, and with as many more pixels on each side as the relief needs. It first finds the nearest ground at each output pixel and then reads the picture once, so the map reaches as far as the terrain.

Globe lines with GeoJSON `heightMode` set to `absolute` or `ground` follow the camera through the transition. Heights are in meters above sea level or above the sampled terrain, respectively. The core subdivides each line to follow the globe and clips it at the horizon. Both backends limit the packed vertices of elevated globe lines to 8 MiB per frame.

The software globe uses one tilted map at output resolution. The rasterizer streams triangles from a row of grid nodes and depth-tests them against the nearer hills. Feature queries intersect the retained height grids. The original map remains visible where the ground picture runs out, including at the horizon. Steep slopes and silhouettes can differ from the WebGPU result.

The software globe projects roofs and walls with the WebGPU globe camera. It streams each triangle directly into the rasterizer and uses the same horizon clipping for drawing and picking. A building on terrain takes its foundation height from the grid. Both backends interpolate normals before lighting curved roofs. Globe buildings have no shadows or ambient occlusion on the ground. [Patterns](#patterns-of-buildings) have the same places and light as with WebGPU.

With `projection.type` set to `globe`, the camera transitions to Mercator between zooms 11 and 12. Buildings with `minzoom: 14` therefore use the Mercator path. Use `vertical-perspective` to keep the spherical camera at street level.

Additional full-frame software buffers and the projected marker depth map share a 32 MiB budget. Depth and output color use eight bytes per device pixel. On the globe, the translucent building surface reuses the ground picture after the terrain pass. Other views reserve another five bytes for raised geometry. When queries are enabled, the software globe limits the allocated building triangle buffer capacity to 8 MiB across all tiles and layers per frame. A separate 9 MiB limit applies when software point queries need projected terrain triangles. A frame exceeding a budget returns an error. These budgets exclude the input map, resources, other geometry and caches.

### Terrain of a style

A style's `terrain` lifts the ground by the elevations of its `raster-dem` source, times `exaggeration`. The core lists the tiles that it needs with the others, and `hillshade` and `color-relief` layers of the same source share them. WebGPU and the experimental software perspective renderer both request these tiles. As in GL JS, terrain alone has no shading. Ground without paint has the color of the background. A grid from `core.setTerrain`, described below, replaces that of the style.

The core reads the elevations at fixed points of the world, one for every 8 pixels at a whole zoom, whatever the size and the greatest zoom of the tiles. Where a tile does not exist, its nearest ancestor fills in, and where none does, the ground continues level from the nearest point. The grid reaches at least 8 cells beyond the view and stays until the view leaves it or the zoom rounds to another number. A turn, a tilt or a pan within it sends nothing once its tiles are there, and a new tile sends the points that it changes. A pixel shows the same as with a grid of the true heights, apart from a few along silhouettes. `node --test --test-name-pattern='terrain of a style' tests/drag.test.ts` compares the two, with their hits at 4,096 places.

A [globe shows it too](#terrain-on-a-globe). A `terrain` without exaggeration is level and shows as [a tilted flat map](#tilted-flat-map) does.

A tilted view of terrain shows the ground up to its far edge. The core finds the part of the map that the camera shows, for the lowest and the highest ground of the last grid, and asks for the tiles there and no others, [coarser ones for the distance](#tilted-flat-map). Heights count in steps up to half of the camera's height, so ground that lies lower yet can still end before the edge of the view. Beyond the view from above, a second grid with half as many points in each direction carries the ground, or a quarter if the view is large. The edge of the finer grid lies on the coarser one, so there is no gap between them. In a Mercator viewport a host grid bounds the ground.

The layers on the ground are painted into up to three pictures as large as the view: what is close in full size, and larger parts of the map in smaller sizes. Each has smaller copies, which keep distant ground calm. The terrain reads the finest picture that has the point. A line that is thinner than a pixel of its picture is fainter instead. `node --test --test-name-pattern='far edge' tests/drag.test.ts` compares terrain without height with a map without terrain at pitches up to 60 degrees, and checks that the first hit of each point has the color that shows, with and without hills.

### Camera and elevation input

Set `View.pitch` in degrees from 0 (straight down) to 85, or to 60 with terrain, elevated lines or an explicit PROJJSON. Set `View.bearing` in degrees clockwise from north. The camera targets the sampled ground elevation at the viewport center. A map-anchored light turns with the map. A viewport-anchored light keeps its screen azimuth. The prototype clips triangles at the near plane before perspective division. The tiles are those of the ground in view, so a building beyond its far edge is missing even if its roof would show.

```ts
core.setTerrain({
  bounds: [west, south, east, north],
  columns: 129, rows: 129,
  elevations, // Float32Array of 129 × 129 meters, northern row first
});
core.setView({ ...view, bearing: 30, pitch: 45 });
```

The host provides one decoded grid at a time. Bounds in degrees locate the outer sample centers. Samples are regularly spaced in Web Mercator. Each dimension accepts 2 to 257 samples. Call `core.setTerrain()` to remove the grid. On planar maps the surface ends at the grid boundary. On a globe the renderer resamples these heights on the same bounded grids as style terrain, with the nearest edge height outside the supplied bounds. The host owns tile selection, fetching and decoding.

The executor keeps one indexed height grid on the GPU. Each sample holds two height differences, elevation and packed column and row numbers in 16 bytes. Each cell uses six indices along the NW–SE diagonal. Grids with up to 65,535 samples use 16-bit indices and larger grids use 32-bit indices. A 129 × 129 grid takes 462,864 bytes on first upload. A replacement of the same dimensions reuses the indices. For small edits the core writes the changed rectangle and adjacent samples along each axis for the normals. It writes whole rows when the update covers the full width. When more than eight rows differ, as after a pan over the terrain of a style, it compares all vertices and writes the runs that differ. On a 129 × 129 grid, changing one interior sample writes five vertices (80 bytes) in three calls. Changing every row writes 266,256 bytes. Camera motion updates grid uniforms and the list of visible index ranges. The executor releases both buffers when a frame removes the grid, changes dimensions or falls back to CPU projection.

The core groups indices into blocks of up to 8 × 8 cells. Each block includes its shared border samples in the elevation bounds. A camera change tests the eight corners of each bounding box against the near plane and four sides of the view before perspective division. A block is discarded only when all corners are outside the same plane. Consecutive visible ranges share a draw call. The indexed terrain is opaque even under translucent roads, so one pass writes depth and color. A transparent plane under a pitched view without elevations still uses a depth prepass.

The core calculates the grid origin relative to the camera in double precision. The vertex shader applies the two rotated sample steps, elevation and pitch, then the GPU clips the triangles. Extreme views use the previous CPU projection path to limit loss of precision, including when the origin, grid span or elevation exceeds 65,536 device pixels.

For decoded XYZ tiles, [terrainFromTiles](src/terrain.ts) samples a rectangle into a single grid. The demo uses a 2 × 2 cover with 64 cells per tile along each axis, producing 129 × 129 shared vertices. Tile elevations are square north-first Float32 arrays of meters at pixel centers without padding. The last argument controls output resolution, bounded by 256 cells across either axis.

```ts
import { terrainFromTiles } from './src/terrain.ts';

const cover = { z: 16, x: 32783, y: 32767, across: 2, down: 2 };
core.setTerrain(terrainFromTiles(cover, decodedTiles, 64));
```

Each requested tile uses its closest available ancestor if missing. Adjacent tiles contribute equally to a shared border vertex, including four-way junctions. Passing a finer tile and rebuilding the grid replaces its parent samples. A missing region without an ancestor throws before the renderer is updated. The helper accepts one rectangular cover within the world and one output spacing. It does not wrap across the antimeridian, select a zoom automatically or filter out high frequencies when reducing resolution.

The two triangles in each cell and the elevation sampler share the same diagonal. Building heights use the highest sampled footprint vertex as their reference. Grounded walls reach the lowest sampled vertex. Long edges over valleys and footprints clipped differently in neighboring tiles can still leave gaps or steps.

### Ground fills and roads

For scenes with a height grid, use ground layers (`background`, `fill`, `line`, `raster`, `hillshade`, `color-relief` and `heatmap`) first, then `fill-extrusion` layers. Check `executor.skipped` for unsupported combinations after presentation.

Labels, icons and circles stand on the terrain and face the viewer, unless `text-pitch-alignment`, `icon-pitch-alignment` or `circle-pitch-alignment` is `map`. They are as large as the distance to their point makes them, as on [a tilted flat map](#tilted-flat-map), and draw in the order of the style, also over buildings. What lies on the ground stays below them all, wherever its layer is, and hits list it last. A mark hides as a whole when the ground covers the place 3 CSS pixels above its point. A hidden label leaves its room to others and fades like any label that finds no place, and hits leave hidden marks out. Buildings hide marks [only if asked](#labels-and-circles-behind-buildings), which is the same without terrain.

Circles stay in tile units, so a camera that moves within the same tiles and grid sends none of them. The vertex shader reads the height of their point from the grids, and compares it with a copy of the depth of the terrain. Circles with a `circle-sort-key` that mix several tiles are placed on the CPU, like labels, which cast a ray against the grid. Close to the edge of a hill the two can disagree about a circle. `node --test --test-name-pattern='stand on terrain' tests/drag.test.ts` compares both, and level terrain with none.

Marks whose alignment is `map` are painted into the picture of the ground instead and keep their order there. They follow slopes and can be hidden in part. A map whose only layers on the ground are upright marks needs no such picture. All marks still lie on the ground where the grid is too large on the screen for the shader, such as a grid of the host at a high zoom.

The executor draws fills, outlines, road casings and dashes into a transparent RGBA8 texture in style order. It costs four bytes per device pixel (4 MiB at 1024 × 1024). At the visible terrain depth the shader reverses perspective and camera rotation to find the point to sample. The texture covers only the flat viewport. Ground outside this rectangle keeps its terrain color. Extending coverage at high pitch will need more map data.

The executor reuses the pictures of the ground when only pitch or elevation changes and the same part of the map shows. Building edits reuse the ground map independently of shadows and ground AO. It compares ground draw descriptions, including tile transforms, clips and dash parameters. Mesh writes and buffer resizes invalidate it even in frames that never reach the screen. Resizing the viewport or leaving the draped view releases the pictures.

Point queries use the same inverse projection to search the existing flat index. A foreground ridge or building hides the ground behind it. Picking follows vector geometry, so a partially covered edge or a dash gap can differ from the sampled color. Box queries in a draped scene return an unsupported error.

### Ground lighting

Slope lighting is off by default. The buildings demo opts in at full strength. Use its Ground lighting slider to compare the same view with and without shading. After presenting a frame, the host can adjust lighting without asking the core for another frame.

```ts
executor.setGroundLighting(0.5); // 0 to 1
executor.redraw();
```

The core computes centered height differences in meters, with one-sided differences at the boundary. The vertex shader divides by the sample spacing in meters and evaluates a fixed northwestern light. Neighboring triangles share these values. The shader interpolates brightness with perspective correction and applies it once to the combined ground, including opaque roads and fills. Flat ground, buildings, alpha, depth and picking are unchanged.

This control belongs to the prototype executor. It does not parse an experimental style property or adjust lighting with pitch. For `hillshade` layers or imagery with relief already baked in, leave lighting at zero to avoid shading slopes twice.

### Antialiasing buildings and terrain

Use **3D antialiasing** in the buildings demo to switch between one sample (the default) and four samples per device pixel. **Pixel ratio** separately changes the size of the drawing buffer. The renderer can redraw a presented frame with another sample count without rebuilding geometry or hits.

```ts
executor.setSceneSamples(4); // 1 or 4
executor.redraw();
```

The terrain and building passes share multisampled depth, stencil and color. All visible extrusion layers participate in the depth prepass. The renderer resolves the color to the canvas after shading the visible surfaces. If a 2D layer precedes a group of buildings, it averages the four premultiplied samples of the group over the existing map instead. Ground fills, roads, the shadow mask and ordinary 2D frames keep their existing sampling. A partially covered pixel can include a building outside the geometric query point.

Switching back to one sample, resizing the view or presenting a 2D frame releases the previous multisampled textures on the next draw. At 1024 × 1024, four samples of RGBA8 alone cost 16 MiB in addition to the canvas. Multisampled depth and stencil also consume memory. Actual allocation depends on the GPU.

Run `node measure-terrain.mjs --samples` after building Wasm. One local Chrome run with the demo's mixed roofs, terrain, shadows and AO gave these median times from the input event through `GPUQueue.onSubmittedWorkDone()`. Redraw reuses the presented meshes. Pitch alternates between 42 and 43 degrees and includes preparing new geometry. Each configuration ran in forward and reverse order with five warm-ups and 20 timed updates per visit. The times include CPU work and waiting for the queue. They exclude display latency and initial pipeline compilation.

| Drawing buffer | Samples | Redraw | Pitch change |
| --- | ---: | ---: | ---: |
| 512 × 512 | 1 | 1.1 ms | 2.9 ms |
| 512 × 512 | 4 | 1.1 ms | 2.9 ms |
| 1024 × 1024 | 1 | 1.2 ms | 3.1 ms |
| 1024 × 1024 | 4 | 1.5 ms | 3.3 ms |

### Visibility and limits

WebGPU allocates depth storage for frames with terrain or buildings. The terrain pass leaves its color and depth in place. A shared depth prepass considers all extrusion layers before any building is painted. The nearest building surface blends once over the backdrop, even when translucent. Equal-depth ties favor the first drawn surface. Point queries use the presented frame’s camera and immutable height samples. The core intersects the pick ray with the grid one row at a time, testing the triangles of crossed cells for the nearest ground depth. It compares this depth to projected building triangles before applying layer filters. A frame with CPU-projected terrain keeps projected triangles for picking. Without a draped map, box queries report intersecting geometry including hidden surfaces.

For an explicit CRS, call `core.setProjectedView(projjson, bbox, view)` before supplying tiles. The bbox describes the untilted frame in CRS units. The prototype rotates it by `view.bearing` and then applies `view.pitch` from 0 to 60 degrees about the output center. Zoom stays tied to the original bbox. The browser comparison uses level views. Strokes retain their screen-space width. On a level view inside the projection, the outlines of the tiles tell the GPU which tile owns each pixel. Elsewhere, for example with pitch or terrain, Rust sends a number for every pixel. On such a view, solid and dashed lines and fills also keep their vertices in units of their tile, and the shader applies a quadratic for each tile that Rust has checked against the projection. Without a tilt, buildings do the same. A pan or a turn then sends no vertices, and a zoom sends only the distances along dashes. Vertices stay output pixels for patterns, gradients and translated layers, for lines in a CRS that is not conformal, for buildings of a tilted view, and where no quadratic fits. Projected tiles require zero pitch and flat 2D content. Margins remain unsupported.

Projected viewports accept GeoJSON lines with `heightMode` set to `absolute` or `ground`, `fill-extrusion` layers, and either a host elevation grid or style terrain from a `raster-dem` source. Heights are in meters, using the local scale at the center of the bbox. The center must have a valid inverse projection. Rust projects the surfaces for each camera and WebGPU tests their depth. Use point queries for a map draped over terrain.

For upright marks in an explicit CRS, Rust projects the anchor at its sampled elevation before applying pitch. Both backends test visibility against a depth map of the terrain with at most 512 samples on the longer side (up to 1 MiB per map). At high output resolutions, a thin ridge can fall between samples. The software renderer streams triangles into the depth map. WebGPU reuses the triangles prepared for upload. Projected circles are sent in screen pixels.

The ground picture covers the tilted plane. Steep slopes can expose untextured ground at the edges. When only some vertices of a building or terrain triangle project into the chosen CRS, the renderer clips the edges and interpolates height and shading at the boundary. The cut is a straight chord. A triangle with all three vertices outside the domain can still be missed. Projected extrusion layers with patterns, cast shadows or ground ambient occlusion are reported in `skipped`. Wall shading and vertical gradients are evaluated per vertex.

A host-supplied terrain grid uses longitude and latitude bounds for every projection. The same Wasm instance can also render orthographic extrusions on the CPU on flat Mercator maps and tiles. Heights and bases below zero clamp to ground level. A Mercator viewport stores building vertices and ground effects in units of their tile, with heights in meters. The shader moves, scales and rotates both, casts the shadows and applies perspective to buildings. No vertex depends on the camera, so a pan, a zoom, a tilt or a turn reuses the buffers. Viewport-anchored light changes the lighting uniforms on a turn. Orthographic tile output still uses CPU-projected roofs.

In a Mercator viewport, each visible building layer retains one mesh per tile. A pan uploads newly visible tiles and [reuses evaluated styles](../../docs/measurements/building-styles.md) when the tile revision, camera scale, bearing and tracked state are unchanged. Zooming can change the source tiles or the evaluated paint. With the same zoom and feature-only inputs, a local GeoJSON edit uses the bucket change log to evaluate only the affected groups. Changes to feature state or global state and active paint transitions can require a full evaluation. Rounded and plain footprints track edits independently.

A batch that edits only roof directions can keep an exclusive footprint bucket. Splitting a shared layout still gives the new group a separate bucket. For a tile with only flat roofs, changing roof direction or rise leaves the building mesh intact. If a later edit adds a sloped roof, it uses the current direction and rise. Uncut flat roofs in a viewport share one elevation and color across all triangles.

The renderer keeps a reference to the last rendered grid while a replacement is waiting. With unchanged grid bounds and dimensions it skips footprints outside the changed samples and their adjacent cells. It clamps lookups to the grid edges, including for footprints beyond the grid. For the remaining footprints it compares the old and new minimum and maximum elevations, using the rounded vertices for flat roofs with rounded corners. With unchanged building inputs it patches up to 32 affected groups per tile when at most half of the groups intersecting the tile move. Larger changes rebuild the tile to batch the uploads. Changes in the number of face, shadow or contact rows can also require a rebuild.

Each building has a range for its faces, one for its shadows and one for its ground AO. A buffered copy can have zero rows. If every range keeps its length, the renderer replaces only those ranges and reuses the style and pick arrays. A change of topology can repack the tile. More than 768 replacements in one buffer cause the renderer to fold them into a new contiguous buffer.

Each frame keeps its own camera and shares the tile’s immutable vertex buffers, feature records and [hierarchy of building bounds](../../docs/measurements/building-styles.md#reusing-the-building-index-across-frames). Each tile can hold up to 256 replacements before rebuilding the index. A query projects the boxes it visits, checks replacements separately and clips only candidate triangles. Original draw order breaks depth ties and determines box query order. Offscreen triangles can remain in memory until the last frame using them is released.

Sloped roofs convert meters to units of the tile at the latitude of the tile's middle, so that they do not depend on the view either. Shadows and ground AO use the scale at the center of the view, like heights. Orthographic tiles are projected on the CPU for each frame.

Each layer contributes its own shadows and ground AO to a single mask. Taking the maximum across layers avoids darkening overlaps twice. While the effects remain enabled, shadow intensity, ground AO intensity and ground AO radius are uniforms. Turning them off can remove geometry. In a Mercator viewport the fragment shader evaluates wall AO from the height above the foot of each wall. Its intensity and radius are uniforms per draw. Setting either to zero disables wall AO. Changing either value, including turning the effect on or off, reuses the same mesh. Lighting and the vertical gradient are also evaluated in the shader.

The executor reuses the mask when all transformations, effect parameters and mesh data are unchanged. For a partial change, it caches the maximum of the unchanged tile draws. Shadows and ground AO have separate ranges, so a height edit can keep the contact bands of the same tile. Each subsequent edit of the same ranges restores the cached R8 texture and draws only the changed contributions. This clears old shadows when a tower shrinks. Taking the maximum before filtering preserves the draped result at edges. Even a frame that never reaches the screen invalidates the ranges it writes.

Run `node --test --test-name-pattern='scattered wall colors|wall AO survives|height edits restore|panning flat buildings|terrain block|terrain reuses|a turn with pitch|4x MSAA|two layers share|roof styles|extrusions|building demo|foreground ridge|draped roads|ground lighting' tests/drag.test.ts` after building Wasm. The Chrome tests check all eleven profiles, edits to roof direction, rounded corners, AO and shadow state. They probe colors and IDs for overlapping translucent buildings in separate layers, changes to height and base, terrain occlusion, a courtyard, a tile seam and a hidden layer. The drape test also checks a paint edit in a skipped frame and a device pixel ratio change. [Core tests](../../crates/core/src/gpu/tests.rs) also put buildings between a fill, a line and circles that send only what changed, and compare vertices, colors, point hits and box hits with a new renderer after 100 random steps, half of which leave hits for later.

### Cost of camera and scene changes

Run `node measure-terrain.mjs` in this directory after building Wasm. The script opens the demo in Chrome and changes one slider per animation frame. It measures the synchronous input handler through command submission and counts calls and bytes passed to `GPUQueue.writeBuffer`, including uniforms. Pass `--queue` to record a second time through `GPUQueue.onSubmittedWorkDone()`. Both timings exclude presentation.

#### Passing frames to JavaScript in pieces

Since #791, the Wasm GPU exports return a list of little-endian `(address, byte length)` pairs of unsigned 32-bit integers. The frame owns the pieces until `clear_out` or the next output. Terrain vertex ranges and 32-bit grid indices keep their original allocations, as do building surfaces. JavaScript copies the pieces in order into one array before releasing them. The executor sees the same header and payload. This saves a contiguous copy inside Wasm, where linear memory can only grow. The JavaScript array and GPU buffers have separate costs.

Build Wasm in both checkouts. From this prototype directory, set `base` to the previous checkout's `examples/webgpu-prototype` directory. Run `node measure-building-edits.mjs --frames "$base" .` to compare with `6f922d78`. Each directory supplies its own Wasm and reader. A direct `.wasm` path uses the current reader and requires a matching Wasm output format.

The script checks byte equality on the first frame and after editing one building's height. Each run uses a fresh Wasm instance. Timing starts after loading the style and ends when JavaScript has the frame. Memory is the size of Wasm linear memory immediately afterwards. The script alternates build order and takes the median of six runs after two warm-ups. Omit `--frames` to measure repeated height edits including frame preparation in 20 batches of 50 after four warm-up batches.

| Buildings | Wasm MiB before | Wasm MiB after | First frame bytes | Edited frame bytes |
| ---: | ---: | ---: | ---: | ---: |
| 1,024 | 6.69 | 5.75 | 957,916 | 4,184 |
| 4,096 | 21.81 | 18.19 | 3,746,288 | 4,188 |
| 10,000 | 55.31 | 46.63 | 9,076,604 | 4,192 |

Elapsed times fluctuated under load. Adding `--cpu` to both commands measures Node main-thread CPU time with `process.threadCpuUsage()`. These are ranges of two medians on Node 26.13, rerunning with the arguments reversed. The 10,000-building first frame changed direction between runs. Repeated height edits took more CPU in both runs at all three sizes.

| Buildings | First frame ms before | First frame ms after | µs/edit before | µs/edit after |
| ---: | ---: | ---: | ---: | ---: |
| 1,024 | 4.74–5.30 | 4.60–4.86 | 105.1–106.6 | 137.8–138.5 |
| 4,096 | 34.05–36.82 | 32.66–32.77 | 94.4–99.8 | 102.0–115.5 |
| 10,000 | 47.27–67.80 | 60.38–60.72 | 100.5–116.2 | 101.6–130.1 |

Run `node compare-terrain.mjs "$base"` for camera movement, then repeat separately with `--wall`, `--hill` and `--edits`. Run all four again with `--dense`. The comparison uses each version's own reader and executor. Across 140 frames at one and four samples, all 146,800,640 pixels and 143,360 ordered point queries matched. Building and effect upload sizes also matched in every frame.

In Chrome the older interactive path could borrow a contiguous frame synchronously. The new path assembles a JavaScript array even for immediate submission. Run `node measure-terrain.mjs --dense --queue` with and without `--local` in each checkout. The following ranges cover two medians in milliseconds, reversing checkout order for the second run. Each used 10 warm-ups and 31 updates at 1024 × 1024 with 1,024 buildings. All 13 inputs kept the same byte and write counts. Submission was slightly slower for terrain changes. Queue times varied under load, with the largest increase for ground AO radius.

| Edit | Bytes / writes | Submit before | Submit after | Through queue before | Through queue after |
| --- | ---: | ---: | ---: | ---: | ---: |
| One elevation | 14,288 / 8 | 0.9 | 1.0 | 3.3–3.4 | 3.4–3.5 |
| Whole landscape | 1,772,304 / 7 | 7.1 | 7.2–7.4 | 9.4–9.5 | 9.5–10.1 |
| Height | 12,096 / 3 | 0.8 | 0.8–0.9 | 3.4–3.8 | 3.2–3.7 |
| Wall AO | 8,448 / 1 | 0.8 | 0.8 | 2.4–3.5 | 3.2–3.7 |
| Ground AO radius | 8,448 / 1 | 0.8 | 0.8 | 3.1–4.9 | 6.0–6.4 |

#### Local elevation edits

At `cb247010`, editing one interior sample on the 129 × 129 grid sent three whole rows (6,192 bytes). Sending only the five affected vertices takes 80 bytes. Including building updates and uniforms, the 1,024-building demo went from 20,400 bytes in six writes to 14,288 bytes in eight writes.

In Chrome at 1024 × 1024, the median time to submit that edit fell from 1.0 to 0.8 ms. Queue completion went from 3.3 to 2.5–3.2 ms. A full landscape update still took 5.3 ms to submit. These are two runs in opposite orders with 10 warm-ups and 31 measured updates each, using `node measure-terrain.mjs --dense --queue` with and without `--local`.

Comparing with `cb247010` using `compare-terrain.mjs` in camera, `--wall`, `--hill` and `--edits` modes with and without `--dense` gave identical results across 140 frames, 146,800,640 pixels and 143,360 ordered point queries.

#### Tile edits with shader lighting

The comparison below uses `92fc96a0` (#783) as the baseline. Both builds shade buildings in the shader. Each used its own Wasm, executor and demo. Both ran this version of `node measure-terrain.mjs --dense --queue`, also with `--local` for one elevation sample. Times are the range of two Chrome medians in milliseconds for 1,024 buildings at 1024 × 1024. Each run used 10 warm-ups and 31 updates. The second pair ran in reverse order.

| Change | Submit at `92fc96a0` | Submit with tile edits | Queue done at `92fc96a0` | Queue done with tile edits |
| --- | ---: | ---: | ---: | ---: |
| One building’s height | 7.7 | 0.7 | 9.5–10.7 | 2.8–3.3 |
| One terrain sample | 6.3–6.5 | 1.0 | 10.1–10.4 | 3.4–4.0 |
| Hill height | 9.9–10.1 | 5.3 | 12.1–14.7 | 7.3–8.1 |
| Roof direction | 8.4–8.5 | 0.7 | 10.4–12.1 | 2.7–3.5 |
| Wall AO intensity | 2.6 | 0.7 | 4.4–7.0 | 2.7–3.5 |

A single terrain edit wrote 20,400 bytes in six writes, down from 280,464 in four. Hill height includes the demo’s elevation generation. Wall AO changed only uniforms in both builds. Both submitted a pitch change in 0.6 ms.

Against `92fc96a0`, the four `compare-terrain.mjs` runs described below matched all 86,016 ordered point queries. Of 88,080,384 pixels across 84 frames, one differed by one channel step at 4× MSAA in the dense scene. Repeating the dense camera sequence gave identical pixels. The earlier `193bc00c` build shaded buildings on the CPU. Its point queries also matched, but its colors differed.

#### Reusing footprints and foundations

Build Wasm at `193bc00c` and at `5f909ded`, keeping each checkout's executor. Copy the current `measure-terrain.mjs` into the older checkout for the local edit benchmark. Run `node measure-terrain.mjs --dense --queue` and repeat with `--local` for a single elevation sample. The local benchmark passes the entire 129 × 129 grid back to the core at pitch 42° and bearing 17°. The hill slider regenerates the whole landscape. Each cell gives the range of two Chrome medians in milliseconds at 1024 × 1024, running the builds in both orders with 10 warm-ups and 31 measured updates.

| Change | Submit at `5f909ded` | Submit after | Queue done at `5f909ded` | Queue done after |
| --- | ---: | ---: | ---: | ---: |
| One terrain sample | 9.9–10.2 | 1.0–1.1 | 12.2–12.5 | 3.5–4.0 |
| Hill height | 12.1–12.6 | 9.4–9.5 | 14.5–14.9 | 11.2–14.2 |
| Roof direction | 11.8–12.5 | 0.6–0.7 | 14.0–14.2 | 3.0 |
| Roof rise | 2.4–2.5 | 0.6 | 4.8–4.9 | 2.6–2.9 |

For one terrain sample the total transfer fell from 284,048 to 24,112 bytes. Patching individual buildings increased the number of buffer writes from 21 to 51. All 1,024 roofs in this scene are flat, so neither roof control changes their geometry. Omit `--dense` to test 25 mixed roofs. In that scene, direction changes took 2.6–2.7 ms through queue completion, down from 2.9 ms. Whole-landscape changes took 3.3 ms, previously 3.3–3.5 ms.

Run `node compare-terrain.mjs /path/to/previous/examples/webgpu-prototype` with and without `--edits`, then repeat both with `--dense`. The edit sequence includes roof direction, individual terrain samples and a combined edit. Both scenes at one and four samples matched across 84 frames, 88,080,384 pixels and 86,016 ordered point queries.

#### Changing terrain and wall AO across a district

In the 1,024-building scene, changing the hill height or building colors can change one word in each of thousands of vertex records. The renderer checks for more than 32 separate writes to a rebuilt surface buffer. When the pairs fit within the original upload size and WebGPU limits, one compute dispatch per buffer applies the changed words by index. The temporary GPU buffer costs eight bytes per changed word. Each frame submits its updates before the next frame can overwrite the vertices, including when presentation skips a frame. For denser edits the renderer can join runs across gaps of up to 1 KiB. This can increase bytes on individual updates.

The core writes clipped wall instances directly. Flat roofs ignore rise and direction during style evaluation. The demo also keeps 512 KiB of unit elevations to avoid recomputing the synthetic hills. It still scales each sample before rounding to Float32 and rebuilding the terrain grid.

The following measurements predate shader-side wall AO. Build each checkout's Wasm and keep its matching executor. Copy only this version of `measure-terrain.mjs` to the `086422d7` checkout to count writes. Run `node measure-terrain.mjs --dense --queue` in each directory, then repeat in reverse order. These Chrome results at 1024 × 1024 give the range of two medians, each over 31 updates after 10 warm-ups. Times include the input handler and queue completion. Hill height includes generating the demo elevations.

| Change | Queue done at `086422d7` (ms) | Queue done after (ms) | Writes before → after | Bytes before → after |
| --- | ---: | ---: | ---: | ---: |
| Hill height | 47.2–48.7 | 14.8–16.2 | 16,045 → 27 | 4,648,272 → 3,353,552 |
| Wall AO intensity | 37.2–39.8 | 10.5 | 14,349 → 21 | 273,760 → 133,512 |
| Roof rise on flat roofs | 16.6–16.7 | 4.9 | 1 → 1 | 8,448 → 8,448 |

In a separate `--dense --passes` run, the compute passes averaged 77.3 µs per hill update and 47.7 µs per wall AO update across 50 measured frames. Run `node compare-terrain.mjs /path/to/previous/examples/webgpu-prototype` with and without `--edits`, then repeat both with `--dense`. At `5f909ded`, the 60 frames across camera poses, terrain and wall edits at one and four samples matched on all 62,914,560 pixels and 61,440 ordered point queries.

#### Editing one building in a dense scene

Run `node measure-terrain.mjs --dense --queue` at `aa77e602` and with the tile and mask changes, then repeat in reverse order. Build each checkout's Wasm and use its own executor. The scene has 1,024 flat roofs at 1024 × 1024. Each cell shows the range of two Chrome medians in milliseconds, each over 31 updates after 10 warm-ups.

| Change | Submit at `aa77e602` | Submit with reuse | Queue done at `aa77e602` | Queue done with reuse |
| --- | ---: | ---: | ---: | ---: |
| One building's height | 15.1–15.6 | 0.7 | 18.5–19.5 | 2.8–3.1 |
| Pitch | 2.6 | 0.7–0.8 | 4.4–6.7 | 3.1 |
| Road width | 2.7–2.8 | 0.6 | 6.8–7.7 | 2.4–3.2 |

Both versions wrote 11,328 bytes per height edit. To isolate Wasm editing and frame preparation, run `node measure-building-edits.mjs path/to/base.wasm path/to/edited.wasm` with matching frame formats.

Run `node measure-terrain.mjs --dense --passes` on an adapter with `timestamp-query` to time the render passes separately. In a separate run, height edits averaged 22.3 µs for the changed mask contributions and 693.3 µs for terrain and buildings. Pitch, road width and terrain lighting changes skipped the mask pass. These are GPU means over 50 inputs after 10 warm-ups. They exclude the texture copy between passes, CPU work and queue waits.

#### Wall AO intensity

Build the prototype Wasm here and at `f10ccde1`. Run `node compare-terrain.mjs /path/to/previous/examples/webgpu-prototype` for six camera poses, then repeat with `--wall` for eight intensity settings and with `--hill` for six terrain updates. Add `--dense` to each command for 1,024 buildings or `--json` for machine-readable results. Each run tests both one and four samples.

In Chrome, the first frame at `92fc96a0` uploaded 73,824 bytes of building data for 25 buildings and 1,497,600 bytes for 1,024 buildings. All subsequent intensity edits, including disabling and re-enabling wall AO, uploaded zero building bytes. These counts exclude uniforms and ground effects. Compared with `f10ccde1`, the ordered IDs matched at all 81,920 probes across 80 frames. The shader evaluates lighting per fragment and walls no longer split at the AO radius. Of 83,886,080 pixels, 19,078,561 differed, 8,839 by more than eight levels in any channel, with a maximum difference of 165.

#### Wall instances

Build the prototype Wasm here and in a checkout of `2ced8b0c`. From this directory run `node compare-terrain.mjs /path/to/previous/examples/webgpu-prototype` with and without `--dense`. Each checkout uses its own executor. The first frame sent 106,848 bytes of building geometry for the 25 mixed roofs (previously 151,296) and 2,301,888 bytes for the 1,024 flat roofs (previously 3,859,968). These counts exclude ground effects and uniforms. Across both scenes, six camera poses and one and four samples, all 25,165,824 pixels and 24,576 ordered query results matched.

#### Reusing building surfaces

Open `buildings.html?dense` for 1,024 flat roofs in a 32 × 32 grid. The default scene has 25 buildings with mixed roofs. Both scenes include parcels, roads, transit stops and a 129 × 129 elevation grid. Use Chrome with WebGPU. To reproduce the comparison, create a separate checkout of `d11ad10d` and apply just the changes to `src/buildings.ts` and `measure-terrain.mjs` there. This gives both checkouts the same scene and timing code. Build the prototype Wasm in each checkout and keep its own executor.

Run `node measure-terrain.mjs --dense --queue` in each prototype directory, then repeat in reverse order. Omit `--dense` to measure the original scene. Each slider runs for 10 warm-ups and 31 timed updates in sequence, keeping the final values of earlier sliders. The table gives the range of the two medians from the input handler through queue completion on Apple Metal in Chrome at 1024 × 1024. Bytes include uniforms.

| Buildings | Change | Before (ms) | After (ms) | Before (B) | After (B) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 25 | Pitch | 2.4–3.0 | 1.7–1.9 | 6,656 | 6,912 |
| 25 | Bearing | 2.9–3.5 | 2.2–2.4 | 6,844 | 7,100 |
| 25 | Shadow intensity | 2.7–2.8 | 2.1–2.2 | 154,496 | 6,912 |
| 25 | Ground AO intensity | 2.9–3.4 | 2.1–2.3 | 20,848 | 6,912 |
| 25 | Ground AO radius | 3.0–3.5 | 2.1–2.5 | 20,848 | 6,912 |
| 25 | Tower height | 3.0–3.6 | 3.0–3.1 | 10,048 | 10,304 |
| 25 | Regenerate terrain | 6.7–7.4 | 6.8–7.0 | 469,264 | 469,520 |
| 25 | Wall AO intensity | 3.5–3.8 | 3.3 | 35,536 | 35,792 |
| 1,024 | Pitch | 19.1 | 4.4–4.6 | 6,656 | 6,912 |
| 1,024 | Bearing | 19.8–20.2 | 5.3–6.5 | 6,844 | 7,100 |
| 1,024 | Shadow intensity | 23.7–24.4 | 5.2–6.9 | 3,849,728 | 6,912 |
| 1,024 | Ground AO intensity | 24.7–24.9 | 5.8–6.7 | 551,632 | 6,912 |
| 1,024 | Ground AO radius | 26.2–26.4 | 6.5–6.9 | 551,632 | 6,912 |
| 1,024 | Tower height | 24.0–24.4 | 21.1–21.2 | 10,048 | 10,304 |
| 1,024 | Regenerate terrain | 48.7–53.4 | 49.7–50.2 | 6,203,792 | 6,204,048 |
| 1,024 | Wall AO intensity | 48.6–49.5 | 43.5–44.1 | 982,272 | 982,528 |

In both scenes a separate draw for the second layer adds 256 bytes of uniforms. Reusing the surfaces reduced preparation time on camera changes. Regenerating terrain still rebuilds every dependent building layer.

Run `node compare-terrain.mjs /path/to/previous/examples/webgpu-prototype` from the new checkout with and without `--dense`. The script pairs each core with its own executor. At six camera poses with one and four samples, the mixed scene matched all 12,582,912 pixels and 12,288 ordered point queries. In the dense scene, two pixels differed by one channel level. At 45° pitch and 90° bearing, the probe at (392, 344) CSS pixels returned building 840 instead of 839 at both sample counts. All four adjacent device pixel centers agreed in both runs. Picking now shares the GPU's rounded vertex positions, so a probe on an edge can change sides.

The prototype Wasm grew by 16,611 bytes (4,642 bytes with `gzip -cn9`) relative to `d11ad10d`. The comparison includes the CPU light change from #722.

#### Earlier integration at `d11ad10d`

Ground AO uses one 32-byte instance per wall. The shader expands it into two strips and a twelve-sector cap in the same mask as the shadows. This keeps the north-up coordinates reusable on turns. The Chrome test alternates CPU and GPU rendering between building edits and checks a translucent line layer on flat, draped and multisampled ground.

Run `node measure-terrain.mjs` at `d11ad10d` and `1c553266` after building each checkout’s Wasm. In Chrome on Apple Metal at 1024 × 1024, a ground AO slider update wrote 20,848 bytes, down from 334,432 at `1c553266`. Pitch and bearing still wrote 6,656 and 6,844 bytes respectively. Each value is the median of 31 updates after 10 warm-ups.

Run `node compare-terrain.mjs /path/to/earlier/examples/webgpu-prototype` from `d11ad10d`. Build Wasm in both checkouts first. The command loads each revision's executor alongside its Wasm because draw commands and buffer layouts are private. Across six poses at one and four samples, 18 of 12,582,912 pixels differed from `1c553266` by one channel level at most. The ordered IDs matched at all 12,288 probes.

#### Camera motion with reusable buildings and visible terrain blocks

Run the script at `1c553266` and `7ca4d62b`, each with its own executor and Wasm. The four-tile demo ran in Chrome on Apple Metal at 1024 × 1024. The following medians cover 31 updates after 10 warm-ups per slider. The bearing slider runs after the lighting and style edits, at 40° pitch.

| Control | Bytes at `7ca4d62b` | Bytes at `1c553266` |
| --- | ---: | ---: |
| Pitch | 157,952 | 6,656 |
| Bearing | 643,516 | 6,844 |
| Tower height | 10,048 | 10,048 |
| Generate, join and change terrain | 469,168 | 469,168 |

Add `--samples` in each checkout for time through queue completion. Two runs in opposite order gave the following ranges of medians over 40 updates per configuration. A pipeline cache refactor between runs left the shaders and draw calls unchanged. Presentation latency is excluded.

| 1024 × 1024 | At `7ca4d62b` | At `1c553266` |
| --- | ---: | ---: |
| Pitch, 1 sample | 2.60–2.80 ms | 2.40–2.50 ms |
| Pitch, 4 samples | 2.90–2.95 ms | 2.80 ms |
| Lighting redraw, 1 sample | 1.40 ms | 1.30 ms |
| Lighting redraw, 4 samples | 1.70–1.80 ms | 1.60–1.80 ms |

The reduction in writes is much larger than the timing change. Four-sample redraw ranges overlap. Prototype Wasm grew by 3,666 bytes, or 1,530 bytes with `gzip -cn9`.

The comparison at `1c553266` used `node compare-terrain.mjs /path/to/7ca4d62b.wasm` for per-mesh writes, visibility and hit probes using the same executor for both cores. The six camera poses submitted 4,608–12,800 of 32,768 terrain triangles per frame. Buildings and ground effects had no writes after the first pose. A separate replay with each revision's own executor at one and four samples returned identical ordered IDs at all 12,288 probes. Of 12,582,912 pixels, 18,179 differed, 85 by more than eight levels in any channel, with a maximum difference of 137. This includes changes to building projection and the orientation of the ground AO corner fans. The isolated terrain test compares culled draws against all indices on a grid with a ridge and partial edge blocks. Alpha matched exactly, as did RGB at one sample. At four samples the largest RGB difference was one level.

#### Earlier comparison of CPU-projected terrain and the resident grid

To reproduce the original comparison at `7ca4d62b`, build the prototype at `6b57395c` in a separate worktree and keep its `public/ml2drender_wasm.wasm`. Pass that file to `node measure-terrain.mjs --wasm /path/to/previous.wasm` to run the previous core with the same executor. Run the previous and current builds in both orders. The table gives the range of the two medians per build, each over 31 updates after 10 warm-ups. This four-tile scene ran in Chrome on Apple Metal at 1024 × 1024 with one sample. Bearing runs last, with pitch at 40°.

| Control | Previous | Resident grid | Previous bytes | Resident grid bytes |
| --- | ---: | ---: | ---: | ---: |
| Pitch | 2.4–2.5 ms | 1.5 ms | 432,080 | 157,952 |
| Bearing | 2.8 ms | 1.8–1.9 ms | 858,124 | 643,516 |
| Tower height | 2.5–2.6 ms | 1.7 ms | 10,048 | 10,048 |
| Generate, join and change terrain | 5.8–6.1 ms | 5.3–5.4 ms | 414,704 | 469,168 |
| Ground lighting | 0.2 ms | 0.2 ms | 6,656 | 6,656 |

The grid alone sends no geometry during camera motion. When the hill changes, the full grid costs 54,464 more bytes per update across the scene than the previous visible triangle updates. The prototype Wasm grew by 16,327 bytes, or 3,966 bytes with `gzip -cn9`.

Add `--samples` to both commands to wait for `onSubmittedWorkDone()` after each update. At 1024 × 1024 and four samples, pitch changes took 3.75–3.80 ms through queue completion with the previous core and 2.95–3.30 ms with the resident grid. At one sample they took 3.5 and 2.7–3.2 ms respectively. A fixed-camera lighting redraw showed a regression in both orders. At four samples it went from 1.4–1.5 to 1.7–2.55 ms, and at one sample from 1.2–1.3 to 1.35–1.9 ms. That version submitted the full grid every time, including samples outside the viewport, while the previous core culled projected triangles. Queue completion excludes presentation.

Run `node compare-terrain.mjs /path/to/previous.wasm` to compare six camera positions at one and four samples with 70% ground lighting. On this run 60,886 of 12,582,912 pixels differed. A channel differed by more than eight steps at 67 pixels, at most nine in one frame, with a maximum difference of 101. Projection and interpolation now run in the shader. The ordered IDs agreed at all 12,288 probes. The median time to query 1,024 positions per frame went from 20.15 to 6.6 ms in this replay, including the JS and Wasm boundary. The Rust test `grid_ray_agrees_with_projected_triangles` also compares visibility and depth at 15,750 points including near-plane clipping.

An earlier local run with 25 buildings using mixed roof profiles, shadows and both AO controls enabled, 25 parcels, a river, 12 roads, a 129 × 129 synthetic grid and a 1024 × 1024 output gave these medians over 31 updates after 10 warm-ups per control. The controls run in table order and keep their last value between measurements.

| Control | Handler time | Bytes written |
| --- | ---: | ---: |
| Camera pitch | 2.3 ms | 281,952 |
| One tower height | 2.3 ms | 9,536 |
| Hill height | 3.1 ms | 297,936 |
| Road width | 2.2 ms | 6,272 |
| Ground lighting | 0.2 ms | 6,144 |
| Roof rise | 2.5 ms | 85,232 |
| Roof direction | 2.5 ms | 639,744 |
| Shadow intensity | 2.6 ms | 153,984 |
| Wall AO intensity | 2.8 ms | 35,024 |
| Ground AO intensity | 2.9 ms | 333,920 |

The earlier implementation uploaded contact triangles. The current one-block Chrome test checks that a rectangle contributes four wall instances (128 bytes) exactly once across neighboring tiles. Changing a positive AO strength or radius then requires no mesh uploads.

Terrain lighting changes write only the per-draw uniforms. The map texture, terrain mesh and hit index stay in place. The transfers that remain on rotation include building triangles, shadows, ambient occlusion and flat map updates.

## How it works

`Renderer::gpu_frame` (Cargo feature `gpu-prototype`) returns draws, the bytes that changed and a hit index. [The executor](../../packages/ml2drender/src/webgpu/executor.ts) queues prepared frames. Presenting applies their writes in order, draws the newest one and switches the hits in the same synchronous step.

Each fill and line bucket has a revision and logs which features changed. The frame asks for the changes since the revision it last used, and reads only those features to update triangles, colors and hits. Asking does not clear the log, so a frame that fails loses nothing and several consumers can follow one bucket. A bucket that was built again has a new generation. The frame then compares a 64-bit hash for each feature and uploads those that differ.

Each feature has a class, and each class a color. With one opacity for the layer, a `match` or `step` on a property or the ID gives the classes, and a single color is one class. A new palette or opacity then uploads a few colors. Otherwise every feature is its own class. Feature states log which features changed too, so a hover evaluates only those.

Opaque fill, outline and line palettes use four bytes per color. If any entry is translucent, the entire palette uses four 32-bit floats per color to preserve alpha through shading and antialiasing. Circle colors always use floats.

The core keeps no copy of the geometry it sent, only each feature's place, hash, classes and values. A feature that outgrows its place is appended to spare room in the same buffers, with twice the room it needs. The tile is then drawn in pieces, so that the order stays the same. After 64 such features, or without spare room, the tile moves to new buffers.

A line has two channels, each with its own classes and values: the color with its opacity, and the stroke with the width, gap, offset and blur. The vertex shader applies the stroke to the center line, so neither channel changes a vertex. An edit of one channel does not evaluate the other, because the plan of an unedited channel outlives the edit.

The outline of a fill, which is on by default, needs no data of its own. One bit of a vertex says that an edge leads to the next one, and the shader reads both ends from the vertex buffer. Turning `fill-antialias` on or off therefore uploads nothing. The outline is one pixel wide and is drawn after the interiors of the whole layer. The fragment shader chooses its pixels with the formula of the CPU, instead of relying on how a backend draws lines. The interior of one opaque color hides the outline inside it, which a stencil buffer reproduces for up to 254 such layers. A `fill-outline-color` is a second channel, so the first one sends the tile again, and later ones only their colors.

A frame updates the hits of a layer when at most 256 features changed, and shares them when none did. When a layer needs all its hits again, as after a pan or a new width, the frame leaves them out. They are built when someone asks, or just before an edit changes what they were made of, so that they always describe their own frame. If the frame is replaced first, they are never built. Hits built late are kept, so the next edit updates them too.

A layer with `line-dasharray` has vertices of its own kind, with the distance along the line and how much an offset lengthens it, so that solid lines do not carry them. The pattern is the distance texture of the CPU, 256 bytes or 3,840 with round caps, and is sent once for all layers that use it. The line width at the integer zoom scales the dashes, and is a third channel. Setting or removing the dashes sends the tile again, while another pattern sends only itself. A pattern that differs by feature is refused. No layer of the styles below has one, but 72 of 475 have a width that does.

The CPU places labels, and again only when something that placement reads has changed. All layers share a sheet of glyph and icon pixels and a buffer of 56-byte quads. Each quad keeps all four rounded corners. A placement takes 24 bytes for the anchor relative to the tile, scale, paint index, cosine and sine. Point labels can share one placement across glyphs. Labels following a line use one placement per visible glyph. The shader samples upright rectangles at pixel centers and interpolates texture coordinates over two triangles for rotated quads. Equal paints share a 48-byte record. Each visible glyph uses 8 bytes to select a quad and a placement. The frame reuses unchanged records and releases unused places. The sheet starts over when it holds more than four times the live quads plus 16,384.

Circles are points in tile units, 12 bytes each, with a slot for each feature. The view maps them to pixels, so a pan, a zoom or a translation moves none of them. Their paint has channels like that of a line: the color, then the size, the soft edge and the start of the stroke, and the stroke's color if the layer sets a stroke width. The shader makes a quad for each point and applies the CPU's formulas. A tile sends all its points, also those outside the view, and a feature whose point lies in the tile's buffer keeps an empty slot, so that dragging it across a border replaces one slot in each tile.

Circles are still sent in pixels if `circle-sort-key` depends on the feature and the view has several tiles, because circles of one tile may then lie between those of another. Each visible point then supplies one 32-byte instance with everything the shader needs, from the CPU renderer's own evaluation, ordering and culling. Every frame visits the points and builds the hits, a pan can change all instances, and a change in the visible count replaces the buffer.

Mercator views and a [globe](#globe) support rotation, raster imagery, hillshade, color relief, heatmaps, vector layers and extrusions. The executor lists omitted layers and their reasons in `skipped`. Collision boxes remain unsupported. Terrain requires the layer order described above, and is left out on a globe that is seen from so far away that heights hardly show. The demo has no automatic CPU fallback.


### Clipping, pictures and heatmaps

In a rotated view, or where tiles of several zooms meet, a scissor rectangle cannot separate the tiles. A pass then writes the number of the tile that owns each pixel into a texture, and shapes discard the pixels of others. `raster`, `hillshade` and `color-relief` layers send each tile image once, and their paint as a few numbers.

[Heatmaps](../../README.md#heatmaps-of-lines-and-polygons) accumulate density in an R16Float texture at a quarter of each output dimension. Points keep a slot per feature. For continuous lines and polygon areas the core clips the geometry to its owning tile and sends one 32-byte instance per segment or horizontal polygon strip. The shader integrates the Gaussian over each instance before applying the shared color ramp. The strip approximation is most visible at sloping edges with small radii. On a globe, lines and polygons keep their radius in pixels at any distance, as on the CPU, whereas points shrink. On a tilted flat map, with or without terrain, both lie on the ground and shrink. There the core builds the segments and strips as seen from above, and the shader tilts them, so that small pans keep them too.

The executor reuses each layer's density texture when only the color ramp or opacity changes. For pans of up to 32 device pixels per axis from the last rebuild, layers with feature-independent radius and weight can also keep their interior instances. The core sends a translation and clips features near the viewport edges again. It keeps those features at the end of the buffer and draws the ranges in their original order to preserve half-float rounding. Changes to the tile set, geometry, zoom, bearing, viewport size, pixel ratio or kernel parameters trigger a rebuild.

### Tilted flat map

A flat map with a `pitch` and without terrain is a globe before it bends: the start of the transition below, with a weight of zero. The same shaders tilt it, so the ground needs no texture and shows up to its far edge, with as many copies of the world as are in view. All layers draw in the order of the style. Labels and circles face the viewer unless `*-pitch-alignment` says otherwise, as in GL JS. [Buildings can hide them](#labels-and-circles-behind-buildings). Buildings cast shadows and darken the ground around them as they do from above.

Nothing is cut in a tile that does not bend, so its buffers are those of the map without a tilt. A map that starts to tilt sends the tiles that come into view and the positions of its labels. Its buildings keep their meshes. With 20,000 polygons as `fill` and `line` in the view, preparing a frame of a pan takes 0.3 ms at a pitch of 50 degrees (median of 24 in Chrome, without the build of hits, which waits for a query). The center stays as far from the poles as without a tilt.

`ScreenCamera` has the pitch as well, so `project` and `unproject` hold for a tilted map or globe. With terrain it is zero there, since the ground is not a plane.

Tiles outside the ground in view are neither asked for nor drawn. Vector tiles have the zoom of the middle of the view, so that a feature under edit has one shape and one set of labels. Distant ones are finer than what a pixel shows.

Distant tiles of `raster` and `raster-dem` sources are coarser, also for terrain. Of the tiles that contain a place, the core takes the coarsest whose texels are nowhere wider on the screen than those of a map without a tilt can be. The distance to its closest corner decides, on level ground at the height of the center. A tile either replaces all finer ones or none, so there are neither gaps nor overlaps, and a source with a `minzoom` stops there. The borders of elevation tiles take the heights of a neighbor of another zoom, and slopes are as steep as in the middle, so a hillshade shows no seam. At a pitch of 60 degrees and 1024 by 768 pixels, an image source needs 50 tiles instead of 76, and one on terrain 60 instead of 94. `node --test --test-name-pattern='distant' tests/drag.test.ts` compares the pictures with those of a source whose `minzoom` forbids coarser tiles.

An image takes one level of detail for each tile. The CPU renderer draws such a map too, without its buildings. `node --test --test-name-pattern='tilt' tests/drag.test.ts` compares a pitch of a thousandth of a degree with none for each layer, and one of 50 degrees with the CPU. Unlike the GPU, the CPU draws lines as wide in the distance as close by. Hits follow the GPU. The first test finds the same pixels apart from images and hillshades, and the same hits apart from up to 32 of 4,096 at the edges of offset lines.

### Labels and circles behind buildings

As in GL JS, labels and circles in layers above the buildings show through them by default. `core.hideMarksBehindBuildings(true)` hides those whose point is behind a building, from the next frame on and for its hits as well. It works in flat and tilted views, on terrain and on a globe.

A mark shows or hides as a whole. What hides it is the far side of a building, so a label at the middle of a building's footprint is only hidden by other buildings. The frame then draws the far sides of all buildings into a depth texture of its own, and the vertex shader of a mark looks up the pixel of its point. Without the option there is neither this pass nor the texture.

Translucent buildings hide marks like opaque ones. The underside of a building with a base is not drawn, so it hides nothing. A hidden label keeps its room, so none takes its place, and it appears and disappears without a fade. A mark whose point is outside the view always shows. What lies on terrain because of `*-pitch-alignment: map` is painted over by buildings with or without the option.

`node --test --test-name-pattern='buildings hide' tests/drag.test.ts` compares the marks that show with rays from their points to the camera, and with the hits.

### Globe

A style with `projection` `globe` or `vertical-perspective`, or a transition from it to `mercator`, draws all layer types. Circles with `circle-pitch-alignment: map` whose sort keys mix the tiles are left out and listed in `skipped`, and buildings have neither shadows nor ambient occlusion on the ground. `pitch` tilts the camera by up to 60 degrees towards what is at the top of the view.

The atmosphere of `sky` is one draw on top of all layers. Its shader has the formulas of the CPU and takes six numbers and the size of the view, so neither a turn nor an edit of `atmosphere-blend` or of the light sends geometry.

Geometry stays that of a flat map, and the vertex shader puts it on the sphere. Only 36 numbers for each tile depend on the camera, so a turn or a zoom sends no geometry. Fills and lines are cut along a grid of cells when their tile is made, feature by feature, so that an edit still replaces one feature. No line is cut close to its corners, where a short piece would overlap the join and show in a translucent line. All layers of a tile and the texture with the owner of each pixel use the same grid, which leaves no gaps between them. A cell is small enough that its chords stay within a quarter of a CSS pixel of the sphere. That takes 64 cells on each side of a tile at zoom 0, 16 at zoom 4 and none from zoom 12.

A tilt is part of those numbers too. All ground layers go through the same projection, so unlike a map with terrain, a tilted globe needs no texture for its ground, and it shows whatever the view reaches up to the horizon. `renderer_gpu_pitch` has to come before the core is asked for its needs, since a tilted view shows more tiles. They all have the zoom of the middle of the view. With the GPU feature, the CPU renderer tilts its globe as well, which gives the tests something to compare with and places labels and hits. Its tilted picture has faults in a transition where the whole world shows.

A vertex is its difference from the middle of the tile, with formulas that subtract no large numbers, so 32 bits are enough at any zoom. The near plane cuts what is behind the horizon. A polygon that reaches the edge of the Mercator map goes on to the pole.

Dashes along the outline of a polygon start at the distance that GL JS gives them, which depends on the cells at which it cuts the last edge. The points of circles and heatmaps stay in tile units, and the shader finds their size and shape from the distance, `circle-pitch-scale` and `circle-pitch-alignment`. Those that lie on the ground are cut into 16 squares that follow the sphere. An image source is a mesh in the units of a tile, which changes only when a zoom needs finer cells.

Labels are placed on the CPU for the globe, so a camera that moves sends the positions of those that show, 24 bytes for each. A label with `*-pitch-alignment: map` has its place and turn on the ground, and the shader bends its glyphs with the sphere. An edge of a glyph is as soft there as elsewhere, whatever its distance.

A building has six words for each vertex: its place in the tile, its height in meters, its color without light, its normal, and how much the light at its foot is dimmed. The shader raises the vertex from the center of the globe and lights it, so a camera or a light that moves sends no geometry. Roofs and walls are cut on the grid of the tile, so they bend with the ground. The ground of a globe has no depth, so each pixel of a building checks whether the point is behind the horizon, which leaves the top of a tall building visible above it. Hits use the same formulas in 64 bits and are cut at the same horizon.

The index of hits is that of the CPU for the globe. It is built when a query needs it and not for every frame of a moving camera, as on a flat map, and an edit replaces only its own features.

A transition mixes the globe with a flat map, which has two edges that the globe has not. In the north and south, a tile goes on from its edge to the pole, as on the CPU, except for fills, which do so only for the last 2% as in GL JS. In the east and west, the flat map ends half a world from the center of the view. A tile across that end is drawn twice with the same buffers, one world apart, and the shader ends each copy there. Behind a pole the two ends are visibly apart, and only a background of one color fills the gap between them.

The CPU used to draw copies of the world beyond that end again on the near side of the globe, over what belongs there, and hits had them too. Both now end where the flat map does. In transition the hits of fills come from the same cells as the picture on the GPU. The picture of the CPU still has small faults in transition: fills that go behind the horizon near a pole can reach too far, and the area next to a pole has holes.

`node --test --test-name-pattern='globe' tests/globe.test.ts tests/drag.test.ts` compares each layer and the atmosphere with the CPU from zoom 0.5 to 8.7, also in transition where both draw something, and moves one of 2,000 polygons or circles. The two renderers approximate curves differently, so the test counts pixels whose color is nowhere in the other picture within one pixel. The hits agree at 4,096 places in every view, except in transition: at two of them for a translated fill, and at up to 65 where the CPU's own picture is wrong near a pole. A test in `crates/core/src/tests/globe.rs` compares those hits with the ground instead. The CPU draws no buildings with perspective, so those of a globe are compared at zoom 16.3 with the tilted flat map, where the globe is flat to a fraction of a pixel, and at zoom 2 with their own hits. A unit test compares their places and what the horizon hides with plain vectors.

| Upload among 2,000 features on a globe | `fill` | `line` | `circle` |
| --- | ---: | ---: | ---: |
| First frame | 1,975,240 bytes | 2,941,632 bytes | 132,448 bytes |
| Move a feature | 840 bytes | 1,184 bytes | 12 bytes |
| Turn or zoom the globe | 0 | 0 | 0 |

#### Terrain on a globe

The `terrain` of a style also shows on a globe and in its transition. As on a flat map, the ground layers are painted into pictures and the terrain mesh carries them. The picture is that of the same globe seen from straight above, without heights and with room for all that the camera shows. The shader puts each vertex of the mesh on the globe at its height, once for the real camera and once for the camera of the picture. Labels, circles and buildings stand on the ground, and what lies behind a hill or the horizon is hidden. The camera looks at the ground in the center of the view.

The tiles that a globe needs come from the rays of the camera: the view has to cover the places where these meet the lowest and the highest ground. A margin in pixels around the view would be wrong here, since a tilted camera shows the ground up to the horizon in it. For exaggerated hills at zoom 13 and a pitch of 55 degrees, such a margin asked for 10,155 tiles, and the rays ask for 18.

Hits on the ground are found in the picture. Which tile each of its pixels belongs to takes longer to find than the rest of a frame, so a moving camera leaves that to the first query, and edits at rest use it again.

One picture has to hold all that shows. If the camera is so far away or so close to a pole that this is not possible, the globe is level and `skipped` lists `terrain`. If an explicit host grid cannot be shown within these limits, the frame reports an unsupported view. `node --test --test-name-pattern='a globe shows the terrain' tests/drag.test.ts` compares a globe at zoom 13 with a flat map, and one with nearly level ground with a globe without terrain.

### Patterns, gradients and dashes by feature

The sheet of the labels also holds the images of patterns, rows of dashes and the colors of gradients, so a layer needs one more buffer whatever its features choose. Each feature has a class that says where its image or dashes are. A change of `fill-pattern` to an image that is already there sends classes and no pixels. When most of the sheet is no longer used, a new one replaces it.

### Patterns of buildings

`fill-extrusion-pattern` repeats an image over roofs and around walls, at the same places as on the CPU. The image moves with a translated building, a building without its image does not show, and the light multiplies the image, while the color of the building has no effect. The vertical gradient and the occlusion near the ground are those of plain buildings.

Only a layer with a pattern has a second buffer, with 16 bytes for each face: where its image is, its size and pixel ratio, and how far around the footprint the two ends of a wall are. Plain buildings keep their 48 bytes for each face and their shader. An edit sends the faces and the records of the buildings that it changes, and a pan, a turn or a translation sends none. A wall in two tiles takes its place in the pattern from the first of them, so that it has no seam, unless the building reaches beyond the buffer of a tile and is cut there.

On a globe, each triangle has such a record, and how far around the footprint a vertex is fits in two bytes that its 24 had to spare. The test of [buildings on a globe](#globe) compares patterns there with the flat map.

An orthographic tile output and a PROJJSON view leave such a layer out. `node --test --test-name-pattern='patterned buildings' tests/drag.test.ts` compares flat and tilted views with the CPU, with a new renderer and with level terrain through edits of images, heights and paint. It also compares both renderers on level and sloping terrain, where the picture of the ground of the CPU reaches: at most 10 pixels differ, and 3 of 1,024 hits.

### Opacity and blending of whole layers

A layer with `*-layer-opacity` or `*-layer-blend` is drawn into a texture of its own and then put on the layers below. The formulas of [composite.ts](../../packages/ml2drender/src/webgpu/composite.ts) are those of the CPU. `normal`, `plus-lighter` and `screen` use fixed blending, and the others read a copy of what is below. A change of either property uploads nothing. The errors of one step that rounding leaves in the layers below can become two or three, and more with `color-burn`, which divides by the color of the layer.

### Changes in time

`gpuFrameAt(now)` prepares a frame at a time in milliseconds, with the rules of the CPU's `render_frame_ms`: labels fade in and out, raster tiles replace those of other zooms gradually, and paint follows its transitions. It shows what is there while tiles are missing. `pending` of the executor says that another frame should follow. `gpuFrame()` ends all of this.

A label that fades sends only its paint, and all labels of a tile with the same opacity share it. A paint on its way between two values that all features share is one entry for each tile. If either value depends on the feature, every frame evaluates and sends all features of the tile until the transition ends. Where an old label fades below a new one, the CPU corrects the opacity of the overlap, and the GPU does not.

`node --test --test-name-pattern='changes in time' tests/drag.test.ts` moves a CPU and a GPU renderer through the same times and compares each frame.

`node --test --test-name-pattern='through changes and turns' tests/drag.test.ts` compares each of these layers, between two others, with a fresh CPU render through changes of paint, zoom, pixel ratio and bearing.

## Result

[The test](tests/drag.test.ts) drags the middle of three overlapping translucent parcels where four tiles meet. Each presented state was compared with a fresh CPU render. On an Apple M4 Pro no channel differed by more than one step of 255, and ordered hits matched at 14 points. A comparison with the previous scene found 1,055 to 32,015 different pixels, so the check can fail. Moving a corner among 8,000 parcels uploaded 336 bytes, one parcel in each of four tiles, out of 421,912. Sorted parcels, whose buckets are always built again, uploaded as little. A pan across the same tiles uploaded no geometry. Cancelling, a rejected batch and a frame that was prepared but never shown also matched. [Core tests](../../crates/core/src/gpu/tests.rs) compare triangles, colors and hits with a new renderer after 150 random steps each for fills, lines and both: edits, insertions, removals, paint changes, pans and failed frames. Another 200 steps leave hits for later, and ask for some of them only after several more changes.

Milliseconds to apply a change and prepare its frame in Chrome, with hits. Each cell is the mean of 101 changes, in two alternating runs of each version. Before is commit `8eb13e43`, which built the edited tiles again and compared every feature.

| Change | Features | Before | After |
| --- | ---: | ---: | ---: |
| Move a corner | 10,000 | 1.46–1.48 | 0.05 |
| | 100,000 | 14.1–14.5 | 0.03 |
| Add or remove a corner | 10,000 | 1.47–1.49 | 0.04–0.05 |
| | 100,000 | 15.3 | 0.03–0.04 |
| Pan by a pixel | 10,000 | 0.84–0.85 | 0.19–0.20 |
| | 100,000 | 7.8–8.1 | 1.5–1.7 |

A paint edit is compared with commit `9ff92db0`, which discarded the geometry when colors vary by feature. The edit changes a constant opacity. Each cell is the mean of 21 changes, in two alternating runs.

| Change | Features | Before | After |
| --- | ---: | ---: | ---: |
| Paint edit | 10,000 | 1.85–1.92 | 0.55–0.56 |
| | 100,000 | 16.3–18.0 | 4.6–4.8 |

The next table starts from commit `7e0af8ca`, which kept the geometry but evaluated all colors, with ml-style-vm 0.2.2. The rows marked * start from a version that already had classes for `match` and `step`. After uses the classes and the log of feature states, with ml-style-vm 0.2.3.

| Change among 100,000 features | Before | After | Uploaded after |
| --- | ---: | ---: | ---: |
| Opacity of a `match` | 4.8–4.9 | 0.03–0.07 | 256 bytes |
| A color of a `match` | 4.7–4.9 | 0.03–0.07 | 64 bytes |
| Opacity of a single color * | 0.52–0.55 | 0.03–0.06 | 64 bytes |
| Hover by `feature-state` * | 5.2–5.3 | 0.11–0.16 | 128 bytes |
| A color of an `interpolate` | 5.2–5.4 | 3.1–3.5 | 921,792 bytes |

The features spread over sixteen times the area of the view. After such an edit, upload and submission took less than the 0.1 ms steps of the browser clock, and the GPU was idle within about 0.6 ms. Adding a corner uploaded 5.8 MB before and 576 bytes after. The first corner still uploaded the whole tile at that commit, and now uploads one parcel. The rest of a pan was the hit index, which now [waits until it is needed](#later-hits).

With 1,000 features a tile has too few to be patched, and moving a corner still takes 0.3 ms. An `interpolate` still evaluates every color, even when only the opacity changes.

### Lines

[The test](tests/drag.test.ts) also drags open lines, and parcels with their boundaries, whose fills and lines overlap and are translucent. It also changes the width, gap, offset, blur and opacity one after another. No channel differed from a fresh CPU render by more than two steps of 255, and no more than 12 pixels differed by two. Ordered hits matched at 14 points. The lines of this test have a large `line-miter-limit`, because the CPU draws lines of up to about 8 pixels with another method when the miter limit is 4 or less. With the default limit, translucent open lines of 5 pixels differed by more than eight steps at 71 pixels, by up to 98, and boundaries by up to 5 anywhere. The cause of the 71 pixels was not investigated.

Milliseconds to apply a change and prepare its frame among 100,000 features in Chrome, with hits. Each range covers the means of three runs, each of 101 changes for the first three rows and 21 for the others. Preparing the whole scene once took 44–50 ms for the lines and 76–83 ms for the parcels with boundaries, after parsing.

| Change | Lines | Uploaded | Parcels and boundaries | Uploaded |
| --- | ---: | ---: | ---: | ---: |
| Move a corner | 0.09–0.16 | 1,696 bytes | 0.16–0.25 | 3,152 bytes |
| Add or remove a corner | 0.11–0.15 | 1,568 bytes | 0.23–0.26 | 3,264 bytes |
| Hover by `feature-state` | 0.22–0.28 | 128 bytes | 0.22–0.31 | 128 bytes |
| Opacity of a `match` | 0.11–0.15 | 256 bytes | 0.12–0.14 | 256 bytes |
| A color of a `match` | 0.12–0.15 | 64 bytes | 0.14–0.23 | 64 bytes |
| A color of a `match`, with widths by feature | 0.11–0.14 | 64 bytes | 0.16–0.22 | 64 bytes |
| A color of an `interpolate` | 4.3–4.4 | 921,792 bytes | 4.4–4.6 | 921,792 bytes |
| One width for all | 4.7–4.8 | 64 bytes | 5.3–5.5 | 64 bytes |
| A width of a `match` | 14.1–15.0 | 921,664 bytes | 15.0–15.8 | 921,664 bytes |
| Pan by a pixel | 4.5–4.8 | 0 | 7.2–7.7 | 0 |

In the second pair of columns, the hover and the colors belong to the fill, except where the widths differ by feature. These frames built all their hits at once, which took almost all of a pan and of a new width: without hits, one width for all took 0.09–0.17 ms and a width of a `match` 4.0–4.2 ms. A vertex that moves can change the number of triangles of a line, at a sharp or round corner. Without spare room, moving one of 400 lines uploaded 387 KB in a core test, and with it less than 3 KB.

### Outlines of fills

[The test](tests/drag.test.ts) draws parcels, a polygon with a hole and a part apart from it, and changes the opacity, the colors, the outline color, the translation and a corner. At zoom 12, and after a pan by a fraction of a pixel, no channel differed from a fresh CPU render by more than one step of 255. At the fractional zooms 12.37 and 11.6, 6 and 7 pixels differed, by up to 49 steps. The shader computes with 32 bits and the CPU with 64, so an edge that passes almost exactly between two pixels may choose the other one, but this was not confirmed for these pixels. Leaving out the outline changed 4,304 to 13,734 pixels, so the check can fail.

Milliseconds in Chrome among 100,000 parcels, each change presented at once, with hits. The first number is the mean time to apply the change and prepare its frame, from 101 changes for the first three rows and 21 for the others. The second is the median time from the submission until the GPU was idle. This is one run.

| Change | Without outline | With outline | Uploaded by either |
| --- | ---: | ---: | ---: |
| Move a corner | 0.06, 0.7 | 0.11, 2.3 | 336 bytes |
| Add or remove a corner | 0.06, 0.7 | 0.10, 2.3 | 864 bytes |
| Pan by a pixel | 0.02, 0.7 | 0.04, 1.0 | 0 |
| A color of a `match` | 0.05, 0.8 | 0.13, 2.4 | 64 bytes |
| A color of an `interpolate` | 5.0, 1.0 | 5.1, 1.7 | 921,792 bytes |
| Hover by `feature-state` | 0.25, 0.8 | 0.40, 2.6 | 128 bytes |

### Dashed lines

[The test](tests/drag.test.ts) draws dashed open lines with each cap and changes the pattern, width, gap, offset, blur and zoom, including widths and patterns that depend on the feature or the zoom. At zooms 12 and 13.1, no channel differed from a fresh CPU render by more than two steps of 255, and at most 2 pixels by two. At the fractional zooms 12.37 and 11.6, 2 pixels with butt caps differed by up to 49 steps. As above, these lines have a large `line-miter-limit`. Without the dashes, 2,229 to 44,299 pixels differed, except for the pattern `[2, 0]`, which has no gap unless its caps are round.

Milliseconds to apply a change among 100,000 open lines and prepare its frame, presented at once, with ml-style-vm 0.2.4. This is one run, with 101 changes for the first three rows and 21 for the others. Preparing the whole scene took 37–44 ms with dashes and 33–39 ms without, and uploaded 15.8 MB instead of 11.9 MB.

| Change | Solid | Uploaded | Dashed | Uploaded |
| --- | ---: | ---: | ---: | ---: |
| Move a corner | 0.11 | 1,696 bytes | 0.14 | 2,208 bytes |
| Add or remove a corner | 0.11 | 1,568 bytes | 0.14 | 2,016 bytes |
| Pan by a pixel | 0.03 | 0 | 0.03 | 0 |
| A color of a `match` | 0.11 | 64 bytes | 0.11 | 64 bytes |
| Hover by `feature-state` | 0.24 | 128 bytes | 0.23 | 128 bytes |
| One width for all | 0.09 | 64 bytes | 0.09 | 128 bytes |
| A width of a `match` | 3.4 | 921,664 bytes | 6.0 | 1,843,328 bytes |

### Labels

[The test](tests/drag.test.ts) draws labelled points with icons between two translucent fills, and changes colors, halos, opacities, the size, a position, a name and the camera, including fractional zooms and pixel ratios of 1.5 and 2. It repeats this for icons that store a distance, overlapping labels, and text with images and several colors. In all 64 states no channel differed from a fresh CPU render by more than one step of 255, and ordered hits matched at 10 points. Leaving out the labels changed at least 18,905 pixels, so the check can fail. The glyphs and icons are computed shapes, not those of a real font.

Milliseconds in Chrome, each change presented at once, as means of 51 changes among 2,000 points and 21 among 100,000, in two runs. The points spread over sixteen times the area of the view, and 876 and 2,241 glyphs and icons were drawn. The first frame uploaded 33 KB and 59 KB.

| Change | 2,000 points | Uploaded | 100,000 points | Uploaded |
| --- | ---: | ---: | ---: | ---: |
| Nothing | 0.3 | 0 | 3.0–3.3 | 0 |
| Pan by a pixel | 0.3 | 0.2 KB | 3.3 | 12 KB |
| Pan by 7 pixels | 0.3 | 0.5 KB | 3.4–3.6 | 21 KB |
| Zoom by 0.01 | 0.3 | 4.1 KB | 3.2 | 22 KB |
| A color of a `match` | 1.0 | 192 bytes | 41–42 | 192 bytes |
| Opacity of the text | 0.9 | 576 bytes | 41 | 576 bytes |
| Move a point | 1.0 | 32 bytes | 29–44 | 352 bytes |
| Rename a point | 1.0 | 36 bytes | 29–43 | 39 bytes |

The uploads are small, but the core does too much. Without a change, it still places all labels again, and at this commit a point rebuilt the labels of its tile. The two runs of the last two rows differed more than the others, and the reason is unknown.

The table is from commit `f570fbcb`, where a new color or opacity also dropped the layout of the labels, although an edit of fills and lines keeps their geometry. Now it stays unless the edit changes whether paint reads coordinates. Milliseconds to apply a change among 100,000 points and draw it, before and after, in two alternating runs of 21 changes each. The times of this session were shorter overall.

| Change | | Prepare for the GPU | Draw on the CPU |
| --- | --- | ---: | ---: |
| A color of a `match` | before | 27.3–28.4 | 27.9–28.9 |
| | after | 2.3–2.4 | 2.7 |
| Opacity of the text | before | 27.3–28.2 | 28.2–29.0 |
| | after | 2.3–2.4 | 2.7–2.9 |
| Move a point | before | 29.3–29.9 | 29.8–31.0 |
| | after | 29.5–30.1 | 30.3–30.8 |
| Nothing | after | 2.1–2.3 | 2.7 |

Commit `aa4ef003`, measured above as after, still laid out all labels of a tile for one edited point. Now only the labels of the edited features are laid out again, and take the places of the old ones. At that commit, a feature that gained or lost a label still made it lay out the whole tile, which is [no longer so](../../docs/measurements/browser-map-webgpu.md#other-edits). The tile is still laid out again if a feature gets another `symbol-sort-key`, or was the only one that could make a flag of the whole tile true, for labels along lines, and while labels fade. Edits of every kind of point label matched a new renderer in pixels, places and flags. Milliseconds to apply a change among 100,000 points and draw it, before and after, in two alternating runs of 21 changes each.

| Change | | Prepare for the GPU | Draw on the CPU |
| --- | --- | ---: | ---: |
| Move a point | before | 28.2–28.7 | 29.9–30.0 |
| | after | 2.0–2.2 | 2.7 |
| Rename a point | before | 28.1–28.3 | 30.5–30.9 |
| | after | 2.2 | 2.8–3.0 |
| Nothing | after | 2.1–2.2 | 2.6 |

Among 2,000 points, moving one took 0.6–0.7 ms before and 0.2 ms after. What remained was mostly the placement of all labels, which every frame repeated.

A frame now uses the last placement again if nothing that placement reads has changed: the camera, the labels of each tile and the evaluated settings of their layers, such as overlaps and translations. The renderer compares these values themselves, so no edit has to announce that it affects placement. A color, an opacity, a halo or a feature state keeps the placement. A moved label can change which others find room, so it does not, and neither does any pan or zoom. While labels fade on the CPU, moving frames do not keep a copy. Milliseconds to apply a change among 100,000 points and draw it, before (`4c5f24fb`) and after, in two alternating runs of 31 changes each.

| Change | | Prepare for the GPU | Draw on the CPU |
| --- | --- | ---: | ---: |
| Nothing | before | 2.2–2.4 | 2.7–3.0 |
| | after | 0.5 | 1.1 |
| A color of a `match` | before | 2.2–2.4 | 2.8–3.0 |
| | after | 0.5 | 1.2 |
| Opacity of the text | before | 2.2–2.7 | 2.8–3.4 |
| | after | 0.6–0.7 | 1.1–1.4 |
| Move a point | before | 2.3–2.6 | 2.8–3.3 |
| | after | 2.3–2.7 | 2.9–3.3 |
| Pan by a pixel | before | 2.3–2.7 | 2.8–3.3 |
| | after | 2.3–2.7 | 2.8–3.2 |

Among 2,000 points, a color took 0.19–0.20 ms before and 0.16–0.17 ms after. At that commit, listing the visible glyphs still read every label of the tiles.

### Labels far from the view

The tiles of a view hold many labels that cannot show. A label finds room only if one of its boxes reaches within 100 pixels of the view, and one that finds none takes no room from others. Each tile therefore keeps a small table with the anchors of its labels and the greatest distance of a box from its anchor, and placement leaves out what lies farther away. An edited point updates its entry. Labels that always show, follow a line or lie on a globe are still placed one by one, and so are those of single renders and tile images. Placement also lists the labels that show, so that preparing their glyphs reads only those. Tests repeat every such placement with all labels and compare the results.

Milliseconds in Chrome to apply a change among 100,000 points and prepare its frame, before (`3dffae29`) and after, in two alternating runs of 31 changes each. The larger view has about twice as many labels in its tiles. To repeat it, build the Wasm module of each commit and run `node --test --test-name-pattern='stages of a change of labels' tests/drag.test.ts` with each.

| Change | 512 × 512, before | after | 1440 × 900, before | after |
| --- | ---: | ---: | ---: | ---: |
| Nothing | 0.5 | 0.3 | 1.5–1.8 | 0.7–0.8 |
| A color of a `match` | 0.5–0.6 | 0.3 | 2.1–2.2 | 0.6–0.8 |
| Move a point | 2.2–2.4 | 1.5–1.6 | 5.9–6.3 | 4.3–4.4 |
| Pan by a pixel | 2.1–2.3 | 1.6–1.8 | 5.9–6.4 | 4.6–4.8 |
| Pan by 7 pixels | 2.3–2.4 | 1.6 | 5.8–6.2 | 4.7–4.8 |
| Zoom | 2.1–2.5 | 1.4 | 5.8–6.2 | 4.4 |

The uploads are the same. With 2,000 points the difference is within the noise, at 0.2–0.3 ms. Drawing on the CPU differs little, because it still searches all labels for those that show. In the smaller view, 43% of the labels in the tiles are near enough to be placed, and in one like the larger view 52%. Most of them collide with others, and testing them is what remains.

### Interpolated colors with ml-style-vm 0.2.4

Version 0.2.4 writes a single color ramp directly. Milliseconds to change a color of an `interpolate` among 100,000 features and prepare the frame, presented at once. Each range covers the means of four runs of 41 changes, which alternated between the versions while other programs kept the machine busy.

| Change | 0.2.3 | 0.2.4 |
| --- | ---: | ---: |
| A color of an `interpolate`, fills with an outline | 3.4–3.6 | 1.5 |
| A color of an `interpolate`, lines | 3.6–3.7 | 1.5–1.9 |
| A color of a `match`, fills with an outline | 0.13–0.20 | 0.12–0.13 |
| Hover by `feature-state` | 0.21–0.23 | 0.21–0.28 |
| A width of a `match`, lines | 3.5 | 3.2–3.3 |

### Later hits

Before is commit `ee588f9c`, which built the hits with the frame. Milliseconds in Chrome among 100,000 features, as the means of 51 changes (21 for the widths) in two alternating runs of each version.

| Step | | Fills | Lines | Parcels and boundaries |
| --- | --- | ---: | ---: | ---: |
| Pan by a pixel | before | 1.5 | 3.2 | 5.0–5.6 |
| | after | 0.01–0.02 | 0.02 | 0.02–0.04 |
| First question after a pan | before | 0.04–0.05 | 0.05 | 0.08–0.09 |
| | after | 1.4–1.5 | 3.3 | 5.3 |
| First edit after a pan | before | 0.06–0.11 | 0.09–0.10 | 0.15–0.18 |
| | after | 1.5–1.6 | 3.3 | 5.0–5.2 |
| One width for all, repeatedly | before | | 3.3–3.4 | 3.7–3.8 |
| | after | | 3.4 | 3.6 |
| A width of a `match`, repeatedly | before | | 10.8–11.2 | 11.5 |
| | after | | 11.0–11.1 | 11.1–11.2 |

A pan no longer depends on the number of features, and the first question or edit after it pays once. Repeated new widths gain nothing by this alone: the frame on screen can still be asked, so the next edit builds its hits first. The times of other edits did not change.

`Executor.change` edits, prepares and presents without returning to the event loop. Nobody can ask in between, so it gives up the hits on screen before the edit, and they are never built. The demo applies its edits this way, once per animation frame. Milliseconds with the same build, as the means of 51 changes in three runs of each, which alternated:

| Change among 100,000 features | | Fills | Lines | Parcels and boundaries |
| --- | --- | ---: | ---: | ---: |
| First edit after a pan | apart | 1.5 | 3.2–3.4 | 5.1–5.3 |
| | at once | 0.05 | 0.06–0.07 | 0.07–0.09 |
| One width for all, repeatedly | apart | | 3.2–3.7 | 3.7–3.8 |
| | at once | | 0.03–0.16 | 0.05–0.06 |
| A width of a `match`, repeatedly | apart | | 10.6–11.2 | 11.1–11.6 |
| | at once | | 3.3–3.4 | 3.2–3.3 |

The first question afterwards still builds all hits. The rest of a `match` is the evaluation of every width. If the edit is rejected, `change` presents the current state again, which uploads nothing when the screen was up to date, and gets its hits back. If the frame cannot be prepared, for example for a rotated view, the old picture stays on screen without hits, and asking for them throws until the host shows another frame. An edit made in advance of its frame, or a frame that waits before it is shown, cannot use this.

This is one machine. The numbers include neither the session, which looks for the change in the whole collection when it is not told, nor input latency and presentation. To repeat them, run the test. For the old version, check out that commit elsewhere, copy its Wasm into `public` and leave out `recolor`, which it rejects during a paint transition.

## Coverage of real styles

Run `node coverage.mjs style.json...` to count visible layer declarations with known blockers. The 13 public styles sampled on 2026-12-31 were OpenFreeMap Liberty, Bright, Positron, Dark and Fiord, VersaTiles Colorful, Americana, the standard and pale vector styles of GSI, swisstopo, basemap.de, Carto Voyager and the MapLibre demo tiles.

All 3,316 layers pass this screen, up from 3,302 before patterns and rasters. The script reads declarations and does not render the styles. Placement, camera and evaluated paint can still leave a layer out.

### Checks for rotations, circles and background order

After building the Wasm module, run `node --test --test-name-pattern='rotated text|labels along|sorted circles' tests/drag.test.ts` in this directory. The fixtures use synthetic glyphs and icons. Each view is compared with a fresh CPU render and ordered hits at ten probes. The earlier label measurements above predate the larger quad and placement records.

In Chrome, for 16 states with rotated text and icons, at most five pixels per frame differed by more than one channel step. The largest difference was 4 out of 255. For three views of seven roads with 196 quads each every channel was within one step. Ordered hits matched at every probe.

The circle test puts overlapping points between fills and adds a translucent background above the points. It moves a point within its tile and across a border, pans, zooms to 12.37, uses a pixel ratio of 1.5, and changes the color, the size, the opacity, the blur and the stroke. In all 12 states, with and without `circle-sort-key`, every channel was within one step of a fresh CPU render, and ordered hits matched at ten probes.

| Upload among 1,200 points | Sorted across tiles | Otherwise |
| --- | ---: | ---: |
| First frame | 5,148 bytes | 23,984 bytes |
| Move a point within its tile | 52 bytes | 12 bytes |
| Move it across a border | 312 bytes | 36 bytes |
| Pan by 7 pixels | 4,316 bytes | 0 |

These counts exclude per-draw uniforms.

### Changes of circles

Milliseconds in Chrome to apply a change and prepare its frame among 100,000 points with a stroke, each presented at once, as means of 21 changes in two alternating runs of each version. The points spread over sixteen times the area of the view. Before is commit `0163e58a`, which sent all circles in pixels. To repeat it, build the Wasm module of each commit in a target directory of its own and run `node --test --test-name-pattern='stages of a change of circles' tests/drag.test.ts` with each.

| Change | Before | Uploaded | After | Uploaded |
| --- | ---: | ---: | ---: | ---: |
| Nothing | 1.4–1.5 | 0 | 0.04–0.06 | 0 |
| Pan by a pixel | 1.4–1.5 | 342,222 bytes | 0.02–0.03 | 0 |
| Zoom by 0.01 | 1.2 | 282,828 bytes | 0.04–0.06 | 0 |
| Move a point | 1.4–1.5 | 52 bytes | 0.04–0.06 | 12 bytes |
| A color of a `match` | 1.5 | 336,908 bytes | 0.06–0.09 | 64 bytes |
| One radius for all | 1.4 | 344,119 bytes | 0.04–0.06 | 64 bytes |
| Hover by `feature-state` | 11.0–11.1 | 52 bytes | 0.12–0.14 | 64 bytes |

Part of the gain after a pan, a zoom or a new radius is that the hits now [wait until someone asks](#later-hits), while the pixel path builds them with every frame. The first frame uploads more, 980 KB instead of 344 KB, or 1.9 MB instead of 344 KB if the radius depends on the feature, because it includes the points of each tile outside the view. The GPU was idle 0.8–1.3 ms after the submission, compared with 0.8–1.1 ms before. With 2,000 points preparing a frame took 0.03–0.07 ms instead of 0.06–0.30 ms.

## Mismatches

| Core today | What the prototype did | Suggested next step |
| --- | --- | --- |
| **An edit discarded the tile's bucket.** Nothing said which features changed. | Solved for fills and lines in source order: buckets are patched and report changes by revision. | Do the same for sorted layers, and for features that join or leave. |
| **A paint edit discarded geometry** when colors vary by feature. | Solved for fills and lines: the bucket stays unless the edit needs other data or changes its shape. Classes avoid evaluating discrete colors again, and the stroke of a line is apart from its color. | Classify numbers like colors, so that a `match` of widths uploads a few values. Keep the opacity apart from the colors, so that it does not evaluate an `interpolate`. |
| **Hits belong to a camera.** They are stored in output pixels. | An edit replaces only its own hits. A pan and a new width leave the hits for later, with the mechanism of the CPU path. | Offer `change` in the session as the usual way to edit. Store hits by tile if the first question after a pan is too slow. |
| **A frame assumes that its predecessor was consumed.** Skipping one is harmless when pixels are complete, but not when a frame is a difference. | The executor keeps every prepared frame and applies skipped ones before the next. | Put a revision on uploads and let the consumer acknowledge it, so that a lost device or a long queue leads to a full upload. |
| **Retained buffers and prepared frames conflict.** Uploading early would redraw the old frame with new geometry while its hits stayed old. | Uploads wait until presentation. | Keep this rule in the session contract. Measure the cost of a large first upload. |
| **Triangles are built on demand behind `RefCell`, with `usize` indices and `f64` points relative to each polygon.** | Converts the changed features to `f32` positions and `u32` indices. | Leave the CPU format alone. |
| **Paint is evaluated while drawing.** | Keeps evaluated colors until the paint plan, or a zoom or state that it reads, changes. | Share this rule with the other layer types. |
| **A pan, a zoom or a moved label places all labels again.** | Uses the last placement again when nothing that it reads changed, and compares the labels that found room with those of the last frame, so that little is sent. A paint edit keeps the layout, and an edited point replaces only its own labels. Labels far from the view are left out. | Place again only around what moved. |
| **Glyphs and icons have no identity beyond their address.** | Holds each one that it sent, and shares quads by their content. | Give the glyph store and the sprite a number for each image. |
| **Thin lines have their own method on the CPU,** which differs from their triangles at some pixels of translucent open lines. | Compared with the triangles of the CPU. | Find the cause before comparing real styles. |
| **Tile clipping is a pixel mask.** | Uses scissor rectangles where they suffice, and otherwise a texture with the owner of each pixel. | Compare the cost with a stencil on weaker GPUs. |
| **Fill antialiasing is a one-pixel outline drawn after the interior,** on by default. | Solved for solid fills: the outline shares the vertices of the interior. | Cull the edges outside the view if the GPU time matters on weaker devices. |
| **Old tiles are evicted while rendering.** | An animated frame evicts them after its preparation. A single frame does not. | Move eviction to frame preparation. |

The retained CPU frame also collects dirty rectangles that this path never reads. Rendering on the CPU after GPU frames still matched a fresh render.
