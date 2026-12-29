---
type: Measurement
title: "Thin lines with `line-offset`, 2026-12-28"
status: stable
---

# Thin lines with `line-offset`, 2026-12-28

Thin solid lines with a `line-offset` used to be tessellated and drawn triangle by triangle. In Mercator views they now use the segment painter of `render/line_segment.rs`, which moves the projected points sideways along normals rounded to 1/63, as the GL JS shader reads them. Corners keep the shape of the line before the shift. A segment whose end cuts cross inside the stroke is drawn as the two triangles of GL JS. Dashed, wide and projected offset lines are drawn as before.

## Results

Median CPU time of `renderView` in Node on an Apple silicon Mac, Wasm build. The three builds alternated in one process. "Before" is `89cae385`, "first version" is `715af4cc`, which neither rounded the normals nor drew crossed cuts as triangles.

| Map | Before | First version | Now |
| --- | ---: | ---: | ---: |
| Nepal, redraw | 5.09 ms | 2.79 ms | 2.98 ms |
| Nepal, fresh | 8.93 ms | 4.47 ms | 4.69 ms |
| Norway, redraw | 0.56 ms | 0.41 ms | 0.44 ms |
| Norway, fresh | 2.10 ms | 1.80 ms | 1.82 ms |
| San Francisco, fresh | 5.84 ms | 5.61 ms | 5.58 ms |
| Bangkok, fresh | 7.31 ms | 7.20 ms | 7.18 ms |
| Uruguay, fresh | 2.61 ms | 2.60 ms | 2.60 ms |

"Redraw" moves the camera by a fraction of a pixel and keeps the decoded tiles. "Fresh" uses `ttlMs: 0`.

## Pixels

Largest change of a color channel from the tessellated line, and pixels over the threshold of the render tests against GL JS:

| Test | Largest change, first version | Now | Pixels before | First version | Now |
| --- | ---: | ---: | ---: | ---: | ---: |
| `real-world/nepal` | 75 | 2 | 0 | 2 | 0 |
| `real-world/norway` | 77 | 30 | 8 | 8 | 7 |
| `real-world/bangkok` | 71 | 90 | 7 | 8 | 8 |
| `line-offset/function` | | | 12 | 17 | 12 |
| `line-offset/literal` | | | 11 | 12 | 11 |
| `line-offset/sharp-corners-bevel` | 227 | 111 | 0 | 8 | 0 |
| `line-offset/sharp-corners-miter-limit` | 227 | 111 | 2 | 4 | 2 |

Rounding the points alone was not enough. The rounding also turns the segments and the cuts at line ends slightly, which decides whether a pixel center on the edge is covered. About 2% of the offset segments in Nepal have cuts that cross inside the stroke. The quad of GL JS is twisted there, and the strip between the cuts left pixels out.

## Reproduction

Build `ml2drender-wasm` with `--profile wasm` before and after the change, and render `tests/real-world/<map>/style.json` from the render fixtures with both modules. Alternate the builds, moving the center by about 1e-5 degrees each frame, since an unchanged view returns the retained frame. Drop the first five frames and take the median. `scripts/compare-wasm.ts --allow-diff` lists the largest changes, and the render tests count the pixels against GL JS.
