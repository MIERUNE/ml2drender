# Parcel editing and CPU print parity (EPSG:6677)

End-to-end verification of the ADR 0010 editing boundary and screen-to-print parity using only public `@ml2d/render` entry points (`packages/ml2drender/src/index.ts`).

## What it exercises

- `projectedBatches` carries parcel polygons directly in metres through editing and print. Label anchors and drag handles remain GeoJSON points in longitude and latitude.
- **Japanese Plane Rectangular CS IX (EPSG:6677)** parcels (`101-1`, `102-1`, `103-1`) with lot-number labels (`symbol` layer) and deterministic offline SDF glyphs (`loadGlyphs`).
- **Shared-vertex drag workflow**: grab corner shared by `parcel-101` and `parcel-102`, drag preview with overlay handles, pan mid-drag (`submitView`), snap to `parcel-103`, cancel, drag & snap again, commit as a single undo step, reject an invalid style edit, reject a stale-revision edit, undo, and redo.
- **ADR 0010 invariants after every step**:
  - Settled pixels and ordered `queryRenderedFeatures` hits match a fresh `MapSession` byte-for-byte.
  - Coordinates of untouched vertices remain IEEE 754 bit-identical to the source in EPSG:6677 metres.
  - Only public entry points are imported.
- **CPU print parity (96 / 300 / 600 dpi)** at 1:500 scale via independent `MapRenderer.projected(crs).renderView`:
  - 96 dpi matches the `MapSession` frame byte-for-byte.
  - 300 dpi (`pixelRatio: 3.125`) and 600 dpi (`pixelRatio: 6.25`) preserve fill geometry and parcel label placement in CSS coordinates.

## Run

After building Wasm (`pnpm build:wasm`):

```sh
node examples/parcels/tests/parcels.test.ts
node examples/parcels/tests/bench.ts
```
