# Globe horizon outline

Base commit `1d850c9`, fixtures at MapLibre GL JS `e99b5ba` (`scripts/fetch-fixtures.sh`). MapLibre GL JS draws the globe's backgrounds and
rasters as flat triangles between vertices on the sphere, cut at the horizon
plane. The outline is a polygon just inside the horizon's circle, and its
edge has no anti-aliasing. Drawing up to the circle itself covered up to
100 more pixels of a 512 pixel square view than GL JS, which alone exceeds
the 65 pixels a render test allows.

Up to zoom 2 the mesh has 128 quads around the world on every tile zoom
(`granularitySettingsGlobe.tile`), each split along its north-east to
south-west diagonal, with a fan to each pole. Pixels outside the outline of
that mesh are now off the map. From zoom 3 GL JS covers the horizon with
coarser tiles than the center. That is not reproduced, and the circle is
kept there. Fills and lines have their own subdivision in GL JS. They are
cut at the same outline here.

## Results

`pnpm test:render` on both revisions with the same fixtures:

| | Pass | Fail | Skip |
|---|---:|---:|---:|
| `1d850c9` | 1,151 | 30 | 696 |
| This change | 1,162 | 19 | 696 |

The 11 tests that now pass are globe views: `fill-layer-opacity/globe`,
`line-layer-opacity/globe`, five under `projection/globe/antimeridian-overdraw`,
`fill-planet-pole`, `fill-planet-tiles` and both `text-variable-anchor` cases.
No test changed from pass to fail. 37 recorded hashes changed, all of globe
views. The 11 projected snapshots are unchanged.

`projection/globe/text-variable-anchor/base` (zoom 2, 512 pixels square) has
180,444 covered pixels in the GL JS image. The circle holds 180,544 pixel
centers. The mesh outline gives 180,444 with no pixel different. In
`projection/globe/background` and `heatmap` 8 pixels within 0.005 pixels of
the outline still differ.

The 10 globe tests that still fail are not limited by the outline:
`antimeridian-overdraw/geojson-crossing-z0`, `geojson-crossing-z3`,
`vector-tiles-z0`, `wide-band-pole-view`, `background-pattern`,
`fill-planet-pole-top`, `icon-text-translate-viewport`,
`image-non-parallelogram`, `raster-planet` and `raster-pole`.

## Cost

The outline is built once per view when the horizon is in it. Background-only views on an Apple M-series CPU, native
release build, three runs each:

| View | Before ms | This change ms |
|---|---:|---:|
| Zoom 0, 512 square | 3.2 to 4.4 | 3.2 to 3.4 |
| Zoom 2, 512 square | 3.9 to 5.3 | 4.0 to 4.1 |
| Zoom 2, 512 square at 2x | 9.8 to 11.7 | 10.5 to 10.8 |

The difference is within the spread between runs. Views with other layers
and WASM builds were not measured.

## Step at zoom 3

The mesh outline is used below zoom 3 and the horizon's circle from there
on, so the outline moves outward at once when a view zooms through 3. A
background-only view 1920 by 1080, `b12f6a3`, compared pixel by pixel with
the circle at zoom 2.999 (at zoom 3 no pixel differs):

| Center latitude | Pixels inside the circle left bare, 1x | Farthest from the circle, 1x | Left bare, 2x | Farthest, 2x |
|---:|---:|---:|---:|---:|
| 0 | 264 | 0.23 px | 1,100 | 0.51 px |
| 20 | 464 | 0.38 px | 1,728 | 1.02 px |
| 25 | 358 | 0.30 px | 1,568 | 0.64 px |
| 30 | 472 | 0.30 px | 1,724 | 0.65 px |
| 45 | 556 | 0.42 px | 2,148 | 0.83 px |
| 60 | 700 | 0.56 px | 2,702 | 1.14 px |

Distances are in device pixels. No pixel outside the circle is covered at
any zoom. A 512 pixel square view centered on the equator has the horizon
outside it from about zoom 2.8, so the step is not in it.
