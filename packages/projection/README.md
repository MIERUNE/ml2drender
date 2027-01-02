# @ml2d/projection

Coordinate reference systems for `@ml2d/render` and `@ml2d/render-node`. The `/epsg` entry point resolves an EPSG code offline. The package has no other entry point yet, is private to this workspace and is not published to npm. Neither renderer imports it. It has no runtime dependencies and makes no network requests.

```ts
import { epsg, epsgCodes } from '@ml2d/projection/epsg';

const tokyo = renderer.projected(epsg(6677));
const xy = tokyo.project([139.767, 35.681]);
const image = await tokyo.render({ bbox: [-10000, -40000, 0, -30000], size: 512 });

const utm = renderer.projected({
  ...epsg('EPSG:32654'),
  tileMatrixSet: { origin: [-2_000_000, 6_000_000], extentAtZoom0: 4_000_000 },
});
await utm.renderView({ center: [139.767, 35.681], zoom: 6, width: 800, height: 600 });
```

`epsg(code)` accepts a positive integer, its decimal string, or a string prefixed with `EPSG:` (case insensitive). It returns a fresh `{ name, projjson }` with the canonical name, for example `EPSG:32654`. Supply a tile grid separately for cameras and tiles. An EPSG code alone does not specify one.

`epsgCodes` lists the available codes in numeric order. The selection includes WGS 84 UTM zones 1–60 in both hemispheres, Japanese plane rectangular systems I–XIX, Web Mercator, WGS 84 geographic coordinates, and regional grids. Invalid input throws `TypeError`. A missing code throws `RangeError`. For other supported CRSs pass `{ projjson }` directly to the renderer.

As with manual PROJJSON, the renderer uses coordinates in east, north order, with no datum transformation. For example, coordinates for a local survey datum must already be in that datum. Only the horizontal component of a compound CRS is used.

## Data and development

The definitions come from the [EPSG Geodetic Parameter Dataset](https://epsg.org/) v13.108, © IOGP, exported as PROJJSON with PROJ 9.9.1. See the [EPSG terms of use](https://epsg.org/terms-of-use.html). The catalog does not include transformation grids.

The JS and [Rust](../../crates/epsg) builds read the same [PROJJSON files](../../crates/epsg/data), one per EPSG code. To add or change a definition, edit the corresponding file. For example, [6677.json](../../crates/epsg/data/6677.json) defines EPSG:6677. Both builds discover codes from the directory and check each file name against the CRS identifier.

Run `pnpm build` in this directory before using the package from a fresh checkout. It generates `src/catalog.ts` and compiles the package into `dist/`. Packing, testing and type checking run the build automatically. Lookup parses only the requested definition.

After building the WASM and Node renderers, run `pnpm test` here to compare all definitions with their sources and exercise both renderers. Ordinary builds and tests work offline without PROJ.

For a data update, `node generate.ts 6677` exports that code from a local `projinfo` and replaces its JSON file. Without arguments it refreshes all existing files. Review the resulting JSON changes and check the dataset version before committing.
