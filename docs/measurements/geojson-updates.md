---
type: Measurement
title: "Updating one point in an inline GeoJSON source"
status: stable
---

# Updating one point in an inline GeoJSON source

The [native example](https://github.com/MIERUNE/ml2drender/blob/b8b9f02dd619a5f69e3ce8ae1738e495489f1db0/crates/core/examples/geojson_updates.rs) moves one point in a 10,000-feature collection and then moves it back. It checks each image against a fresh renderer and verifies that only the second position produces the original pixels. The style has one circle layer. The view is the 512-pixel tile at 4/8/8.

## How the index changes

The [first edit](edit-in-place.md#first-edit) builds a lookup from feature ID to source row. Each renderer records only the rows it changes. When building a tile it merges those rows with the original geometry in source order, separately for each world copy. An empty replacement hides the previous geometry. A feature with null geometry keeps its place in the source.

The old and new bounds identify the affected tiles. A cached tile with row ordinals can be patched in place when the number of clipped features stays the same. Rebuilding a tile still scans the collection. A source filter or cluster can change membership outside the edited row, so these options disable incremental updates.

## Reproduction

Run from the repository root with Rust 1.100.1 and default features.

```sh
cargo run --locked --release -p ml2drender --example geojson_updates
cargo test --locked --release -p ml2drender --lib geojson
```

The example builds the JSON strings before timing. Each figure is the median of 31 wall-clock measurements following six warmups. The first update starts with a new renderer sharing a compiled style. The warm measurements alternate positions on the same handle. The comparison reparses the full one-source style and creates a fresh renderer every time. This includes style compilation and discards renderer caches. It does not isolate the cost of replacement in a retained source.

On macOS arm64 at `40b277b` plus the feature update implementation, the first edit included construction of the ID table. Later changes reused the same table and most of their cost came from rendering.

| Input | JSON bytes | First change, µs | Warm change, µs | Warm change and render, µs |
| --- | ---: | ---: | ---: | ---: |
| One feature | 144 | 977.4 | 1.5 | 172.2 |
| Full style | 1,081,471 | 7,751.7 | 8,095.6 | 8,183.7 |
