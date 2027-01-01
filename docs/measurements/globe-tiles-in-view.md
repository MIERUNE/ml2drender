---
type: Measurement
title: "Globe tiles in view"
status: stable
---

# Globe tiles in view

A globe took its tiles from the Mercator box around the visible ground. Once a pole is in view that box spans every longitude, so it also held tiles behind the horizon and beside the view. OpenFreeMap Liberty at 13.4° E, 52.52° N, z2.6, bearing 20° and 800 × 600 loaded 121 raster tiles (512 × 512 pixels, 1 MiB each once decoded) and ran out of the default 128 MiB of WASM memory.

`Warp::globe_shows` now drops the tiles that cannot be seen. The horizon and each edge of the view are planes through the globe. The farthest point of a tile along a plane's normal is a sinusoid of its longitude and then one of its latitude, so each test is exact, with 2 CSS pixels of room. A tile near a corner of the view can pass all five tests without being seen. MapLibre GL JS also tests tiles against the view and the horizon. During the transition to Mercator (from zoom 11) the box is still used.

Compared with b8246e09 (WASM, Node, medians of 10 first renders, a renderer each, local resources):

| View | Requests | Linear memory | CPU time |
| --- | ---: | ---: | ---: |
| Liberty z2.6, bearing 20° | 185 → 110 | 152.2 → 78.9 MiB | 212 → 154 ms |
| VersaTiles z3.6, bearing 20° | 40 → 31 | 19.3 → 19.1 MiB | no clear change |
| VersaTiles z6 | 17 → 17 | 17.9 → 17.9 MiB | no clear change |

The memory was measured with a higher limit. With the default limit the Liberty view now renders. 84 globe views of seven public styles (z1.3 to 5.5) and 198 other views are identical to before, and the 84 make 2,051 requests instead of 2,312. WASM gzip -9nc grew from 2,103,182 to 2,103,830 bytes (+648).

`globe_tiles_are_those_in_view` checks that the tile under each pixel of 30 views is kept, and that few others are.
