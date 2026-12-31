// `sourceFilters` of both packages. Run: node tests/source-filters.ts (the Node addon runs it from its render.ts)
import assert from 'node:assert/strict';
import type { StyleSpecification } from '@maplibre/maplibre-gl-style-spec';
import type { MapRenderer, InitOptions } from '../src/index.ts';
import type { MapSession } from '../src/session.ts';

type Options = Pick<InitOptions, 'sourceFilters' | 'cache'>;
interface Entry {
  init(style: StyleSpecification, options: Options): Promise<Pick<MapRenderer, 'renderView' | 'setStyle' | 'setFilter' | 'projected' | 'dispose'>>;
  createMapSession(options: Options): MapSession;
}

const year = ['global-state', 'year'];
const sourceFilters: any = {
  s: ['all',
    ['any', ['!', ['has', 'start']], ['<=', ['get', 'start'], year]],
    ['any', ['!', ['has', 'end']], ['>', ['get', 'end'], year]]],
  absent: false,
};
const lngs = [-60, -20, 20, 60];
const point = (i: number, properties: object) => ({
  type: 'Feature' as const, properties: { ...properties }, geometry: { type: 'Point' as const, coordinates: [lngs[i], 0] },
});
const style: StyleSpecification = {
  version: 8,
  state: { year: { default: 1850 } },
  sources: {
    s: { type: 'geojson', data: { type: 'FeatureCollection', features: [
      point(0, { class: 'a' }),
      point(1, { class: 'a', start: 1800, end: 1900 }),
      point(2, { class: 'b', start: 1800, end: 1900 }),
      point(3, { class: 'a', start: 1900 }),
    ] } },
  },
  layers: [
    { id: 'a', type: 'circle', source: 's', filter: ['==', 'class', 'a'], paint: { 'circle-color': '#f00' } },
    { id: 'b', type: 'circle', source: 's', filter: ['==', ['get', 'class'], 'b'], paint: { 'circle-color': '#f00' } },
  ],
};
const view = { center: [0, 0] as [number, number], zoom: 0, width: 256, height: 32 };
/** Indices of the points drawn. */
const drawn = ({ data }: { data: Uint8ClampedArray }) =>
  lngs.flatMap((lng, i) => data[(16 * 256 + Math.floor(128 + lng * 512 / 360)) * 4 + 3] ? [i] : []);

export async function checkSourceFilters({ init, createMapSession }: Entry): Promise<void> {
  for (const cache of [undefined, { ttlMs: 0 }, { reuseStyle: true }]) {
    const renderer = await init(style, { sourceFilters, cache });
    const at = async (year?: number) => drawn(await renderer.renderView(view, year ? { globalState: { year } } : undefined));
    assert.deepEqual([await at(), await at(1900), await at(1700), await at()], [[0, 1, 2], [0, 3], [0], [0, 1, 2]]);
    await renderer.setFilter('b', null);
    assert.deepEqual([await at(), await at(1900)], [[0, 1, 2], [0, 3]]);
    await renderer.setFilter('a', ['==', 'class', 'b']);
    await renderer.setFilter('b', false);
    assert.deepEqual([await at(), await at(1900)], [[2], []]);
    await renderer.setStyle({ ...style, layers: [style.layers[0]] });
    assert.deepEqual([await at(), await at(1900)], [[0, 1], [0, 3]]);
    renderer.dispose();
  }

  // The data and the style for GL JS are those given.
  const crs = {
    name: 'longlat',
    projjson: { type: 'GeographicCRS', datum: { ellipsoid: { semi_major_axis: 6378137, inverse_flattening: 298.257223563 } } },
    tileMatrixSet: { origin: [-180, 180] as [number, number], extentAtZoom0: 360 },
  };
  const plain = await init(style, {});
  const filtered = await init(style, { sourceFilters });
  assert.deepEqual(drawn(await plain.renderView(view)), [0, 1, 2, 3]);
  const exported = [plain, filtered].map((renderer) => renderer.projected(crs));
  const [a, b] = await Promise.all(exported.map((p) => p.getTile({ source: 's', z: 0, x: 0, y: 0 })));
  assert.deepEqual(a, b);
  const tiles = (source: string) => `t/${source}/{z}/{x}/{y}`;
  assert.deepEqual(filtered.projected(crs).toStyle({ tiles }), plain.projected(crs).toStyle({ tiles }));
  plain.dispose();
  filtered.dispose();

  // A vector style can keep its original JSON until the first edit or export.
  // Neither caller mutations nor the renderer's filter member belong in toStyle.
  const vector: StyleSpecification = {
    version: 8, sources: { s: { type: 'vector', tiles: [tiles('s')] } },
    layers: [{ id: 'dots', type: 'circle', source: 's', 'source-layer': 'points', paint: { 'circle-radius': 7 } }],
  };
  const lazy = await init(vector, { sourceFilters, cache: { ttlMs: 0 } });
  const expected = structuredClone(vector.layers);
  vector.layers[0].id = 'mutated';
  vector.layers.length = 0;
  delete vector.sources.s;
  const project = () => lazy.projected(crs).toStyle({ tiles });
  const first = project();
  assert.deepEqual(first.layers, expected);
  assert.ok(!Object.hasOwn(first, 'ml2drender:source-filters'));
  first.layers.length = 0;
  await lazy.setFilter('dots', ['has', 'start']);
  assert.deepEqual(project().layers, [{ ...expected[0], filter: ['has', 'start'] }]);
  lazy.dispose();

  const session = createMapSession({ sourceFilters });
  const frame = async (next: StyleSpecification, year: number) => {
    const outcome = await session.submit({ style: next, view, globalState: { year } });
    assert.ok(outcome.status === 'applied', JSON.stringify(outcome));
    return drawn((await session.render())!.image);
  };
  assert.deepEqual(await frame(style, 1850), [0, 1, 2]);
  assert.deepEqual(await frame({ ...style, layers: [{ ...style.layers[0], filter: ['has', 'start'] } as any] }, 1900), [3]);
  assert.deepEqual(await frame(style, 1900), [0, 3]);
  session.dispose();

  const render = async (options: any, s = style) => (await init(s, options)).renderView(view);
  await assert.rejects(render({ sourceFilters: [] }), TypeError);
  await assert.rejects(render({ sourceFilters: { s: ['unknown'] } }), /source "s"/);
  await assert.rejects(render({ sourceFilters: { s: ['<', ['pitch'], 10] } }), /pitch/);
  const legacy = { ...style, layers: [{ ...style.layers[0], filter: ['==', 'class', null] } as any] };
  assert.deepEqual(drawn(await render({ sourceFilters: { s: true } }, legacy)), drawn(await render({}, legacy)));
  assert.deepEqual(drawn(await render({ sourceFilters }, legacy)), []);
  assert.deepEqual(drawn(await render({ sourceFilters: { s: ['==', 'class', null] } })), []);
  console.log('ok: source filters');
}

if (import.meta.main) {
  const { readFileSync } = await import('node:fs');
  const { MapRenderer, createMapSession } = await import('../src/index.ts');
  const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
  await checkSourceFilters({
    init: (style, options) => MapRenderer.init(style, { ...options, wasm }),
    createMapSession: (options) => createMapSession({ ...options, wasm }),
  });
}
