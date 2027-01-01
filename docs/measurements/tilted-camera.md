---
type: Measurement
title: "CPU Mercator and globe views with shared camera pitch"
status: draft
---

# CPU Mercator and globe views with shared camera pitch

The experiment starts at `6fa20529` with [CPU building patterns](https://github.com/MIERUNE/ml2drender/pull/818) and the [WebGPU globe, terrain and marks](https://github.com/MIERUNE/ml2drender/pull/819) on main. Revision `0795117e` makes the same tilted projection available on the CPU and projects roof and wall triangles for drawing and picking. Revision `9cbb7eeb` adds per-feature building opacity and weighted shadows from [the CPU pitch experiment](https://github.com/MIERUNE/ml2drender/pull/832) (`df450726` and `cf5e87ca`).

## Integration boundary

Following [ADR 0009](../decisions/0009-pitched-views.md), tilted Mercator uses the globe projection with zero curvature. The experiment exposes `Renderer::set_pitch` before `needs` so existing Rust `View` literals still work. Map tiles stay level. Both direct and deferred CPU queries use the same clipped surfaces. The CPU skips buildings on a globe and does not draw terrain. The fixture runner skips pitch outside 0 to 60 degrees.

The renderer keeps the existing perspective building code. It does not require the separate `PitchedRenderer` or a second software pass over WebGPU meshes. The [software mesh experiment](https://github.com/MIERUNE/ml2drender/pull/830), [WebGPU PROJJSON changes](https://github.com/MIERUNE/ml2drender/pull/831) and [projected surface changes](https://github.com/MIERUNE/ml2drender/pull/833) are outside these measurements.

The CPU evaluates opacity alongside height and color. A fully transparent building takes no depth, receives no hit and contributes no ground occlusion or shadow. For a visible building the closest surface contributes its premultiplied sprite or color once. With mixed opacities each receiver uses the strongest shadow reaching it, including below an elevated span. A shared opacity still uses the existing height sweep. A full redraw with no buildings releases the layer's cached shadow strips.

## Results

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

The CPU library suite passed 952 tests and ignored two release benchmarks. All 23 selected tests with the GPU prototype enabled passed. The two suites overlap. These checks do not measure actual GPU output or interactive frame time.
