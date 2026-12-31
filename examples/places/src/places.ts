// Data and layers shared by the React and Svelte pages.
import type { MapOverlay, StyleSpecification } from '@ml2drender/wasm';

export type Category = 'cafe' | 'library' | 'park';
export interface Place { id: string; name: string; category: Category; at: [number, number] }
type Layers = MapOverlay['style']['layers'];
type Sources = MapOverlay['style']['sources'];

export const categories: Category[] = ['cafe', 'library', 'park'];

/** Made-up places around Tokyo, the same on every visit. */
export const places: Place[] = Array.from({ length: 300 }, (_, i) => {
  const random = (salt: number) => { const x = Math.sin(i * 12.9898 + salt) * 43758.5453; return x - Math.floor(x); };
  const category = categories[i % 3];
  return { id: `p${i}`, name: `${category} ${i}`, category, at: [139.65 + random(1) * 0.2, 35.62 + random(2) * 0.12] };
});

export const basemaps = ['positron', 'bright', 'dark'] as const;
export type Basemap = typeof basemaps[number];
export async function loadBasemap(name: Basemap): Promise<StyleSpecification> {
  const response = await fetch(`https://tiles.openfreemap.org/styles/${name}`);
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  return response.json();
}

/** The first label layer of each basemap. */
export const slots = { belowLabels: ['waterway_line_label', 'water_name', 'road_oneway'] };

export const placeSources = (shown: readonly Place[]): Sources => ({
  places: {
    type: 'geojson', cluster: true, clusterRadius: 40, clusterMaxZoom: 13, promoteId: 'id',
    data: {
      type: 'FeatureCollection',
      features: shown.map(({ id, name, category, at }) =>
        ({ type: 'Feature', properties: { id, name, category }, geometry: { type: 'Point', coordinates: at } })),
    },
  },
});

export const defaultColor = '["match", ["get", "category"], "cafe", "#b5651d", "library", "#5b4bc4", "#2f8f4e"]';

export const placeLayers = (color: unknown): Layers => [
  {
    id: 'clusters', type: 'circle', source: 'places', filter: ['has', 'point_count'],
    paint: { 'circle-color': '#345', 'circle-radius': ['step', ['get', 'point_count'], 12, 10, 16, 50, 22] },
  },
  {
    id: 'counts', type: 'symbol', source: 'places', filter: ['has', 'point_count'],
    layout: { 'text-field': ['to-string', ['get', 'point_count']], 'text-font': ['Noto Sans Regular'], 'text-size': 12 },
    paint: { 'text-color': '#fff' },
  },
  {
    id: 'points', type: 'circle', source: 'places', filter: ['!', ['has', 'point_count']],
    paint: {
      'circle-color': color as string,
      'circle-radius': ['case', ['boolean', ['feature-state', 'selected'], false], 11,
        ['boolean', ['feature-state', 'hover'], false], 9, 6],
      'circle-stroke-color': '#fff', 'circle-stroke-width': 2,
    },
  },
];

/** Outline a building of the basemap itself. */
export const buildingLayers = (id: number | string): Layers => [{
  id: 'outline', type: 'fill', source: 'openmaptiles', 'source-layer': 'building',
  filter: ['==', ['id'], id], paint: { 'fill-color': '#ff3b6b', 'fill-opacity': 0.7 },
}];
/** What clicks and hover look for. */
export const pickLayers = [{ scope: 'places', id: 'points' }, { scope: 'places', id: 'clusters' }, 'building'];
export const buildingSources = ['openmaptiles'];
