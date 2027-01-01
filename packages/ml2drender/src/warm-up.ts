import type { StyleSpecification } from '@maplibre/maplibre-gl-style-spec';
import { type InitOptions, MapRenderer } from './index.ts';

const font = 'Warm up';
const text = 'Warm up';

/** A glyph PBF with a box for every letter. */
function glyphs(): Uint8Array<ArrayBuffer> {
  const field = (id: number, value: number | readonly number[]) => typeof value === 'number'
    ? [id << 3, value] : [id << 3 | 2, value.length & 127 | 128, value.length >> 7, ...value];
  const utf8 = (s: string) => [...s].map((c) => c.charCodeAt(0));
  // 8 × 10 px, plus the 3 px border of the format.
  const bitmap = Array.from({ length: 14 * 16 }, (_, i) => {
    const x = i % 14, y = Math.floor(i / 14);
    return 192 + 24 * Math.min(x - 3, 10 - x, y - 3, 12 - y, 2);
  });
  const glyph = (id: number) => [
    ...field(1, id), ...field(2, bitmap), ...field(3, 8), ...field(4, 10), ...field(5, 2), ...field(6, 1), ...field(7, 12),
  ];
  return Uint8Array.from(field(1, [
    ...field(1, utf8(font)), ...field(2, utf8('0-255')),
    ...[...new Set(utf8(text))].flatMap((id) => field(3, glyph(id))),
  ]));
}

/** What most street maps have: polygons with holes, roads, dashes, labels on points and along lines,
 * filters and widths by zoom. */
function streetMap(): StyleSpecification {
  const feature = (kind: string, type: string, coordinates: unknown) =>
    ({ type: 'Feature', properties: { kind, rank: 1, name: text }, geometry: { type, coordinates } });
  const symbol = { 'text-field': ['get', 'name'], 'text-font': [font], 'text-size': 12 };
  const halo = { 'text-halo-color': '#fff', 'text-halo-width': 1 };
  const layer = (id: string, type: string, kind: string, layout: object, paint: object) => ({
    id, type, source: 'map', layout, paint,
    filter: ['all', ['==', ['get', 'kind'], kind], ['match', ['get', 'rank'], [1, 2], true, false]],
  });
  return {
    version: 8,
    glyphs: 'warm-up:{fontstack}/{range}',
    sprite: 'warm-up:sprite',
    sources: {
      points: { type: 'vector', tiles: ['warm-up:mvt/{z}/{x}/{y}'], maxzoom: 0 },
      picture: { type: 'raster', tiles: ['warm-up:png/{z}/{x}/{y}'], maxzoom: 0 },
      map: { type: 'geojson', data: { type: 'FeatureCollection', features: [
        feature('area', 'Polygon', [
          [[-90, -60], [90, -60], [100, 40], [0, 70], [-90, -60]], [[0, -20], [20, -10], [20, 0], [0, -20]],
        ]),
        feature('road', 'LineString', [[-120, 0], [-40, 30], [60, 25], [120, -40]]),
        feature('place', 'Point', [0, -40]),
      ] } },
    },
    layers: [
      { id: 'picture', type: 'raster', source: 'picture' },
      { id: 'point', type: 'circle', source: 'points', 'source-layer': 'p' },
      { id: 'icon', type: 'symbol', source: 'points', 'source-layer': 'p', layout: { 'icon-image': 'dot' } },
      layer('area', 'fill', 'area', {}, { 'fill-color': '#abc', 'fill-opacity': 0.9 }),
      layer('border', 'line', 'area', {}, { 'line-color': '#00f', 'line-dasharray': [2, 2] }),
      layer('road', 'line', 'road', { 'line-cap': 'round', 'line-join': 'round' }, {
        'line-color': '#fa0', 'line-width': ['interpolate', ['exponential', 1.5], ['zoom'], 0, 2, 10, 20],
      }),
      layer('road-name', 'symbol', 'road', { ...symbol, 'symbol-placement': 'line' }, halo),
      layer('place', 'symbol', 'place', { ...symbol, 'text-anchor': 'top' }, halo),
    ],
  } as StyleSpecification;
}

/**
 * Draw a small built-in map and drop it, so that the first real draw is faster.
 *
 * JavaScript engines compile most WebAssembly functions when they are first called, which takes about
 * half of the time of the first draw in Chromium, Node.js and Cloudflare Workers. `warmUp` does not
 * reduce the total work. Call it while nothing waits for the CPU, such as at the start of a server
 * process or while a style is downloading. It makes no requests.
 *
 * @param options The `wasm` and `memoryLimit` that the renderers will use.
 */
export async function warmUp({ wasm, memoryLimit }: Pick<InitOptions, 'wasm' | 'memoryLimit'> = {}): Promise<void> {
  const pbf = glyphs();
  // MVT v2 layer "p", extent 4096, with a single MoveTo at (512, 512).
  const tile = Uint8Array.of(26, 16, 10, 1, 112, 18, 9, 24, 1, 34, 5, 9, 128, 8, 128, 8, 120, 2);
  // One opaque white pixel for both the raster tile and the sprite sheet.
  const png = Uint8Array.of(
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0,
    0, 1, 8, 6, 0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 11, 73, 68, 65, 84, 120, 156, 99,
    248, 15, 4, 0, 9, 251, 3, 253, 251, 94, 107, 43, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66,
    96, 130,
  );
  const sprite = new TextEncoder().encode('{"dot":{"x":0,"y":0,"width":1,"height":1,"pixelRatio":1}}');
  const renderer = await MapRenderer.init(streetMap(), {
    // The default positive TTL gives this throwaway renderer its own instance.
    wasm, memoryLimit, loadResource: async url => {
      if (url.startsWith('warm-up:mvt/')) return tile;
      if (url.startsWith('warm-up:png/') || url.endsWith('.png')) return png;
      if (url.endsWith('.json')) return sprite;
      return pbf;
    },
  });
  try {
    await (await renderer.renderTile({ z: 0, x: 0, y: 0, tileSize: 256 })).toPng();
  } finally {
    renderer.dispose();
  }
}
