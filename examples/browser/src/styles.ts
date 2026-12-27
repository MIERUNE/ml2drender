import type { LayerSpecification, StyleSpecification } from 'maplibre-gl';
import demotiles from './style.json?raw';

/** A style preset: the JSON text it puts in the editor. */
export interface StylePreset {
  label: string;
  load: () => Promise<string>;
}

const json = (style: StyleSpecification) => JSON.stringify(style, null, 2);

/** Meridians and parallels every 15°, and every 1° from zoom 5, to see the shape of a projection. */
export function withGraticule(style: StyleSpecification): StyleSpecification {
  const line = (step: number, coordinates: number[][]) => ({ type: 'Feature' as const, properties: { step }, geometry: { type: 'LineString' as const, coordinates } });
  const features = [];
  const step = (degrees: number) => degrees % 15 ? 1 : 15;
  for (let lng = -180; lng < 180; lng++) features.push(line(step(lng), [[lng, -85], [lng, 85]]));
  for (let lat = -84; lat <= 84; lat++) features.push(line(step(lat), [[-180, lat], [180, lat]]));
  const layer = (id: string, step: number, minzoom: number, opacity: number): LayerSpecification => ({
    id, type: 'line', source: 'demo-graticule', minzoom, filter: ['==', ['get', 'step'], step],
    paint: { 'line-color': '#c0392b', 'line-width': 1, 'line-opacity': opacity },
  });
  // Over the map, under the labels that end most styles. Some also have labels between the other layers.
  const top = style.layers.findLastIndex((l) => l.type !== 'symbol') + 1;
  const layers = [...style.layers];
  layers.splice(top, 0, layer('demo-graticule-1', 1, 5, 0.35), layer('demo-graticule-15', 15, 0, 0.6));
  return { ...style, sources: { ...style.sources, 'demo-graticule': { type: 'geojson', data: { type: 'FeatureCollection', features } } }, layers };
}

const gsi: StyleSpecification = {
  version: 8,
  sources: {
    gsi: { type: 'raster', tiles: ['https://cyberjapandata.gsi.go.jp/xyz/std/{z}/{x}/{y}.png'], tileSize: 256, maxzoom: 18, attribution: 'GSI Tiles' },
  },
  layers: [{ id: 'gsi', type: 'raster', source: 'gsi' }],
};

export const stylePresets: StylePreset[] = [
  { label: 'MapLibre demo tiles', load: async () => demotiles },
  { label: 'MapLibre demo tiles + graticule', load: async () => json(withGraticule(JSON.parse(demotiles))) },
  { label: 'GSI standard map (raster)', load: async () => json(gsi) },
  {
    label: 'OpenFreeMap Liberty',
    load: async () => {
      const response = await fetch('https://tiles.openfreemap.org/styles/liberty');
      if (!response.ok) throw new Error(`OpenFreeMap Liberty: HTTP ${response.status}`);
      return json(await response.json());
    },
  },
];
