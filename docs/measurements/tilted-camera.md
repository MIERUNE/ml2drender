---
type: Measurement
title: "CPU Mercator and globe views with shared camera pitch"
status: stable
---

# CPU Mercator and globe views with shared camera pitch

The experiment starts at `6fa20529` with [CPU building patterns](https://github.com/MIERUNE/ml2drender/pull/818) and the [WebGPU globe, terrain and marks](https://github.com/MIERUNE/ml2drender/pull/819) on main. Revision `0795117e` makes the same tilted projection available on the CPU and projects roof and wall triangles for drawing and picking. Revision `9cbb7eeb` adds per-feature building opacity and weighted shadows from [the CPU pitch experiment](https://github.com/MIERUNE/ml2drender/pull/832) (`df450726` and `cf5e87ca`).

## Combined camera and projection changes

Revision `bf887960` incorporates main through `39ba52f5`. It uses the per-feature opacity implementation from [#843](https://github.com/MIERUNE/ml2drender/pull/843), including its shared-opacity sweep and two-opacity tile optimization. The original standalone snapshot camera from #832 stays outside the renderer.

| Change | Integration |
| --- | --- |
| [#830](https://github.com/MIERUNE/ml2drender/pull/830) and [#840](https://github.com/MIERUNE/ml2drender/pull/840) | Ordinary Mercator snapshots use the same pitched renderer and picking as `set_pitch`. The [experimental mesh pass](../issues/software-perspective.md) handles terrain and elevated lines. WebGPU can request globe building sources. |
| [#831](https://github.com/MIERUNE/ml2drender/pull/831), [#833](https://github.com/MIERUNE/ml2drender/pull/833) and [#848](https://github.com/MIERUNE/ml2drender/pull/848) | The two backends share the projected image sampler from `3befc399`. The CPU can sample four pixels together. Explicit PROJJSON output still requires zero pitch and no terrain. |
| [#845](https://github.com/MIERUNE/ml2drender/pull/845) and [#847](https://github.com/MIERUNE/ml2drender/pull/847) | The browser suite checks paint edits. The integration takes the building mesh cache, shadow texture and projected roof fixes from `620d27f9`. |
| [#850](https://github.com/MIERUNE/ml2drender/pull/850) | The CPU building transform uses the requested camera longitude, like tile selection. Tests cover east and west bearings at 60 degrees and longitudes beyond a single world. |

The three fixture filters below had the same pass, fail and skip counts at `bf887960` as at `9cbb7eeb`. The only changed image metric in the reports was `fill-extrusion-opacity/property-function-pattern`, which went from four differing pixels to five and from RMSE 0.00599117 to 0.00603416. It still passes the upstream threshold. The integrated CPU run passed 92 selected tests. The GPU prototype run passed 173 selected Rust tests. These sets overlap.

```sh
cargo test --offline --locked -p ml2drender --lib --features cpu-extrusion -- screen::tests render::extrusion:: tests::globe:: tilted_buildings_and_tile_selection extrusion_only_attribution
cargo test --offline --locked -p ml2drender --lib --features gpu-prototype -- render::raster_layer:: software_perspective screen::tests gpu::camera::surface_tests tests::projected:: extrusion_only_attribution render::line::tests tilt globe opacity
```

## Original integration boundary at `9cbb7eeb`

Following [ADR 0009](../decisions/0009-pitched-views.md), tilted Mercator uses the globe projection with zero curvature. The experiment exposes `Renderer::set_pitch` before `needs` so existing Rust `View` literals still work. Map tiles stay level. Both direct and deferred CPU queries use the same clipped surfaces. The CPU skips buildings on a globe and does not draw terrain. The fixture runner skips pitch outside 0 to 60 degrees.

The renderer keeps the existing perspective building code. It does not require the separate `PitchedRenderer` or a second software pass over WebGPU meshes. The [software mesh experiment](https://github.com/MIERUNE/ml2drender/pull/830), [WebGPU PROJJSON changes](https://github.com/MIERUNE/ml2drender/pull/831) and [projected surface changes](https://github.com/MIERUNE/ml2drender/pull/833) are outside these measurements.

The CPU evaluates opacity alongside height and color. A fully transparent building takes no depth, receives no hit and contributes no ground occlusion or shadow. For a visible building the closest surface contributes its premultiplied sprite or color once. With mixed opacities each receiver uses the strongest shadow reaching it, including below an elevated span. A shared opacity still uses the existing height sweep. A full redraw with no buildings releases the layer's cached shadow strips.

## Original comparison

The table uses upstream pixelmatch limits. The pattern filter overlaps the wider extrusion filter.

| Fixture filter | Revision | Pass | Fail | Skip |
| --- | --- | ---: | ---: | ---: |
| `fill-extrusion` | `0795117e` | 71 | 7 | 14 |
| `fill-extrusion` | `9cbb7eeb` | 73 | 5 | 14 |
| `fill-extrusion-pattern` | `9cbb7eeb` | 9 | 0 | 0 |
| `projection/` | `9cbb7eeb` | 70 | 13 | 66 |

Only the two property-driven opacity cases changed in the extrusion report. Both now pass upstream. The stricter local defaults require zero differing pixels and HyAB RMSE at most 0.005.

| Case under `fill-extrusion-opacity/` | Pixels before | Pixels after | RMSE before | RMSE after |
| --- | ---: | ---: | ---: | ---: |
| `property-function` | 25,167 | 5 | 0.39131247 | 0.00600451 |
| `property-function-pattern` | 12,287 | 4 | 0.16122408 | 0.00599117 |

Five pitched extrusion cases still fail upstream, covering color, zoom-dependent opacity, two rounded corner cases and an east-wall gradient. Two pattern cases exceed the stricter local defaults (`@2x` at 33 pixels and `global-state` at 172). Projection failures include six within the existing baseline and seven additional globe cases involving label placement, planet fill, seams, the pole cap and circle translation. Reference images and thresholds were unchanged.

## Reproduction

The native debug build used MapLibre GL JS `e99b5baab06c25354812490f9565ebd97b0dd8cf` and demotiles `601ae60796ceceda2cbd2ed3d2ea92d17a84be4b` in `fixtures/render`. To get the before result, build the CLI at `0795117e` and run the wider extrusion filter. Run the following at `9cbb7eeb`. Each fixture command replaces the preceding report in `target/test-report/render`.

```sh
cargo test --offline --locked -p ml2drender --lib --features cpu-extrusion
cargo test --offline --locked -p ml2drender --lib --features gpu-prototype -- tilt opacity extrusion_patterns screen::tests gpu::tests::pitch projection::tests::globe_visible
cargo build --offline --locked -p ml2drender-cli
target/debug/ml2drender render-tests fill-extrusion
target/debug/ml2drender render-tests fill-extrusion-pattern
target/debug/ml2drender render-tests projection/
```

The CPU library suite passed 952 tests and ignored two release benchmarks. All 23 selected tests with the GPU prototype enabled passed. The two suites overlap. The original comparison did not measure GPU output or interactive frame time.
