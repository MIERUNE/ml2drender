// Labelled points, with glyphs and icons that are computed here so that nothing is downloaded.
import { toLngLat, type Point } from './scene.ts';

export interface Label { type: 'Feature'; id: number; properties: { name: string; kind: number }; geometry: { type: 'Point'; coordinates: Point } }

export const label = (id: number, x: number, y: number, name = `No ${id}`): Label =>
  ({ type: 'Feature', id, properties: { name, kind: id % 3 }, geometry: { type: 'Point', coordinates: toLngLat(x, y) } });

/** Points over four times the width and height of the view. The first is at (x, y). */
export function points(count: number, x = 250, y = 260): Label[] {
  const side = Math.ceil(Math.sqrt(count));
  const step = 2048 / side;
  return Array.from({ length: count }, (_, i) => i === 0 ? label(1, x, y)
    : label(i + 1, (i % side) * step - 768 + (i * 7 % 5) / 5 * step, Math.floor(i / side) * step - 768 + (i * 3 % 7) / 7 * step));
}

/** Labels between two fills, so that their place in the order shows. */
export const labelStyle = (features: Label[], layout: object = {}, paint: object = {}) => {
  const square = (x: number, y: number, r: number) =>
    [[x - r, y - r], [x + r, y - r], [x + r, y + r], [x - r, y + r], [x - r, y - r]].map(([x, y]) => toLngLat(x!, y!));
  const area = (id: string, color: string, x: number) => ({
    id, type: 'fill', source: id, paint: { 'fill-antialias': false, 'fill-color': color, 'fill-opacity': 0.5 }, x,
  });
  const areas = [area('below', '#fc8', 150), area('above', '#8cf', 360)];
  return {
    version: 8,
    glyphs: '/{fontstack}/{range}',
    sources: {
      points: { type: 'geojson', data: { type: 'FeatureCollection', features } },
      ...Object.fromEntries(areas.map(({ id, x }) =>
        [id, { type: 'geojson', data: { type: 'Polygon', coordinates: [square(x, 256, 120)] } }])),
    },
    layers: [
      { id: 'background', type: 'background', paint: { 'background-color': '#f8f4f0' } },
      { ...areas[0]!, x: undefined },
      {
        id: 'labels', type: 'symbol', source: 'points',
        layout: {
          'text-field': ['get', 'name'], 'text-font': ['Shapes'], 'text-size': 13, 'text-anchor': 'top', 'text-offset': [0, 0.6],
          'icon-image': 'dot', ...layout,
        } as Record<string, unknown>,
        paint: {
          'text-color': ['match', ['get', 'kind'], 0, '#a00', 1, '#070', '#00a'], 'text-halo-color': '#fff', 'text-halo-width': 1, ...paint,
        } as Record<string, unknown>,
      },
      { ...areas[1]!, x: undefined },
    ],
  };
};

/** Distance to a shape that differs by character, in pixels of a box of w by h. */
function shape(code: number, x: number, y: number, w: number, h: number): number {
  const box = (cx: number, cy: number, rx: number, ry: number) => {
    const [dx, dy] = [Math.abs(x - cx) - rx, Math.abs(y - cy) - ry];
    return Math.hypot(Math.max(dx, 0), Math.max(dy, 0)) + Math.min(Math.max(dx, dy), 0);
  };
  const ring = Math.abs(Math.hypot((x - w / 2) * h / w, y - h / 2) - h / 2 + 1.5) - 1.5;
  const parts = [ring, box(1.5, h / 2, 1.5, h / 2), box(w / 2, 1.5, w / 2, 1.5), box(w / 2, h - 1.5, w / 2, 1.5), box(w - 1.5, h / 2, 1.5, h / 2)];
  const chosen = parts.filter((_, i) => (code + 1) >> i & 1);
  return Math.min(...(chosen.length ? chosen : parts));
}

/** A PBF of glyphs, whose distances have the scale of those that a style downloads. */
export function glyphs(codes: number[]): Uint8Array {
  const varint = (v: number) => {
    const out: number[] = [];
    for (; v > 127; v = Math.floor(v / 128)) out.push(v % 128 | 128);
    return [...out, v];
  };
  const bytes = (field: number, data: Iterable<number>) => { const d = [...data]; return [field << 3 | 2, ...varint(d.length), ...d]; };
  const number = (field: number, v: number) => [field << 3, ...varint(v)];
  const zigzag = (v: number) => v < 0 ? -2 * v - 1 : 2 * v;
  const glyph = (code: number) => {
    const [w, h] = [9 + code % 5, 17];
    const [bw, bh] = [w + 6, h + 6];
    const bitmap = Array.from({ length: bw * bh }, (_, i) => {
      const d = shape(code, i % bw + 0.5 - 3, Math.floor(i / bw) + 0.5 - 3, w, h);
      return Math.max(0, Math.min(255, Math.round(255 * (0.75 - d / 8))));
    });
    const space = code === 32;
    return [...number(1, code), ...(space ? [] : bytes(2, bitmap)), ...number(3, space ? 0 : w), ...number(4, space ? 0 : h),
      ...number(5, zigzag(0)), ...number(6, zigzag(-8)), ...number(7, space ? 7 : w + 2)];
  };
  const name = new TextEncoder().encode('Shapes');
  return new Uint8Array(bytes(1, [...bytes(1, name), ...bytes(2, new TextEncoder().encode('0-255')), ...codes.flatMap(c => bytes(3, glyph(c)))]));
}

const SIZE = 14;
const image = (pixel: (x: number, y: number) => number[]) =>
  new Uint8Array(Array.from({ length: SIZE * SIZE }, (_, i) => pixel(i % SIZE + 0.5 - SIZE / 2, Math.floor(i / SIZE) + 0.5 - SIZE / 2)).flat());
/** A dot with a soft edge, and a mark whose alpha is a distance. */
export const images = [
  { name: 'dot', sdf: false, size: SIZE, rgba: image((x, y) => [200, 60 + 10 * (x + 7), 40 + 10 * (y + 7), 255 * Math.max(0, Math.min(1, 6 - Math.hypot(x, y)))]) },
  { name: 'mark', sdf: true, size: SIZE, rgba: image((x, y) => [0, 0, 0, 255 * Math.max(0, Math.min(1, 0.75 - (Math.abs(x) + Math.abs(y) - 4) / 11))]) },
];
