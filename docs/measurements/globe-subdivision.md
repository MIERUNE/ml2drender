# Globe fill and line subdivision

Base: the globe outline change (`docs/measurements/globe-limb.md`) on
`c1843ca`, fixtures at MapLibre GL JS `e99b5ba`.

MapLibre GL JS splits a globe's fill rings and lines where they cross the
lines of a grid in the tile (`subdivideVertexLine`) and draws the pieces
straight. The grid has 128 cells a side for fills and 512 for lines at tile
zoom 0, halved each zoom down to 2 and 1 (`granularitySettingsGlobe`). The
render tests compare with those chords. Splitting by the projected bend
instead draws the curve more closely than GL JS where its grid is coarse,
and less closely where its grid is fine, and both differ from its images
along the edges.

On a globe, rings and lines are now split on the same grid, with the
crossings rounded as GL JS rounds them, and no further split for the bend.
The map's edge is still found on each piece. Other projected views keep the
adaptive split.

## Results

`pnpm test:render` on both revisions:

| | Pass | Fail | Skip |
|---|---:|---:|---:|
| Globe outline change | 1,162 | 19 | 696 |
| This change | 1,166 | 15 | 696 |

Four globe tests now pass:

| Test | Before | After | Allowed |
|---|---:|---:|---:|
| `antimeridian-overdraw/geojson-crossing-z0` | 0.00029 | 0.00025 | 0.00025 |
| `antimeridian-overdraw/geojson-crossing-z3` | 0.00027 | 0.00020 | 0.00025 |
| `antimeridian-overdraw/wide-band-pole-view` | 0.00027 | 0.00019 | 0.00025 |
| `fill-planet-pole-top` | 0.00061 | 0.00008 | 0.00025 |

`geojson-crossing-z0` passes at 0.000248, just under the limit.
`antimeridian-overdraw/vector-tiles-z0` improved from 0.00048 to 0.00034
and still fails. No test changed from pass to fail and no passing globe
test has a larger difference. 23 recorded hashes changed, all of globe
views. The 11 projected snapshots are unchanged.

The six globe tests that still fail: `vector-tiles-z0`,
`background-pattern`, `icon-text-translate-viewport`,
`image-non-parallelogram`, `raster-planet` and `raster-pole`.

Vertex counts and render time were not measured.
