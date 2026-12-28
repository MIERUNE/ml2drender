// `RenderedImage.attributions` of both packages. Run: node tests/attributions.ts (the Node addon runs it from its render.ts)
import assert from 'node:assert/strict';
import type { StyleSpecification } from '@maplibre/maplibre-gl-style-spec';
import type { MapRenderer, InitOptions } from '../src/index.ts';
import type { MapSession } from '../src/session.ts';

type Options = Pick<InitOptions, 'loadResource'>;
interface Entry {
  init(style: StyleSpecification, options: Options): Promise<Pick<MapRenderer, 'renderView' | 'dispose'>>;
  createMapSession(options: Options): MapSession;
}

const point = { type: 'Point' as const, coordinates: [0, 0] };
const style: StyleSpecification = {
  version: 8,
  sources: {
    points: { type: 'geojson', data: point, attribution: '<b>点</b>\n& more' },
    close: { type: 'geojson', data: point, attribution: 'close' },
    tiles: { type: 'raster', url: 'https://example.com/tiles.json' },
  },
  layers: [
    { id: 'tiles', type: 'raster', source: 'tiles' },
    { id: 'points', type: 'circle', source: 'points' },
    { id: 'close', type: 'circle', source: 'close', minzoom: 3 },
  ],
};
const loadResource = async (url: string) => url.endsWith('.json')
  ? new TextEncoder().encode(JSON.stringify({ tiles: ['https://example.com/{z}/{x}/{y}'], attribution: '© tiles' }))
  : null;
const view = { center: [0, 0] as [number, number], zoom: 1, width: 32, height: 32 };

export async function checkAttributions({ init, createMapSession }: Entry): Promise<void> {
  const renderer = await init(style, { loadResource });
  const at = async (zoom: number) => (await renderer.renderView({ ...view, zoom })).attributions;
  const both = ['© tiles', '<b>点</b>\n& more'];
  assert.deepEqual([await at(1), await at(3)], [both, [...both, 'close']]);
  renderer.dispose();

  const none = await init({ version: 8, sources: {}, layers: [] }, {});
  assert.deepEqual((await none.renderView(view)).attributions, []);
  none.dispose();

  const session = createMapSession({ loadResource });
  assert.equal((await session.submit({ style, view })).status, 'applied');
  let image = (await session.render())!.image;
  while (image.isLoading) image = (await session.render())!.image;
  assert.deepEqual(image.attributions, both);
  session.dispose();
  console.log('ok: attributions');
}

if (import.meta.main) {
  const { readFileSync } = await import('node:fs');
  const { MapRenderer, createMapSession } = await import('../src/index.ts');
  const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
  await checkAttributions({
    init: (style, options) => MapRenderer.init(style, { ...options, wasm }),
    createMapSession: (options) => createMapSession({ ...options, wasm }),
  });
}
