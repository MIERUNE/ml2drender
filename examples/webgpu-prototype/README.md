# WebGPU rendering prototype

A bounded experiment that draws the layers of a style with WebGPU and carries an edit through upload, presentation and picking. Its purpose is to find where the renderer's data does not suit a second consumer. The code may be discarded. The frame format is private.

## Compare with the CPU renderer

Run `pnpm demo` from the repository root and choose **WebGPU · preview** in either pane. Choose **CPU · frames** in the other pane to compare the same style and camera. The URL remembers the choice with `a=webgpu` or `b=webgpu`. The demo builds a separate Wasm module for WebGPU and downloads it only when selected. Each rendering worker draws into an offscreen canvas. Frame times include command submission and omit the wait for GPU completion.

The preview supports flat Web Mercator views. Globe and projected views use CPU frames and restore WebGPU when you return to Web Mercator. An unavailable GPU or a failed initialization also falls back to CPU frames. Hover over the skipped layer count to see which layers the prototype omitted and why.

Each WebGPU pane lets Wasm memory grow on demand up to 512 MiB. A dense building layer can exceed the CPU default of 128 MiB while preparing a new set of vertices during a zoom. GPU buffers and JavaScript allocations are additional.

After `pnpm build:wasm` and `pnpm --filter demo-browser build`, run `pnpm --filter demo-browser test:gpu` for the offline comparison in Chrome.

## Standalone prototype

```sh
pnpm install
pnpm --filter demo-webgpu-prototype build:wasm
pnpm --filter demo-webgpu-prototype dev    # drag a corner of the blue parcel
pnpm --filter demo-webgpu-prototype test   # needs Chrome with WebGPU
```

`loadCore(url, memoryLimit)` lets Wasm memory grow up to 512 MiB by default. Pass a limit in bytes to override it. GPU buffers and JavaScript allocations have separate budgets.

## Buildings and terrain

With the dev server running, open [the terrain and buildings demo](buildings.html) at `/buildings.html`. Compare roof profiles at a fixed camera angle, change the ridge direction and rise, or adjust shadows and ambient occlusion (AO). The orange tower keeps a flat roof so you can compare rounded corners with the surrounding pitched roofs. Change bearing while tilted and point at a building, blue transit stop, road, river or parcel to identify it. The orange tower and the other blocks belong to separate layers. The scene uses synthetic GeoJSON and four synthetic elevation tiles.

The prototype evaluates height, base, wall and roof colors, opacity, translation and vertical gradient. Interactive frames use perspective with a single meter scale at the view center. Tile output uses an orthographic view so each tile does not introduce its own perspective.

The core sends each wall band as one 48-byte instance when both triangles can be reconstructed exactly. The vertex shader expands the six vertices in their original order to preserve multisample coverage. Picking uses the same triangles. Roof facets and wall fragments that cannot be packed each use one instance per triangle, with a degenerate second triangle on the GPU. This keeps the draw order and depth ties intact.

### Experimental extrusion styles

Set `fill-extrusion-roof-shape` in layout to `flat`, `skillion`, `gabled`, `hipped`, `half_hipped`, `pyramidal`, `mansard`, `gambrel`, `saltbox`, `round` or `dome`. The demo uses a feature property for mixed roofs. Layout also sets `fill-extrusion-roof-direction` in degrees clockwise from north and `fill-extrusion-rounded-corner-distance` in meters for flat roofs. With no explicit direction the longest outer edge determines the ridge orientation.

Paint sets `fill-extrusion-roof-color` and `fill-extrusion-roof-height`. The rise comes out of the total height and cannot extend below the base. An omitted rise defaults to a quarter of the shorter projected footprint span along the roof axes. A zero rise produces a flat top. The mesh splits footprint triangles at changes of slope and uses the same profile along walls, including courtyard edges. For `round` and `dome` the core computes vertex normals from the slope of the roof in meters. The GPU interpolates the resulting colors across the existing triangles. This smooths lighting without changing the silhouette, shadow geometry or picking. Pitched roofs with creases retain a constant normal per face. A dome uses an elliptical cap on a rounded footprint and tapers to all four edges on a rectangle. A profile spans each polygon's oriented bounds, so concave or clipped outlines can cut off the ridge or change the eaves.

Open **Building light and AO radii** in the demo to change the sun position, colors, intensity and contact distances. The root `light` controls direction, direct and ambient color and intensity, and `shadow-intensity`. Without a light the original flat roof and wall colors are preserved. Shadow strength is zero by default. The renderer projects roof and wall triangles onto the map at the building's base elevation, then drapes the result on the terrain. Shadows fall on the ground only. Terrain and neighboring buildings do not intercept the light.

