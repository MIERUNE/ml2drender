---
type: Measurement
title: Raster windows in a projected CRS
status: stable
---

# Raster windows in a projected CRS

A prototype drew a raster from its bounds in the CRS of the output, as one image and as 512 px windows. It put every texel in place, returned the source unchanged at 1:1 and took about a quarter of the time of an `image` source. Windows showed no seams once each carried a few texels of its neighbors. This answers part of the windowed raster check of [source abstraction](../issues/source-abstraction.md#prototypes).

The prototype was built on `ac52ca31` and is not in the repository. It computes the texture coordinate of each output pixel from the affine map between pixels and CRS coordinates, without longitude, latitude or Web Mercator. It covers the CPU and flat views only.

## Setup

The raster has 4,096 × 4,096 texels in EPSG:6677, a transverse Mercator plane, and is centered 7,000 m west and 35,400 m south of its origin. Its channels hold sine waves 3 to 73 texels long, so the exact color at any position is known. Views are 1,024 × 1,024 px. Times are the fastest of 15 native renders, or of 9 for the windows, on macOS arm64 with other work running on the machine.

## Position and sharpness

Each view shows the top left corner of the raster. Three ways of drawing it are compared.

- **Corners.** An `image` source, which takes the longitude and latitude of four corners.
- **Mercator tiles.** The host resamples the raster into 256 px XYZ tiles with bilinear filtering. The renderer then resamples them into the projected view.
- **Window.** The prototype, given the bounds in EPSG:6677.

| Texel | Way | Largest error at 1:1, of 255 | Shift near the corner at 1:1, px | Shift near the corner at bearing 17°, px | Draw ms |
| ---: | --- | ---: | ---: | ---: | ---: |
| 0.2 m | Corners | 9.2 | 0.00 | 0.03 | 20.4–22.4 |
| 0.2 m | Mercator tiles | 95.0 | 0.00 | 0.00 | 10.8–10.9 |
| 0.2 m | Window | 0.5 | 0.00 | 0.00 | 5.4–5.9 |
| 10 m | Corners | 215.0 | 0.46 | 1.56 | 20.5–21.6 |
| 10 m | Mercator tiles | 61.3 | 0.00 | 0.00 | 8.3–8.7 |
| 10 m | Window | 0.5 | 0.00 | 0.00 | 5.4–5.9 |

Away from whole texels, all three blur the finest waves through bilinear filtering. There the window is no sharper than an `image` source that is in the right place.

An `image` source misplaces the raster because a rectangle in the CRS is not a rectangle in Web Mercator. Four corners and a projective map leave an error inside it. The table gives the largest error for a raster 4,096 texels wide. It was calculated with pyproj at 65 × 65 points, not measured.

| Width in EPSG:6677 | Largest shift, px | Largest shift, m |
| ---: | ---: | ---: |
| 2 km | 0.2 | 0.1 |
| 8 km | 0.9 | 1.8 |
| 40 km | 4.6 | 45 |
| 200 km | 23 | 1,130 |

The error in meters grows with the square of the width. A host can keep it small today by cutting a raster into several `image` sources. Their seams were not tested.

## Windows side by side

The 10 m raster was cut into 512 px windows with 0, 1, 2 or 4 texels of padding from the neighbors, and compared with the same raster drawn in one piece. Colors are compared after multiplying by opacity, because nearly transparent pixels hold no reliable color.

| Texels per pixel | No padding | 1 texel | 2 texels | 4 texels |
| ---: | ---: | ---: | ---: | ---: |
| 0.5 | 46 | 2 | 2 | 2 |
| 1 and 1.3 | 48 | 1 | 1 | 1 |
| 1.9 and 2.5 | 41 | Different throughout | 2 | 2 |
| 3.9 | 35 | Different throughout | Different throughout | 1 |

Each value is the largest difference of 255 levels at bearings 0° and 17°. The last row with 4 texels covers bearing 0° only. At 17° that view also shows the outer edge of the raster, where smaller mipmap levels end differently, by up to 27 levels.

- **Padding.** A smaller mipmap level halves the padding, and its texels line up with those of the neighbors only if the padding is a multiple of the reduction. A view that reads the second level needs 2 texels and one that reads the third needs 4.
- **Borders.** A pixel belongs to the window that holds its center. In 300 random half-transparent views no pixel was drawn twice or left out. Both windows were given the same `f64` for the border they share. Borders that differ by rounding were not tested.
- **No data.** Around a hole of transparent texels, none of 5,724 partly covered pixels was darker than the data.
- **Time.** A view with 4 to 64 windows took 5.1 to 6.3 ms, against 4.8 to 5.9 ms for one piece.

The Wasm module grew by 8,384 bytes, or 2,818 after `gzip -9`, before the relocation compression of `pnpm build:wasm`. No export reached the new code except through the existing render call. The 950 core tests passed, and the render tests showed no new failures.

## Not covered

Tilted views, WebGPU, elevation data, windows of different resolution next to each other while a view loads, and delivery through `needs` and `provide`.
