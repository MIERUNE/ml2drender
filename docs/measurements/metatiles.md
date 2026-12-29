---
type: Measurement
title: "Drawing several XYZ tiles as one image"
status: stable
---

# Drawing several XYZ tiles as one image

Tile servers often draw a block of tiles as one image, a metatile, and cut it up. `renderTile` can already do this: `{z: 14, tileSize: 1024}` covers the same area at the same scale as 4 × 4 tiles of 256 px at z16. The question is whether a separate API would pay off.

## Time

Wasm SIMD at `dbbde814`, Node 26.13.0, macOS arm64. Each sample creates a renderer, then draws all tiles of the block on it, either one by one or as one image. Values are median main-thread CPU milliseconds per tile over 11 samples, alternating the order. The total adds PNG encoding of each tile (0.08 to 1.05 ms) and, for the block, cutting it up in JavaScript. The styles are the GL JS fixtures `bright-v9` and `basic-v9` on the Berlin tiles. "No labels" is Bright without its symbol layers.

| Block | Bright: separate → block | Total | No labels, total | Basic, total |
| --- | ---: | ---: | ---: | ---: |
| z15, 4 × 4 of 256 px | 1.18 → 0.93 | −16% | −6% | −11% |
| z16, 4 × 4 of 256 px | 0.64 → 0.48 | −17% | −6% | −2% |
| z16, 8 × 8 of 256 px | 0.57 → 0.42 | −16% | −5% | +1% |
| z17, 8 × 8 of 256 px | 0.56 → 0.36 | −24% | −2% | +10% |
| z14, 2 × 2 of 512 px | 4.22 → 3.83 | −6% | −2% | 0% |
| z16, 4 × 4 of 512 px | 1.57 → 1.44 | −1% | +14% | +24% |

Blocks help 256 px tiles with many labels. For 512 px tiles and styles with few labels, cutting up the image and working on a larger buffer cost as much as they save, or more.

## Labels

Labels already join across the borders of separate tiles. A block chooses other labels, because fewer of them cross a border: 2.2% to 3.8% of the pixels of the Bright 256 px blocks differ. Do not mix blocks and separate tiles in one tile set. Without labels, up to 0.1% of the pixels differ.

## Where the time goes

A CPU profile of 64 tiles of 256 px at z17 takes 0.70 ms per tile, against 0.48 ms as one block. Most of the difference is label work. A tile keeps the labels of a whole tile on each side, nine times its own area, so that labels crossing a border are the same in both tiles.

| Work | Separate (µs per tile) | Block (µs per tile) |
| --- | ---: | ---: |
| `placement::place` | 29.8 | 4.1 |
| `BucketPlacer::place_box` | 24.5 | 1.9 |
| `BucketPlacer::place_symbol` | 8.8 | 2.5 |
| `CollisionIndex::insert` | 6.0 | 0.3 |
| `draw::draw_symbol` | 29.2 | 3.9 |
| `draw::collect_pass_items` | 10.2 | 3.6 |
| `Ctx::eval_context` | 15.2 | 2.0 |

## Skipping labels far from the tile

A label that lies entirely outside the tile is never seen, and it matters only if it can hide one that is. Going through the point labels backwards, placement now keeps those that can be seen and those whose collision boxes touch a kept one, and leaves out the rest. A label kept only for its collisions is not drawn. All labels are kept with feature queries, collision boxes, character cells, on a globe, and in a style with `line-center` labels. What can be seen is measured from the glyphs and icons, because they can lie far outside the collision box, for example with a negative letter spacing.

Main-thread instructions per 256 px tile, including one renderer setup per 16 tiles, before and after. Styles without skipped labels vary by up to 3% between runs.

| Tiles | Before (million) | After (million) | Change |
| --- | ---: | ---: | ---: |
| Bright, z15 | 18.8 | 18.7 | −1% |
| Bright, z17 | 11.7 | 10.6 | −9% |
| No labels, z17 | 5.6 | 5.7 | +1% |
| Basic, z16 | 5.6 | 5.6 | 0% |
| Basic, z17 | 3.7 | 3.6 | −3% |

CPU time agrees: 0.66 to 0.61 ms at z17, 1.83 to 1.75 ms for 512 px tiles at z16, and no measurable change at z15 or for Basic. At z17 a tile considers 313 point labels, of which about five lie inside. The Wasm module grows by 9 KB (3.5 KB compressed). The tiles are identical, also in the 4,352 tiles that `scripts/compare-wasm.ts` now draws of the render-test styles with labels.

## Reproduction

Fetch the fixtures with `scripts/fetch-fixtures.sh`. Serve `local://` from `fixtures/render/assets`, use the Berlin tile 14/8802/5374 (2 × 2 blocks also need its east and south neighbors), and substitute `Open Sans Semibold,Arial Unicode MS Bold` for the missing regular and italic stacks as `scripts/bench.ts` does. For a block of n × n tiles at zoom z, compare `renderTile({z: z - log2(n), x: X / n, y: Y / n, tileSize: n * size})` with the n² single tiles. Create a new renderer for each sample and read `process.threadCpuUsage()` around the draws. Leave out the first five of 16 samples. For the effect of skipping, draw 4 × 4 single tiles from the same corner with both builds. Count the instructions of a process with `/usr/bin/time -l` for 80 and for 200 rounds, each on a new renderer, and divide the difference by the tiles. Take the median of five runs.
