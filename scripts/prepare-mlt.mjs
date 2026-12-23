// Convert the pinned upstream MLT fixtures for the CLI's MVT input. Use the
// same layer/feature interface as GL JS's vector_tile_mlt.ts. No reference
// images, styles or unrelated MVT fixtures participate in the conversion.
import { globSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, join } from 'node:path';

// These package versions target bundlers and omit .js on relative imports.
const hooks = registerHooks({
  resolve(specifier, context, next) {
    if (specifier.startsWith('.') && !specifier.endsWith('.js') &&
        /\/@maplibre\/(mlt|vt-pbf)\/dist\//.test(context.parentURL)) {
      return next(specifier + '.js', context);
    }
    return next(specifier, context);
  },
});
const { decodeTile, GEOMETRY_TYPE: g } = await import('@maplibre/mlt');
const { fromVectorTileJs } = await import('@maplibre/vt-pbf');
hooks.deregister();

const types = new Map([
  [g.POINT, 1], [g.MULTIPOINT, 1],
  [g.LINESTRING, 2], [g.MULTILINESTRING, 2],
  [g.POLYGON, 3], [g.MULTIPOLYGON, 3],
]);

function convert(bytes) {
  const layers = Object.create(null);
  for (const table of decodeTile(new Uint8Array(bytes))) {
    const { name, extent } = table;
    const features = table.getFeatures();
    layers[name] = {
      name, extent, version: 2, length: features.length,
      feature(i) {
        const { id, properties, geometry } = features[i];
        const type = types.get(geometry.type);
        if (!type) throw new Error(`Unsupported geometry in ${name} at ${i}`);
        const props = Object.entries(properties).map(([key, value]) =>
          [key, typeof value === 'bigint' ? Number(value) : value]);
        return {
          type, extent, id: id == null ? undefined : Number(id),
          properties: Object.fromEntries(props),
          loadGeometry: () => geometry.coordinates,
        };
      },
    };
  }
  return fromVectorTileJs({ layers });
}

const root = join(import.meta.dirname, '../fixtures/render/assets/tiles');
const files = globSync('mlt*/**/*.mlt', { cwd: root });
if (!files.length) throw new Error('Missing MLT tiles. Run pnpm fixtures first.');
for (const file of files) {
  const dest = join(root, 'converted', file + '.mvt');
  mkdirSync(dirname(dest), { recursive: true });
  writeFileSync(dest, convert(readFileSync(join(root, file))));
}
console.log(`Prepared ${files.length} MLT fixtures for the render tests.`);
