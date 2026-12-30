// A small stand-in for OpenFreeMap. `bright` has no buildings and none of the slot layers.
const varint = (n: number): number[] => n < 128 ? [n] : [n % 128 | 128, ...varint(Math.floor(n / 128))];
const field = (id: number, bytes: number[]) => [...varint(id << 3 | 2), ...varint(bytes.length), ...bytes];
const zigzag = (n: number) => varint(n < 0 ? -2 * n - 1 : 2 * n);
const text = (s: string) => [...Buffer.from(s)];

/** One square building over the middle half of every tile. */
export const tile = Buffer.from(field(3, [
  ...varint(15 << 3), 2,
  ...field(1, text('building')),
  ...field(2, [8, 7, 24, 3, ...field(4, [
    9, ...zigzag(1024), ...zigzag(1024),
    26, ...zigzag(2048), ...zigzag(0), ...zigzag(0), ...zigzag(2048), ...zigzag(-2048), ...zigzag(0),
    15,
  ])]),
  ...varint(5 << 3), ...varint(4096),
]));

const background = (color: string) => ({ id: 'background', type: 'background', paint: { 'background-color': color } });
const source = { type: 'vector', tiles: ['https://tiles.openfreemap.org/tile/{z}/{x}/{y}'], maxzoom: 14, attribution: 'Test tiles' };
const building = { id: 'building', type: 'fill', source: 'openmaptiles', 'source-layer': 'building', paint: { 'fill-color': '#00ffff', 'fill-antialias': false } };
export const styles: Record<string, unknown> = {
  positron: { version: 8, sources: { openmaptiles: source }, layers: [background('#ffffff'), building, { ...background('#000000'), id: 'waterway_line_label', layout: { visibility: 'none' } }] },
  dark: { version: 8, sources: { openmaptiles: source }, layers: [background('#000000'), building] },
  bright: { version: 8, sources: {}, layers: [background('#ffff00')] },
};
