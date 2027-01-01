// Tiles that are computed here, so that nothing is downloaded.
import type { Point } from '../src/scene.ts';

export interface Pixels { width: number; height: number; rgba: Uint8Array }
export type Answer = Pixels | { bytes: Uint8Array } | null;

const SIDE = 256;
const pixels = (color: (x: number, y: number) => readonly number[], width = SIDE, height = SIDE): Pixels =>
  ({ width, height, rgba: new Uint8Array(Array.from({ length: width * height }, (_, i) => color(i % width, Math.floor(i / width))).flat()) });

/** Stripes, a gradient that differs by tile, and a hole. */
const photo = (z: number, x: number, y: number) => pixels((px, py) => {
  const stripe = (px >> 3) + (py >> 4) & 1;
  const alpha = Math.hypot(px - 60, py - 60) < 30 ? 90 : 255;
  return [stripe * 90 + 60 + (x % 2) * 80, Math.round(py / 2) + (y % 2) * 60, Math.round(px / 2) + (z % 3) * 40, alpha];
});

/** The height of the hills in meters at a place in Mercator, whose world is one wide. */
export const hillAt = (x: number, y: number) => {
  const [u, v] = [x * 4096 * 6, y * 4096 * 6];
  return 400 + 300 * Math.sin(u) * Math.cos(v) + 80 * Math.sin(u * 3 + v);
};
/** Hills in the encoding "mapbox", which continue in the next tile. */
const hills = (z: number, x: number, y: number) => pixels((px, py) => {
  const height = hillAt((x + (px + 0.5) / SIDE) / 2 ** z, (y + (py + 0.5) / SIDE) / 2 ** z);
  const code = Math.round((height + 10000) * 10);
  return [code >> 16, code >> 8 & 255, code & 255, 255];
});

/** The hills in colors, which also continue in the next tile and look the same at each zoom. */
const ground = (z: number, x: number, y: number) => pixels((px, py) => {
  const height = hillAt((x + (px + 0.5) / SIDE) / 2 ** z, (y + (py + 0.5) / SIDE) / 2 ** z);
  return [height / 4, 220 - height / 5, 90, 255];
});

const varint = (v: number): number[] => v > 127 ? [v % 128 | 128, ...varint(Math.floor(v / 128))] : [v];
const block = (field: number, data: number[]) => [field << 3 | 2, ...varint(data.length), ...data];
const string = (field: number, value: string) => block(field, [...new TextEncoder().encode(value)]);
const zigzag = (v: number) => varint(v < 0 ? -2 * v - 1 : 2 * v);

/** Overlapping squares with their borders, in a vector tile with one layer. */
const squares = (z: number, x: number, y: number) => {
  const feature = (id: number, points: Point[]) => {
    let [cx, cy] = [0, 0];
    const move = ([px, py]: Point) => {
      const out = [...zigzag(px - cx), ...zigzag(py - cy)];
      [cx, cy] = [px, py];
      return out;
    };
    const geometry = [9, ...move(points[0]!), ...varint(points.length - 1 << 3 | 2), ...points.slice(1).flatMap(move), 15];
    return block(2, [8, ...varint(id), 24, 3, ...block(4, geometry)]);
  };
  const list: number[][] = [];
  for (let i = -1; i < 5; i++) for (let j = -1; j < 5; j++) {
    // No edge runs through the centers of pixels, where a GPU may round either way.
    const [left, top] = [i * 1024 + 101, j * 1024 + 61];
    // A buffer of 256 units.
    const box = [left, top, left + 1100, top + 900].map(v => Math.max(-256, Math.min(4352, v)));
    // Where the world ends, the first squares begin at the edge, and none is outside.
    if (y === 0) box[1] = j === 0 ? 0 : Math.max(box[1]!, 0);
    if (y === 2 ** z - 1) box[3] = Math.min(box[3]!, 4096);
    const [x0, y0, x1, y1] = box as [number, number, number, number];
    if (x0 < x1 && y0 < y1) list.push(feature(1000 * (z % 2) + (x % 2) * 100 + (y % 2) * 50 + (i + 1) * 6 + j + 2, [[x0, y0], [x1, y0], [x1, y1], [x0, y1]]));
  }
  return { bytes: new Uint8Array(block(3, [...string(1, 'squares'), ...list.flat(), 40, ...varint(4096), 120, 2])) };
};

/** `missing` tells which tiles do not exist, so that their parents show. */
export const answer = (missing: (z: number, x: number, y: number) => boolean) => (url: string): Answer => {
  if (url.endsWith('picture')) return pixels((x, y) => [x * 4, y * 5, (x >> 2) + (y >> 2) & 1 ? 220 : 30, 255], 60, 50);
  const [kind, ...tile] = url.split('/').slice(-4);
  const [z, x, y] = tile.map(Number) as [number, number, number];
  if (missing(z, x, y)) return null;
  return { photo, hills, ground, squares }[kind as 'photo' | 'hills' | 'ground' | 'squares'](z, x, y);
};
