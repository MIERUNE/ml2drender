import type { MapSnapshot, StyleSpecification } from '../../../../packages/ml2drender/src/index.ts';

export interface CameraInput {
  x: number;
  y: number;
  zoom: number;
  night: boolean;
  count: number;
  selected?: number;
}

// Fictional river district. Build it once on the thread that owns the session.
const degrees = 360 / (512 * 2 ** 10);
export const xy = (x: number, y: number): [number, number] => [x * degrees, Math.atan(Math.sinh(-y * degrees * Math.PI / 180)) * 180 / Math.PI];
const feature = <T extends 'Polygon' | 'LineString' | 'Point', C>(type: T, coordinates: C, id?: number) =>
  ({ type: 'Feature' as const, id, geometry: { type, coordinates }, properties: {} });
const source = <T>(features: T[]) => ({
  type: 'geojson' as const, data: { type: 'FeatureCollection' as const, features },
});
const river = (x: number) => 65 * Math.sin(x / 155) + 22 * Math.sin(x / 72);
const along = Array.from({ length: 101 }, (_, i) => i * 24 - 1200);
const bank = (side: number) => along.map(x => xy(x, river(x) + side * (33 + 6 * Math.cos(x / 60))));
const water = [...bank(-1), ...bank(1).reverse()];
const streets = [];
export const parks: ReturnType<typeof feature<'Polygon', [number, number][][]>>[] = [];
for (let i = -24; i <= 24; i++) {
  const offset = i * 48;
  streets.push(feature('LineString', [xy(offset - 320, -960), xy(offset + 320, 960)]));
  streets.push(feature('LineString', [xy(-1200, offset + 400), xy(1200, offset - 400)]));
  const x = 470 * Math.sin(i * 4.5), y = 300 * Math.cos(i * 3.8);
  parks.push(feature('Polygon', [[[0, 0], [72, -24], [88, 24], [16, 48], [0, 0]].map(([a,b]) => xy(x+a, y+b))]));
}
const sources = {
  parks: source(parks),
  streets: source(streets),
  water: source([feature('Polygon', [[...water, water[0]]])]),
  bridges: source([-384, -96, 192, 432].map(x =>
    feature('LineString', [xy(x - 20, river(x) - 65), xy(x + 20, river(x) + 65)]))),
};
const base = (night: boolean): StyleSpecification => {
  const road = night ? '#475363' : '#fffdf8';
  return { version: 8, sources, layers: [
    { id: 'land', type: 'background', paint: { 'background-color': night ? '#222e40' : '#ede8de' } },
    { id: 'parks', type: 'fill', source: 'parks', paint: { 'fill-color': night ? '#254f4a' : '#bddbc1' } },
    { id: 'streets', type: 'line', source: 'streets', paint: { 'line-color': road, 'line-width': 4 } },
    { id: 'water', type: 'fill', source: 'water', paint: { 'fill-color': night ? '#101d32' : '#88c6de' } },
    { id: 'bridges', type: 'line', source: 'bridges', paint: { 'line-color': road, 'line-width': 10 } },
  ] };
};
const styles = [base(false), base(true)];
const sourceVersions = Object.fromEntries(Object.keys(sources).map(id => [id, 1]));
let places: ReturnType<typeof makePlaces> | undefined;
export function makePlaces(count: number) {
  let seed = 3781;
  const random = () => (seed = Math.imul(seed, 1664525) + 1013904223 >>> 0) / 2 ** 32;
  return source(Array.from({ length: count }, (_, id) => {
    const x = random() * 1500 - 750;
    let y = random() * 900 - 450;
    if (Math.abs(y - river(x)) < 46) y = river(x) + (id % 2 ? 49 : -49);
    return feature('Point', xy(x, y), id);
  }));
}
export function snapshot({ night, count, x, y, zoom, selected }: CameraInput): MapSnapshot {
  if (places?.data.features.length !== count) places = makePlaces(count);
  const hit: ['==', ['id'], number] = ['==', ['id'], selected ?? -1];
  return {
    view: { center: xy(x, y), width: 800, height: 480, zoom },
    style: styles[Number(night)], sourceVersions,
    overlays: count ? [{
      scope: 'places', sourceVersions: { points: count },
      style: { sources: { points: places }, layers: [{
        id: 'sites', source: 'points', type: 'circle',
        paint: {
          'circle-color': ['case', hit, '#ff532b', night ? '#72ebcb' : '#086e68'],
          'circle-radius': ['case', hit, 9, count > 1000 ? 1.5 : 4],
          'circle-stroke-width': ['case', hit, 3, count > 1000 ? 0 : 1],
          'circle-stroke-color': '#ffffff',
        },
      }] },
    }] : [],
  };
}
