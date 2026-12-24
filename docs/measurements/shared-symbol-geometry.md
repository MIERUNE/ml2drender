---
type: Measurement
title: "Sharing line vertices and label quads"
status: stable
---

# Sharing line vertices and label quads

A long road can have many label anchors. Each used to copy the path and compute distances to every vertex. Placement measures distance in the projected view, so those stored distances had no readers. Each clipped path now occupies one range of signed 16-bit coordinate pairs, allocated at the first accepted anchor. Each anchor keeps its own segment.

The shaping cache lasts for one bucket. Its horizontal labels reuse their most recent quad slice when the rotation matches. A data-driven rotation can change between features, so those labels keep their positioned glyphs. For fixed rotation the bucket can release the glyph runs after producing the quads. Line count, text bounds and the text used for repeat suppression remain available. Feature paint, collision and fading stay per instance.

## Measurements

Compared with `2b1b1e3` on macOS arm64, Node 26.13.0, Rust 1.100.1 and Wasm SIMD. Each timing is the median of 61 alternating pairs of main-thread CPU times with tiles discarded between draws. The change is the median of paired time ratios. Each memory measurement comes from a separate run of that case alone and includes allocator slack in Wasm linear memory.

| Synthetic workload | Before (ms) | After (ms) | Change | Faster pairs | Peak MiB before | Peak MiB after |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 16 roads, 1,024 vertices each, 48 px spacing | 2.4 | 1.9 | −20.9% | 57/61 | 19.1 | 7.6 |
| 10,000 points, 97 names | 9.2 | 7.9 | −13.3% | 52/61 | 16.6 | 16.6 |
| 10,000 points, 10,000 names | 12.5 | 12.3 | −5.2% | 42/61 | 19.2 | 17.5 |

Only the two repeated-label workloads met the benchmark's consistency criterion. Bright and Basic showed no consistent timing change. A repeat of the Tokyo 512-label redraw benchmark moved from +7.3% over 61 pairs to +0.7% over 101 pairs, with 48 of the 101 pairs faster.

The [tile retention sweep](retained-buckets.md) below covers 340 XYZ tiles per row and style, from z14 to z17. All 6,120 images matched the baseline byte for byte. Peak linear memory fell in 11 of 18 series, held steady in five and rose in two. The increases were one Wasm page on Bright and three on Basic.

| Tile CSS px | DPR | Margin CSS px | Order | Bright before (MiB) | Bright after | Basic before (MiB) | Basic after |
| ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: |
| 256 | 1 | 0 | Default | 13.5000 | 13.1250 | 7.8750 | 7.8750 |
| 512 | 1 | 0 | Default | 14.6875 | 14.3125 | 8.6875 | 8.6875 |
| 1024 | 1 | 0 | Default | 17.1875 | 16.9375 | 14.3750 | 14.3750 |
| 256 | 2 | 0 | Default | 13.7500 | 13.5000 | 8.5000 | 8.6875 |
| 512 | 2 | 0 | Default | 18.7500 | 18.6250 | 13.4375 | 13.4375 |
| 256 | 2 | 64 | Default | 11.3125 | 10.7500 | 7.4375 | 6.5000 |
| 512 | 2 | 64 | Default | 16.2500 | 16.3125 | 11.5000 | 11.3750 |
| 512 | 1 | 0 | Reverse | 12.1875 | 12.0000 | 8.8125 | 8.6250 |
| 512 | 2 | 64 | Reverse | 17.0000 | 16.9375 | 12.8750 | 12.8750 |

## Reproduction

Build each revision with `cargo build --locked -p ml2drender-wasm --profile wasm --target wasm32-unknown-unknown`. Set `base` and `candidate` to their separate Wasm paths. Run the candidate's scripts with the render fixtures installed. For the memory table follow the tile size and traversal directions in [the previous measurement](retained-buckets.md#reproduction).

```sh
node scripts/bench.ts "base=.:$base" "new=.:$candidate" --paired --thread-cpu \
  --samples 61 --retry-samples 0 --report-only \
  --filter '^(bright z14|bright z15|bright z16.5 bearing 17°|basic z15|GeoJSON repeated line labels|GeoJSON 10k labels|GeoJSON 10k unique labels|Tokyo 512 Japanese labels|GeoJSON 1024 icons|Tokyo 512 Japanese labels \(reuse\)|bright z14, cold start|GeoJSON 10k labels, 4 tiles \(reuse\))$'
for label in 'repeated line labels' '10k labels' '10k unique labels'
do
  node scripts/bench.ts "base=.:$base" "new=.:$candidate" --paired --thread-cpu \
    --samples 11 --retry-samples 0 --report-only --filter "^GeoJSON $label$"
done
node scripts/compare-wasm.ts "$base" "$candidate"
```
