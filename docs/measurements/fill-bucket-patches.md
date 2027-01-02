---
type: Measurement
title: Replacing one polygon in a fill bucket
status: stable
---

# Replacing one polygon in a fill bucket

An edit used to discard the fill geometry of every tile it touched, so moving one corner of a parcel prepared all the others again. The renderer now [replaces the edited features in the bucket](../issues/spatial-invalidation.md#edits-inside-a-large-collection). This benchmark moves one corner of a parcel and draws the next frame.

## Results

The baseline is `d2aa7279`. Every parcel has 16 corners and shares one GeoJSON source and one fill layer with a constant color. The view is 512 × 512 at z14 and DPR 1, queries are enabled, and the retained frame repaints only the changed area. Times are native milliseconds on an Apple M4 Pro with Rust 1.100.1: the median of three runs, each the median of 42 or 82 edits. The two versions ran alternately.

| Parcels | In view | Update | Fill geometry | Update and draw |
| ---: | --- | ---: | ---: | ---: |
| 1,000 | All | 0.006 → 0.002 | 0.066 → 0.001 | 0.093 → 0.020 |
| 10,000 | All | 0.035 → 0.002 | 0.600 → 0.001 | 0.681 → 0.033 |
| 100,000 | All | 0.887 → 0.006 | 9.537 → 0.002 | 12.342 → 1.161 |
| 100,000 | About 1 in 400 | 0.005 → 0.002 | 0.045 → 0.000 | 0.068 → 0.019 |

No measured edit in these rows built a bucket. The last frame of each case had the same pixels as a new renderer, and a query around the edit gave the same result. At 100,000 parcels in view, the remaining millisecond still grows with the collection. Completing the query records after a frame takes about as long again (1.1 ms before, 1.0 ms after) and is not included in the table.

With 1,000 or 10,000 parcels and 1 in 400 in view, the tile has fewer than 256 features. It is not patched, and its small bucket is still rebuilt in 0.001 to 0.005 ms.

The first draw did not change beyond noise. The default Wasm module grew from 5,300,559 to 5,310,208 bytes (+0.18%), and from 1,931,918 to 1,936,275 bytes with gzip.

## Limits

These timings start inside the renderer. They leave out how the session [finds the change](edit-in-place.md) in a declared collection and the presentation of the frame. The browser was not measured.

In this version, the first edit of a source still rebuilt the buckets it touched, because tiles recorded where their features come from only after that. It [patches them too](browser-map-webgpu.md#the-first-edit) now. Edits that add or remove features, or move them in or out of a tile, [mostly patch them as well](browser-map-webgpu.md#other-edits). Edits without queries or feature-dependent paint still rebuild them, since such buckets keep no features to find.

## Reproduce

Use a disposable copy of each version. Apply `before.patch` to `d2aa7279` and `after.patch` to the revision that added this record. Compile [`bench.rs`](fill-bucket-patches/bench.rs) as a binary that depends on the copy's `crates/core` and on `serde_json` with `preserve_order` and `float_roundtrip`, using `opt-level = 3`, fat LTO and one codegen unit. Run the two binaries in turn with `MAP=1`. Without `MAP`, every frame is drawn in full as a tile. [`summary.csv`](fill-bucket-patches/summary.csv) holds the three runs of each version.
