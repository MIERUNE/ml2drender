// Three translucent parcels that overlap across a tile corner, among many others in one source.
import type { View } from './core.ts';

export type Point = [number, number];
export interface Parcel {
  type: 'Feature';
  id: number;
  properties: { key: number };
  geometry: { type: 'Polygon'; coordinates: Point[][] };
}
export interface Line extends Omit<Parcel, 'geometry'> { geometry: { type: 'LineString'; coordinates: Point[] } }
export type Shape = Parcel | Line;

/** Which layers draw the features. `line` alone draws open lines, `both` draws parcels with boundaries,
 * `dash` draws dashed open lines, and `outlined` parcels with the thin outline that fills have by default. */
export type Layers = 'fill' | 'outlined' | 'line' | 'both' | 'dash';

/** Four z12 tiles meet here. */
const CORNER: Point = [360 / 4096, 0];
/** Degrees in a CSS pixel at z12, close enough at the equator. */
const PX = 360 / 4096 / 512;
export const MIDDLE = 2;

export const view = (dx = 0): View => ({ center: [CORNER[0] + dx * PX, CORNER[1]], zoom: 12, width: 512, height: 512 });
export const toLngLat = (x: number, y: number): Point => [CORNER[0] + (x - 256) * PX, CORNER[1] - (y - 256) * PX];

function parcel(id: number, ring: Point[]): Parcel {
  const points = ring.map(([x, y]) => toLngLat(x, y));
  return { type: 'Feature', id, properties: { key: id }, geometry: { type: 'Polygon', coordinates: [[...points, points[0]!]] } };
}

/** The middle parcel. The dragged corner starts in the overlap with parcel 3. */
export const middle = (x = 330, y = 300): Parcel => parcel(MIDDLE, [[200, 200], [330, 210], [x, y], [210, 300]]);

export function features(count: number): Parcel[] {
  const side = Math.ceil(Math.sqrt(count));
  const step = 2048 / side;
  const around = Array.from({ length: count }, (_, i) => {
    const [x, y] = [(i % side) * step - 768, Math.floor(i / side) * step - 768];
    return parcel(100 + i, [[x, y], [x + step * 0.8, y + step * 0.1], [x + step * 0.7, y + step * 0.8], [x, y + step * 0.6]]);
  }).map(f => ({ ...f, properties: { key: 0 } }));
  return [
    ...around,
    parcel(1, [[150, 150], [260, 150], [260, 270], [150, 260]]),
    middle(),
    parcel(3, [[300, 240], [400, 250], [390, 380], [290, 370]]),
  ];
}

/** The feature without its closing segment. */
export const open = (f: Parcel): Line =>
  ({ ...f, geometry: { type: 'LineString', coordinates: f.geometry.coordinates[0]!.slice(0, -1) } });

/** The parcels are drawn in source order, or by a sort key that gives the same order. */
export const style = (features: Shape[], sorted = false, layers: Layers = 'fill') => ({
  version: 8,
  sources: { parcels: { type: 'geojson', data: { type: 'FeatureCollection', features } } },
  layers: [
    { id: 'background', type: 'background', paint: { 'background-color': '#f8f4f0' } },
    ...(layers === 'line' || layers === 'dash' ? [] : [{
      id: 'parcels', type: 'fill', source: 'parcels',
      layout: sorted ? { 'fill-sort-key': ['get', 'key'] } : {},
      paint: {
        'fill-antialias': layers === 'outlined', 'fill-opacity': 0.5,
        'fill-color': ['match', ['id'], 1, '#e41a1c', 2, '#377eb8', 3, '#4daf4a', '#999'],
      },
    }]),
    ...(layers === 'fill' || layers === 'outlined' ? [] : [{
      id: 'lines', type: 'line', source: 'parcels',
      // The CPU draws thin lines with approximate edges, but not with such miters.
      layout: { 'line-miter-limit': 100, ...(sorted ? { 'line-sort-key': ['get', 'key'] } : {}) },
      paint: {
        'line-width': 5, 'line-opacity': 0.6, ...(layers === 'dash' ? { 'line-dasharray': [2, 1] } : {}),
        'line-color': ['match', ['id'], 1, '#a00', 2, '#00a', 3, '#070', '#555'],
      },
    }]),
  ],
});

export const replace = (...upsert: Shape[]) => ({ type: 'update-geojson', id: 'parcels', upsert, remove: [] });
