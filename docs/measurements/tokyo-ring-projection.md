---
type: Measurement
title: Reusing Mercator ring vertices for fill outlines
status: stable
---

# Reusing Mercator ring vertices for fill outlines

The interior and the antialiased outline visit the same visible polygons
in order. For shared paint in a single group, project straight into the
buffer the outline pass will read. Skip small buckets (under 256 polygons)
and clips whose bounds in tile space cover less than half a tile. Keep
the existing scratch path for the rest of a layer once another complete
polygon would exceed the remaining budget of 65,536 vertices (1 MiB).
The budget resets for each layer. No screen positions survive the draw.

## Tokyo tiles

On [eight z14 Tokyo tiles](tokyo-quad-scan.md#end-to-end-static-rendering)
with OpenFreeMap Bright and OpenStreetMap snapshot `20261227_080001_pt`,
the two building layers account for over 98% of the positions that could
be reused. Count the lengths of the ring buffers before the outline pass,
first collecting every visible ring in `Pass::All`, then using the limit.

| DPR | All eligible positions | Reused positions | Share |
| --- | ---: | ---: | ---: |
| 1 | 825,794 | 700,730 | 84.9% |
| 2 | 819,708 | 695,786 | 84.9% |

## Render time

| Backend | Layers | DPR 1 | DPR 2 |
| --- | --- | ---: | ---: |
| Wasm | Full map | -0.17% (11/21) | -0.49% (14/21) |
| Wasm | Background and fill | -2.16% (21/21) | -1.51% (19/21) |
| Native | Full map | -1.45% (16/21) | -1.07% (16/21) |
| Native | Background and fill | -3.52% (21/21) | -2.64% (21/21) |

Compare `eb366b57` (A) with the change (B) on macOS arm64, Rust 1.100.1.
Render 512 CSS pixels to RGBA with a fresh renderer and bucket retention
off. Supply resources from memory. The fill case keeps background and
fill layers and drops sprite and glyph URLs. Compare the warmup images
byte for byte. Exclude encoding and network access.

[Batch times](tokyo-ring-projection.csv) are means in milliseconds per
tile. Rotate the first tile and alternate ABBA and BAAB across tiles.
For each batch divide the sum of both B times by the sum of both A times
and subtract one. Report the median change and the number of faster
batches. Negative values mean a shorter render. Some runs overlapped
builds. Treat small differences cautiously.

Wasm uses the `wasm` profile with `--compress-relocations` and Node
26.13.0 thread CPU time. The second process reverses module load order,
DPR order and the initial draw order. Native measures elapsed time with
both implementations linked into one `native` profile executable.

## Wasm memory

Use a fresh Wasm instance per case and read linear memory size after
rendering the full map. The allocator and other live data affect the
page count. The 1 MiB limit applies only to the new vertex storage.

| Full map | Baseline | Unbounded copy | Bounded reuse |
| --- | ---: | ---: | ---: |
| DPR 1, max of 8 tiles | 20.00 MiB | 20.56 MiB | 20.00 MiB |
| DPR 2, max of 8 tiles | 24.56 MiB | 24.56 MiB | 24.56 MiB |
| 2048 × 2048 | 93.31 MiB | 113.75 MiB | 94.38 MiB |
| 4096 × 4096 | 177.69 MiB | 199.94 MiB | 178.62 MiB |

For the two larger images, center the view on the northwest corner of
14/14553/6451 at DPR 1. Use z14 for 2048 pixels and z15 for 4096 pixels.
The unbounded trial just enabled the existing projection copy for
Mercator. All three versions produced identical RGBA bytes in these cases.