Set `fill-extrusion-ambient-occlusion-wall-intensity` and `-wall-radius` to darken the ambient contribution near the foot of a wall. The corresponding `-ground-intensity` and `-ground-radius` add a contact band around grounded footprints. Both radii are in meters. This local approximation ignores nearby occluders. A shared R8 mask takes the maximum of ground AO and cast shadows so overlapping triangles never darken the same pixel twice. It costs one extra byte per device pixel when active. Neither effect adds a query target.

### Camera and elevation input

Set `View.pitch` in degrees from 0 (straight down) to 60. Set `View.bearing` in degrees clockwise from north. The camera targets the sampled ground elevation at the viewport center. A map-anchored light turns with the map. A viewport-anchored light keeps its screen azimuth. The prototype clips triangles at the near plane before perspective division. It uses the existing flat tile cover, so distant buildings beyond those tiles can be missing at high pitch.

```ts
core.setTerrain({
  bounds: [west, south, east, north],
  columns: 129, rows: 129,
  elevations, // Float32Array of 129 × 129 meters, northern row first
});
core.setView({ ...view, bearing: 30, pitch: 45 });
```

The host provides one decoded grid at a time. Bounds in degrees locate the outer sample centers. Samples are regularly spaced in Web Mercator. Each dimension accepts 2 to 257 samples. Call `core.setTerrain()` to remove the grid. The surface ends at the grid boundary and height lookups clamp to its edges. The host owns tile selection, fetching and decoding.

The executor keeps one indexed height grid on the GPU. Each sample holds two height differences, elevation and packed column and row numbers in 16 bytes. Each cell uses six 32-bit indices along the NW–SE diagonal. A 129 × 129 grid takes 659,472 bytes on first upload. A replacement of the same dimensions writes 266,256 bytes of vertices and reuses the indices. Camera motion updates grid uniforms and the list of visible index ranges. The executor releases both buffers when a frame removes the grid, changes dimensions or falls back to CPU projection.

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

For scenes with pitch or a height grid, use a solid background first, then ground layers (`fill`, `line`, `raster`, `hillshade`, `color-relief` and `heatmap`), then `fill-extrusion` layers. Check `executor.skipped` for unsupported combinations after presentation.

Circles, text and icons in a tilted or terrain view act as surface markings, including when listed after buildings. Their order relative to other ground features is preserved. The ground texture follows slopes, so symbols can foreshorten and become partially hidden. Placement and collisions use the flat view. Screen-facing labels and collision placement after occlusion remain open. Without a grid, a pitched view uses a plane at sea level.

The executor draws fills, outlines, road casings and dashes into a transparent RGBA8 texture in style order. It costs four bytes per device pixel (4 MiB at 1024 × 1024). At the visible terrain depth the shader reverses perspective and camera rotation to find the point to sample. The texture covers only the flat viewport. Ground outside this rectangle keeps its terrain color. Extending coverage at high pitch will need more map data.

The executor reuses the texture when only pitch or elevation changes. Building edits can also reuse it when they leave shadows and ground AO unchanged. It compares ground draw descriptions, including tile transforms, clips and dash parameters. Mesh writes and buffer resizes invalidate it even in frames that never reach the screen. Resizing the viewport or leaving the draped view releases the texture.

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

Pitch and terrain require a Mercator viewport. The same Wasm instance can also render orthographic extrusions on the CPU on flat Mercator maps and tiles. Extrusion patterns are unsupported. Heights and bases below zero clamp to ground level. The viewport stores north-up building vertices and ground effects. The shader rotates both and applies perspective to buildings. Changing pitch or bearing can reuse the buffers when coverage, lighting and geometry are stable. Viewport-anchored light can change baked shading and shadow direction on a turn. A change of center or zoom can also cause uploads. Orthographic tile output still uses CPU-projected roofs.

The core retains the last mesh of each visible building layer in a Mercator viewport. It checks footprint revisions and evaluated style values each frame. A new zoom, pixel ratio, footprint or baked surface value invalidates the mesh. When only the elevation grid changes, the core resamples the foundations and reuses parts of the mesh as described below. Changing the height of one building can still rebuild its whole layer. Each query index shares the immutable vertex buffer and keeps the camera of its own frame. It projects bounding boxes up front and clips the triangles of candidate buildings at query time. This can retain offscreen triangles until the last frame using them is released.

