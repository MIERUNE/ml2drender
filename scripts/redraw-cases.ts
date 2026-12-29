// Styles whose features change state between frames, for comparing partial redraws.
// The features include polygons over the poles and the antimeridian, which most fixtures leave out.

const on = (yes: unknown, no: unknown) => ['case', ['boolean', ['feature-state', 'on'], false], yes, no];
const color = on('red', 'navy');
const cases: Record<string, [type: string, paint: object, layout?: object]> = {
  'line-thin': ['line', {'line-color': color, 'line-width': 1.2}],
  'line-data': ['line', {'line-color': color, 'line-width': ['+', ['*', ['get', 'n'], 0.9], on(3, 0)]}],
  'line-wide': ['line', {'line-color': 'rgba(200,40,40,0.6)', 'line-width': on(14, 5), 'line-blur': 1},
    {'line-join': 'round', 'line-cap': 'round'}],
  // Only lines that never change are wide, so the area redrawn for a thin one has to allow for them.
  'line-neighbors': ['line', {'line-color': color, 'line-opacity': 0.5,
    'line-width': ['case', ['get', 'still'], ['*', ['get', 'n'], 5], 1.5]}],
  'line-offset': ['line', {'line-color': 'green', 'line-width': 2, 'line-offset': on(6, 1)}],
  'line-gap': ['line', {'line-width': 1, 'line-gap-width': on(6, 2)}, {'line-join': 'bevel', 'line-cap': 'square'}],
  'line-dash': ['line', {'line-width': 2, 'line-dasharray': [2, 1.5], 'line-opacity': on(1, 0.4)}],
  'line-dash-data': ['line', {'line-color': color, 'line-width': ['get', 'n'],
    'line-dasharray': ['match', ['get', 'kind'], 0, ['literal', [3, 1]], 1, ['literal', [1, 1]], ['literal', [4, 2, 1, 2]]]},
    {'line-cap': ['match', ['get', 'kind'], 0, 'butt', 'round']}],
  'line-translate': ['line', {'line-color': color, 'line-width': 1.5, 'line-translate': [4, -6]}],
  'line-hidden': ['line', {'line-opacity': on(0.7, 0), 'line-width': 4}],
  'fill-solid': ['fill', {'fill-color': color}],
  'fill-alpha': ['fill', {'fill-color': 'rgba(200,40,40,0.6)', 'fill-opacity': on(1, 0.5)}],
  'fill-data': ['fill', {'fill-color': ['match', ['get', 'kind'], 0, '#a33', 1, 'rgba(0,99,0,0.5)', '#33a'],
    'fill-opacity': ['/', ['get', 'n'], 6]}, {'fill-sort-key': ['get', 'kind']}],
  'fill-outline': ['fill', {'fill-color': on('#fc0', '#eee'), 'fill-outline-color': on('black', 'rgba(0,0,200,0.4)')}],
  'fill-aliased': ['fill', {'fill-color': color, 'fill-antialias': false}],
  'fill-translate': ['fill', {'fill-color': color, 'fill-translate': [7, -9]}],
  'fill-hidden': ['fill', {'fill-color': 'red', 'fill-opacity': on(0.7, 0)}],
  'circle': ['circle', {'circle-color': color, 'circle-radius': on(12, 5), 'circle-stroke-width': ['get', 'kind'],
    'circle-opacity': 0.8}],
  // Circles in a grid, so an area redrawn for one of them also needs the edges of its neighbors.
  'circle-grid': ['circle', {'circle-color': color, 'circle-radius': 12, 'circle-opacity': 0.4}],
  'circle-grid-neighbors': ['circle', {'circle-color': color, 'circle-opacity': 0.4,
    'circle-radius': ['case', ['get', 'still'], ['*', ['get', 'n'], 4], 2]}],
  'circle-grid-grown': ['circle', {'circle-color': 'navy', 'circle-radius': on(24, 2), 'circle-opacity': 0.4}],
};

// Always the same features.
let seed = 7;
const random = () => (seed = (seed * 1103515245 + 12345) % 2 ** 31) / 2 ** 31;
const between = (lo: number, hi: number) => lo + (hi - lo) * random();
const COUNT = 160;

const group = (i: number) => [13, 29, 37, 47, 71].map((id) => i * id % COUNT);
/** In each step a few more features turn on, those of the step before stay on, and older ones turn off. */
export const redrawStates = [[], [1], [1, 2], [2, 3], []].map((on) =>
  [1, 2, 3].flatMap((i) => group(i).map((id) => ({source: 's', id, state: {on: on.includes(i)}}))));
const changing = new Set(redrawStates.flat().map((s) => s.id));

function star(x: number, y: number, radius: number, corners: number, dent: number) {
  const ring = Array.from({length: corners}, (_, i) => {
    const angle = i / corners * 2 * Math.PI;
    const r = i % dent ? radius : radius * 0.55;
    return [x + r * Math.cos(angle), Math.max(-89, Math.min(89, y + r * Math.sin(angle)))];
  });
  return [...ring, ring[0]];
}

function geometry(i: number, type: string, grid: boolean) {
  if (grid) return {type: 'Point', coordinates: [(i % 16 - 7.5) * 3, (Math.floor(i / 16) - 4.5) * 3]};
  const world = i % 20 === 0;
  let [x, y] = world ? [between(-170, 170), between(-75, 75)] : [between(-20, 20), between(-15, 15)];
  if (type === 'circle') return {type: 'Point', coordinates: [x, y]};
  if (type === 'line' && i % 9) {
    const step = world ? 30 : 2;
    const coordinates = Array.from({length: 2 + i % 6}, () =>
      [x += between(-step, step), y = Math.max(-85, Math.min(85, y + between(-step, step)))]);
    return {type: 'LineString', coordinates};
  }
  const radius = world ? 25 : between(0.5, 3.5);
  const rings = [star(x, y, radius, 4 + i % 9, 2 + i % 3)];
  if (i % 4 === 0) rings.push(star(x, y, radius * 0.3, 5, 9).reverse());
  return i % 11 ? {type: 'Polygon', coordinates: rings}
    : {type: 'MultiPolygon', coordinates: [rings, [star(x + 6, y, radius, 6, 2)]]};
}

export const redrawCases = Object.entries(cases).map(([name, [type, paint, layout = {}]]) => ({
  id: 'redraw/' + name,
  style: {
    version: 8,
    sources: {s: {type: 'geojson', data: {type: 'FeatureCollection', features: Array.from({length: COUNT}, (_, id) => ({
      type: 'Feature', id,
      properties: {kind: id % 3, n: id % 7, still: !changing.has(id)},
      geometry: geometry(id, type, name.startsWith('circle-grid')),
    }))}}},
    layers: [
      {id: 'background', type: 'background', paint: {'background-color': '#eee'}},
      {id: 'features', type, source: 's', paint, layout},
    ],
  },
}));

export const redrawViews = [
  {center: [2, 1], zoom: 3.9, bearing: 31, width: 400, height: 400, pixelRatio: 2},
  {center: [10, 60], zoom: 0.6, bearing: 0, width: 400, height: 400, pixelRatio: 1},
  {center: [176, -30], zoom: 1.2, bearing: 0, width: 300, height: 300, pixelRatio: 1},
] as const;