A pan can reuse a flat-roof layer when the contributing tiles and other mesh inputs stay the same. The core uses the midpoint of the tile bounds as the horizontal origin and stores heights in meters. The shader and picking code apply the new origin offset and the height scale at the current latitude. A fresh frame uses the same origin as a panned frame. Rounding can differ at edges compared with the earlier camera-relative representation.

The camera-relative path still handles terrain, cast shadows, ground AO, sloped roofs, rounded footprints and orthographic tiles. The core also uses that path when the tile bounds span more than 16,384 device pixels on either axis or their midpoint is farther than that from the camera center. This limits precision loss in the shader. A change in contributing tiles can rebuild the entire layer.

Each layer contributes its own shadows and ground AO to a single mask. Taking the maximum across layers avoids darkening overlaps twice. While the effects remain enabled, shadow intensity, ground AO intensity and ground AO radius are uniforms. Turning them off can remove geometry. Changing wall AO radius or switching wall AO on or off can split or merge wall triangles. [Positive intensity edits](#changing-wall-ao-intensity) can reuse the same mesh.

Run `node --test --test-name-pattern='panning flat buildings|terrain block|terrain reuses|a turn with pitch|4x MSAA|two layers share|roof styles|extrusions|building demo|foreground ridge|draped roads|ground lighting' tests/drag.test.ts` after building Wasm. The Chrome tests check all eleven profiles, edits to roof direction, rounded corners, AO and shadow state. They probe colors and IDs for overlapping translucent buildings in separate layers, changes to height and base, terrain occlusion, a courtyard, a tile seam and a hidden layer. The drape test also checks a paint edit in a skipped frame and a device pixel ratio change. [Core tests](../../crates/core/src/gpu/tests.rs) also put buildings between a fill, a line and circles that send only what changed, and compare vertices, colors, point hits and box hits with a new renderer after 100 random steps, half of which leave hits for later.

### Cost of camera and scene changes

Run `node measure-terrain.mjs` in this directory after building Wasm. The script opens the demo in Chrome and changes one slider per animation frame. It measures the synchronous input handler through command submission and counts bytes passed to `GPUQueue.writeBuffer`, including uniforms. Pass `--queue` to record a second time through `GPUQueue.onSubmittedWorkDone()`. Both timings exclude presentation.

The following pitch, terrain and shadow comparisons use the individual builds named below. They predate the integration of wall instances, pan reuse and 16-bit terrain indices. Run the same script with the current wall update build as the baseline to measure the combined effect.

#### Isolating pitch changes

Changing pitch still checks the evaluated style of each building. Height, base, opacity, wall and roof colors, and roof height can each be evaluated once per layer per frame when independent of the feature. During a transition, the starting value must also be independent of the feature. Roof shape and direction use each tile's overscaled zoom. The picking pass computes the tilt transform once per layer.

To measure this, build the prototype here and at `59af269e` with `pnpm --filter demo-webgpu-prototype build:wasm`. Run `node compare-terrain.mjs /path/to/59af269e/examples/webgpu-prototype --dense --pitch`. Omit `--dense` for 25 mixed roofs. For the reverse order, copy the comparison script into the earlier checkout and supply the newer checkout as its argument. Using `.` compares a build with itself. Chrome runs the page in a cross-origin isolated context for finer timer resolution. The two renderers alternate first position over 40 warm-up pairs and 200 measured pairs at 1024 × 1024. Pitch cycles from 30° to 49° with the same terrain and 17° bearing. Times include releasing the previous hits and end when the GPU queue completes, before presentation.

The table gives medians in milliseconds. Each cell compares `59af269e` with shared style evaluation, including the run hosted by the earlier build. The submission and completion columns are cumulative from the start of the edit.

| Buildings | Host | Wasm frame | Through submission | Through queue completion |
| ---: | --- | ---: | ---: | ---: |
| 1,024 | New | 2.305 → 1.635 | 2.610 → 1.935 | 5.110 → 3.668 |
| 1,024 | Earlier | 2.315 → 1.620 | 2.620 → 1.915 | 4.918 → 4.400 |
| 1,024 | New | 2.315 → 1.625 | 2.610 → 1.915 | 4.327 → 3.610 |
| 25 | New | 0.325 → 0.310 | 0.560 → 0.545 | 1.750 → 1.725 |

The dense scene saved 0.670–0.695 ms inside Wasm (29–30%). GPU wait varied under load, so the change in queue completion time is less predictable. Pitch edits uploaded no mesh data. Wasm linear memory after the dense sequence went from 50.4375 to 50 MiB. The prototype binary grew by 2,683 bytes or 1,227 bytes with `gzip -cn9`.

As a control, comparing `c80c0bbb` with `59af269e` using the same pitch script gave 2.285 → 2.300 ms in Wasm and 4.283 → 4.295 ms through queue completion. Comparing `59af269e` with itself gave 4.820 → 4.802 ms through completion. These measurements did not reproduce the earlier 0.10 ms difference or establish its cause. Comparing `c80c0bbb` directly with shared evaluation gave 2.310 → 1.640 ms in Wasm.

For correctness, run the comparison without `--pitch` for camera changes, then with `--hill` and `--wall` separately. Repeat with and without `--dense`. All 80 frame pairs at one and four samples per pixel matched `59af269e` exactly in RGBA and at all 81,920 hit probes. Two dense `--stages` runs also reduced the time from a new terrain grid to queue completion from 15.20 to 14.60 ms and from 14.70 to 13.95 ms. Both builds sent 4,189,342 mesh bytes in 468 writes per terrain edit.

#### Reusing building geometry when terrain changes

For each footprint the highest sample anchors the roof and the lowest can extend the walls down a slope. A flat roof retains its horizontal coordinates and packed colors. The core replaces its elevation in the new frame, rebuilds the walls and computes new picking bounds. It records the previous ranges per polygon because a change in slope can move the wall AO break past an eave, changing the number of vertices before the next roof.

Unclipped cast shadows and ground contacts depend on the footprint and style. When possible, the whole layer shares its previous effects buffer. A wall clipped at a tile edge can interpolate a below-ground foot with the top before shadow projection clamps the result to ground level. In that case the core rebuilds the affected polygon and copies the remaining shadow ranges in order. Sloped and curved roofs still use the original surface calculation. Tile renders keep the full build path.

Build `59af269e` and `c80c0bbb` separately with `pnpm --filter demo-webgpu-prototype build:wasm`. Run `node compare-terrain.mjs /path/to/baseline/examples/webgpu-prototype --dense --stages` here, omitting `--dense` for the smaller scene. The two renderers alternate in one Chrome tab at 1024 × 1024. Each operation has 10 warm-up pairs and 40 measured pairs. The memory columns report Wasm linear memory after each operation sequence, including earlier operations. GPU buffers and JavaScript heap are outside this count.

The dense scene contains 1,024 flat-roof buildings. Five runs used the new checkout as the host. Three reversed the comparison by running the same script in the baseline checkout with the new prototype as its argument. The table reports medians of run medians. The change column takes the median of each run's relative change to account for differing machine load.

| Stage | Before (ms) | After (ms) | Change |
| --- | ---: | ---: | ---: |
| Wasm frame | 19.20 | 15.25 | −20.8% |
| Grid ready to queue completion | 27.75 | 23.53 | −14.7% |
| Synthetic terrain generation through queue completion | 30.00 | 25.55 | −14.0% |

The time from grid ready to queue completion fell by 2.95–5.40 ms in all eight runs. With 25 mixed roofs, two runs saved 0.10 and 0.15 ms. The dense scene still issued 468 writes with 4,189,342 bytes of mesh data. Linear memory stayed at 50.4375 MiB for the dense scene and 5.9375 MiB for the mixed scene. The cache adds two ranges and a flag per polygon. Prototype Wasm grew by 2,135 bytes or 1,243 bytes with `gzip -cn9`.

Pitch-only edits showed a small slowdown. To isolate this case, run `--dense --edits` with the hill action omitted, 40 warm-up pairs and 200 measured pairs instead of 10 and 40. In both checkout orders the pitch median through queue completion rose by 0.10 ms (6.35 → 6.45 ms and 5.10 → 5.20 ms). The wall AO medians stayed equal. Both same-build controls using `.` as the comparison directory had equal pitch medians. Neither operation uploaded mesh data. A [follow-up measurement](#isolating-pitch-changes) separates view changes, Wasm frame preparation, copying, submission and queue wait.

Repeat the image checks with `--hill`, `--wall` and neither flag in place of `--stages` for both scene sizes. The 80 pairs at one and four samples matched at every pixel and at all 81,920 pick probes.

#### Keeping cast shadows independent of wall shading

A horizontal split lets ambient occlusion (AO) fade up a facade. On an unclipped viewport wall, the split projects onto the same two side edges of the cast shadow. Its strength is constant, so two triangles cover the shadow even when the wall needs four. This keeps a moving AO boundary out of the shadow buffer when terrain changes. Clipped geometry still uses the general path.

Build `c80c0bbb` and `6113bdef` separately with `pnpm --filter demo-webgpu-prototype build:wasm`. From this directory run `node compare-terrain.mjs /path/to/baseline/examples/webgpu-prototype --dense --stages`. Omit `--dense` for 25 buildings. Chrome alternates the two builds in one tab at 1024 × 1024 with 10 warm-up pairs and 40 measured pairs per operation. Both builds use the current demo's grid generator. The table gives the ranges of run medians for elevation edits. Each stage is timed independently. Queue completion excludes presentation.

| 1,024 buildings, three runs | Before | After |
| --- | ---: | ---: |
| Set terrain (ms) | 0.20 | 0.20 |
| Wasm frame (ms) | 24.35–24.50 | 22.30–22.40 |
| Copy frame and take hit index (ms) | 1.05–1.15 | 0.65–0.70 |
| Prepare and submit (ms) | 4.90–5.00 | 3.00–3.10 |
| Wait for the queue (ms) | 5.70–6.15 | 4.90–5.30 |
| Grid ready to queue completion (ms) | 35.40–36.90 | 29.85–31.60 |
| Buffer writes | 1,521 | 468 |
| GPU payload excluding uniforms (bytes) | 7,194,080 | 4,189,342 |
| Frame including header (bytes) | 7,317,490 | 4,232,516 |

With 25 buildings, two runs measured 4.60–4.70 → 4.50–4.55 ms from grid ready to queue completion. Pitch and wall intensity updates sent zero mesh bytes in both scenes. The machine was under higher load than in the earlier batching experiment. Compare paired builds within this run.

The demo now fills typed arrays directly for both the synthetic tiles and the stitched grid. Grid generation took 2.05–2.10 ms in the dense runs. A separate control measured 5.90 ms with the old generator. To repeat the control, copy this comparison script into the baseline prototype directory and run it there with `.` as the baseline and the same flags. This time includes synthesizing 65,536 elevations, which a host with decoded tiles can skip.

For image checks replace `--stages` with `--hill`, `--wall` or no edit flag in each scene. At one and four samples, 80 frame pairs matched at all 81,920 pick probes. Across those frames 96 pixels changed, at most seven in any frame. The largest channel difference was 64/255 and 33 pixels exceeded 8/255. A separate reference render with `core.setGlobalState({shadow: 0})` showed shadow contributions at every changed pixel in at least one build. Of these, 86 had a neighbor in the surrounding 3 × 3 square unaffected by cast shadows. The result is sensitive to shadow coverage at pixel centers.

#### Batching shadow writes on terrain updates

A terrain change often leaves four unchanged vertices between shadow updates. When a 16-byte vertex buffer has more than 32 changed runs, the encoder resends up to four intervening vertices (64 bytes) per gap. This saves one JSON write record and one GPU queue call per merged gap. Small edits keep the three-vertex limit. The buffer allocation and shader stay the same.

Build `6113bdef` and `bce279e7` in separate target directories with `pnpm --filter demo-webgpu-prototype build:wasm`. Run `node compare-terrain.mjs /path/to/baseline/examples/webgpu-prototype --dense --edits` from this directory. Omit `--dense` for 25 buildings. In Chrome on Apple Metal, each run alternated the two renderers for 10 warm-ups and 40 measured pairs per operation at 1024 × 1024. These are ranges of medians across three dense runs and two small runs. Timing includes generating elevations and ends at GPU queue completion, before presentation.

| Buildings | Terrain update (ms) | Buffer writes | GPU payload (bytes) | Wasm frame including header (bytes) |
| ---: | ---: | ---: | ---: | ---: |
| 1,024 | 41.05–42.60 → 23.30–23.45 | 16,384 → 1,521 | 6,237,450 → 7,194,080 | 7,486,156 → 7,317,490 |
| 25 | 6.80–7.10 → 6.40–6.50 | 352.5 → 76.5 | 464,554 → 482,294 | 497,882 → 495,334 |

The smaller header more than offset the extra payload at the Wasm boundary. GPU payload excludes uniforms. Pitch and wall intensity edits still sent zero mesh bytes and their median queue times changed by at most 0.10 ms. Prototype Wasm grew by 23 bytes with `gzip -cn9`.

For the same two scenes, replace `--edits` with `--hill`, `--wall` or no edit flag to compare elevation, intensity and camera changes at one and four samples. All 81,920 ordered point queries matched across 80 frame pairs. The first dense terrain run at four samples showed a one-level channel difference at two pixels in each of two frames. Neither of two repeats reproduced it. The cause remains open. A separate byte comparison replayed each frame’s vertex writes on both sides for the six dense elevation steps, heights 42 through 61, then 60. The terrain grid and both layers’ building, wall color and effect buffers matched after each step (189 comparisons).

#### Wall instances

Build the prototype Wasm at `7bb88b8f` and in a checkout of `2ced8b0c`. From this directory run `node compare-terrain.mjs /path/to/previous/examples/webgpu-prototype` with and without `--dense`. Each checkout uses its own executor. The first frame sent 106,848 bytes of building geometry for the 25 mixed roofs (previously 151,296) and 2,301,888 bytes for the 1,024 flat roofs (previously 3,859,968). These counts exclude ground effects and uniforms. Across both scenes, six camera poses and one and four samples, all 25,165,824 pixels and 24,576 ordered query results matched.

#### Changing wall AO intensity

For viewport layers with a positive wall AO radius and intensity, the vertex shader interpolates between colors at zero and full intensity. The layer intensity fits in the existing view uniform. Only the color pass reads the extra buffer. Tile output and lights that could saturate a wall color before interpolation keep CPU shading. Setting intensity to zero removes the extra buffer.

The full-intensity buffer adds four bytes per stored row in both the cached mesh and its GPU copy, including roof vertices. A packed wall uses three rows for its two triangles. The color pass reads the bottom, upper-right and upper-left colors in the same order as the position records. The depth pass and hit testing only need the positions.

The following measurements predate the integration of packed walls and pan reuse. At 1,024 buildings the initial building upload rose from 3,859,968 to 4,824,960 bytes. Regenerating terrain also rebuilds both colors. The complete change including wall vertex reuse and frame encoding added 7,808 bytes to the prototype Wasm (2,644 with `gzip -cn9`) relative to `4c5530e2`.

The frame writer collects four-byte words, moves the write list into the JSON header and reserves the final byte count before copying. For single-word buffers with more than 32 changed runs it merges writes across gaps of up to 128 bytes. This can resend unchanged colors. Byte offsets and lengths in the frame format stay the same.

For the original AO comparison, build `bce279e7` and `4c5530e2` in separate target directories using `pnpm --filter demo-webgpu-prototype build:wasm`. From this directory run `node compare-terrain.mjs /path/to/baseline/examples/webgpu-prototype --dense --edits`. Omit `--dense` for 25 mixed roofs. Chrome alternates the two builds in one tab at 1024 × 1024. Each cell gives the range of run medians before and after the change (two runs, 10 warm-ups and 40 measured pairs per operation). Timings start at the edit and exclude presentation. Payload counts exclude per-frame uniforms. The wall edit changes both layers between 0.30 and 0.49. Terrain timing includes generating the elevation grid.

| Buildings | Edit | Through submission (ms) | Through GPU queue completion (ms) | Payload (bytes) |
| ---: | --- | ---: | ---: | ---: |
| 1,024 | Wall AO intensity | 29.80–30.80 → 3.10 | 46.45–47.50 → 4.55–4.90 | 971,352 → 0 |
| 1,024 | Terrain | 35.30–37.70 → 28.60–30.50 | 48.50–52.20 → 42.00–44.60 | 6,197,136 → 6,237,450 |
| 1,024 | Pitch | 2.80–3.00 → 2.80–3.00 | 4.60–4.70 → 4.50–4.70 | 0 → 0 |
| 25 | Wall AO intensity | 1.90 → 0.80 | 3.30–3.40 → 1.90 | 29,064 → 0 |
| 25 | Terrain | 5.30–5.60 → 5.30–5.40 | 7.10–7.80 → 7.20–7.80 | 462,528 → 464,554 |
| 25 | Pitch | 0.70 → 0.60–0.70 | 1.80 → 1.80 | 0 → 0 |

The first uniform implementation slowed terrain updates. Two additional paired runs with 1,024 buildings measured the final version against vertex reuse alone (`64fb9aa1`) and against uniforms before the frame writer changes (`83c815e7`). Terrain queue completion was 2.65–3.00 ms faster than vertex reuse alone and 4.50–5.25 ms faster than the first uniform version. The latter comparison recorded 16,826 → 16,384 buffer writes per terrain update with 11,544 extra payload bytes. The timings include all frame writer changes together.

For each scene, replace `--edits` with `--wall` to compare eight intensity changes or `--hill` for six elevation grids including reversals. Omit the edit flag for six camera poses. At one and four samples, all 81,920 ordered point queries matched across 80 frame pairs. Interpolating packed endpoints changed some pixels by at most one level per RGBA channel.

#### Rebuilding walls during edits

For a wall inside a tile, the viewport renderer projects both endpoints once and shades each height along the edge. Two triangles share a diagonal. A wall with an AO break has four triangles but only six distinct vertices. The renderer expands the packed vertices in the same order for the wall and its shadow. Tile output and walls that need clipping still use the triangle path. That vertex reuse step preserved the frame format and upload size.

To reproduce the original vertex reuse measurement, build the Wasm prototype at `64fb9aa1` and `c25a19c4` and use the comparison script at `64fb9aa1`. From this directory run `node compare-terrain.mjs /path/to/baseline/examples/webgpu-prototype --dense --edits`. Omit `--dense` for the 25-building scene. The two renderers share a Chrome tab and alternate which one runs first on each pair. The script measures 40 updates per build after 10 warm-ups for each operation. The terrain measurement includes synthesizing elevations. The wall control changes AO intensity on both building layers. Each measurement runs from the edit through submission or through GPU queue completion, excluding display latency.

Four runs with 1,024 flat roofs at 1024 × 1024 on Apple Metal gave the following differences between the two medians within each run. Positive numbers mean time saved.

| Operation | Through submission (ms saved) | Through queue completion (ms saved) |
| --- | ---: | ---: |
| Regenerate terrain | 3.40 to 4.25 | 2.35 to 5.10 |
| Wall AO intensity | 3.75 to 4.00 | 4.00 to 5.65 |
| Pitch only | 0 to 0.10 | −0.35 to 0.10 |

The pitch control reuses the mesh. Its median queue time changed by 0 ms in two runs. In a separate comparison of the baseline with itself, terrain queue times differed by 1.35 ms. With 25 mixed roofs, neither edit saved more than 0.30 ms through queue completion in two runs. The optimized prototype Wasm grew by 6,891 bytes (1,664 bytes with `gzip -cn9`).

For image and picking checks, repeat the commands without `--edits`. Both scenes matched the baseline for all six camera poses at one and four samples, including all ordered point queries.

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

`Renderer::gpu_frame` (Cargo feature `gpu-prototype`) returns draws, the bytes that changed and a hit index. [The executor](src/executor.ts) queues prepared frames. Presenting applies their writes in order, draws the newest one and switches the hits in the same synchronous step.

Each fill and line bucket has a revision and logs which features changed. The frame asks for the changes since the revision it last used, and reads only those features to update triangles, colors and hits. Asking does not clear the log, so a frame that fails loses nothing and several consumers can follow one bucket. A bucket that was built again has a new generation. The frame then compares a 64-bit hash for each feature and uploads those that differ.

Each feature has a class, and each class a color. With one opacity for the layer, a `match` or `step` on a property or the ID gives the classes, and a single color is one class. A new palette or opacity then uploads a few colors. Otherwise every feature is its own class. Feature states log which features changed too, so a hover evaluates only those.

The core keeps no copy of the geometry it sent, only each feature's place, hash, classes and values. A feature that outgrows its place is appended to spare room in the same buffers, with twice the room it needs. The tile is then drawn in pieces, so that the order stays the same. After 64 such features, or without spare room, the tile moves to new buffers.

A line has two channels, each with its own classes and values: the color with its opacity, and the stroke with the width, gap, offset and blur. The vertex shader applies the stroke to the center line, so neither channel changes a vertex. An edit of one channel does not evaluate the other, because the plan of an unedited channel outlives the edit.

The outline of a fill, which is on by default, needs no data of its own. One bit of a vertex says that an edge leads to the next one, and the shader reads both ends from the vertex buffer. Turning `fill-antialias` on or off therefore uploads nothing. The outline is one pixel wide and is drawn after the interiors of the whole layer. The fragment shader chooses its pixels with the formula of the CPU, instead of relying on how a backend draws lines. The interior of one opaque color hides the outline inside it, which a stencil buffer reproduces for up to 254 such layers. A `fill-outline-color` is a second channel, so the first one sends the tile again, and later ones only their colors.

A frame updates the hits of a layer when at most 256 features changed, and shares them when none did. When a layer needs all its hits again, as after a pan or a new width, the frame leaves them out. They are built when someone asks, or just before an edit changes what they were made of, so that they always describe their own frame. If the frame is replaced first, they are never built. Hits built late are kept, so the next edit updates them too.

A layer with `line-dasharray` has vertices of its own kind, with the distance along the line and how much an offset lengthens it, so that solid lines do not carry them. The pattern is the distance texture of the CPU, 256 bytes or 3,840 with round caps, and is sent once for all layers that use it. The line width at the integer zoom scales the dashes, and is a third channel. Setting or removing the dashes sends the tile again, while another pattern sends only itself. A pattern that differs by feature is refused. No layer of the styles below has one, but 72 of 475 have a width that does.

The CPU places labels, and again only when something that placement reads has changed. All layers share a sheet of glyph and icon pixels and a buffer of 56-byte quads. Each quad keeps all four rounded corners. A placement takes 24 bytes for the anchor relative to the tile, scale, paint index, cosine and sine. Point labels can share one placement across glyphs. Labels following a line use one placement per visible glyph. The shader samples upright rectangles at pixel centers and interpolates texture coordinates over two triangles for rotated quads. Equal paints share a 48-byte record. Each visible glyph uses 8 bytes to select a quad and a placement. The frame reuses unchanged records and releases unused places. The sheet starts over when it holds more than four times the live quads plus 16,384.

Circles are points in tile units, 12 bytes each, with a slot for each feature. The view maps them to pixels, so a pan, a zoom or a translation moves none of them. Their paint has channels like that of a line: the color, then the size, the soft edge and the start of the stroke, and the stroke's color if the layer sets a stroke width. The shader makes a quad for each point and applies the CPU's formulas. A tile sends all its points, also those outside the view, and a feature whose point lies in the tile's buffer keeps an empty slot, so that dragging it across a border replaces one slot in each tile.

Circles are still sent in pixels if `circle-sort-key` depends on the feature and the view has several tiles, because circles of one tile may then lie between those of another, or if the view is rotated. Each visible point then supplies one 52-byte instance with everything the shader needs, from the CPU renderer's own evaluation, ordering and culling. Every frame visits the points and builds the hits, a pan can change all instances, and a change in the visible count replaces the buffer.

Mercator views support rotation, raster imagery, hillshade, color relief, heatmaps, vector layers and extrusions. The executor lists omitted layers and their reasons in `skipped`. Extrusion patterns and collision boxes remain unsupported. Pitch and terrain require a Mercator viewport with the layer order described above. The demo has no automatic CPU fallback.


### Clipping, pictures and heatmaps

In a rotated view, or where tiles of several zooms meet, a scissor rectangle cannot separate the tiles. A pass then writes the number of the tile that owns each pixel into a texture, and shapes discard the pixels of others. `raster`, `hillshade` and `color-relief` layers send each tile image once, and their paint as a few numbers. The kernels of a heatmap are points with a slot for each feature, summed in a texture of a quarter of the size, as on the CPU.

### Patterns, gradients and dashes by feature

The sheet of the labels also holds the images of patterns, rows of dashes and the colors of gradients, so a layer needs one more buffer whatever its features choose. Each feature has a class that says where its image or dashes are. A change of `fill-pattern` to an image that is already there sends classes and no pixels. When most of the sheet is no longer used, a new one replaces it.

### Opacity and blending of whole layers

A layer with `*-layer-opacity` or `*-layer-blend` is drawn into a texture of its own and then put on the layers below. The formulas of [composite.ts](src/composite.ts) are those of the CPU. `normal`, `plus-lighter` and `screen` use fixed blending, and the others read a copy of what is below. A change of either property uploads nothing. The errors of one step that rounding leaves in the layers below can become two or three, and more with `color-burn`, which divides by the color of the layer.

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

Commit `aa4ef003`, measured above as after, still laid out all labels of a tile for one edited point. Now only the labels of the edited features are laid out again, and take the places of the old ones. The tile is still laid out again if a feature gains or loses a label, gets another `symbol-sort-key`, or was the only one that could make a flag of the whole tile true, for labels along lines, and while labels fade. Edits of every kind of point label matched a new renderer in pixels, places and flags. Milliseconds to apply a change among 100,000 points and draw it, before and after, in two alternating runs of 21 changes each.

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
| **Old tiles are evicted while rendering.** | Never evicts them, so a long session keeps growing. | Move eviction to frame preparation. |

The retained CPU frame also collects dirty rectangles that this path never reads. Rendering on the CPU after GPU frames still matched a fresh render.
