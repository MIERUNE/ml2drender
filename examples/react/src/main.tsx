import { Map, Marker, Overlay, type Camera, type OverlayProps } from '@ml2drender/react';
import type { StyleSpecification } from '@ml2drender/wasm';
import type { Feature } from 'geojson';
import { StrictMode, useMemo, useState, type ReactNode } from 'react';
import { createRoot } from 'react-dom/client';

const cities = [
  { name: 'Sapporo', at: [141.35, 43.07] },
  { name: 'Tokyo', at: [139.69, 35.69] },
  { name: 'Osaka', at: [135.5, 34.69] },
  { name: 'Fukuoka', at: [130.4, 33.59] },
  { name: 'Naha', at: [127.68, 26.21] },
] as const;

const collection = (features: Feature[]) =>
  ({ type: 'geojson' as const, data: { type: 'FeatureCollection' as const, features } });
const line = (coordinates: number[][]): Feature =>
  ({ type: 'Feature', properties: {}, geometry: { type: 'LineString', coordinates } });

const grid = collection([
  ...Array.from({ length: 37 }, (_, i) => line([[i * 10 - 180, -80], [i * 10 - 180, 80]])),
  ...Array.from({ length: 17 }, (_, i) => line([[-180, i * 10 - 80], [180, i * 10 - 80]])),
]);
const base = (land: string, ink: string, globe: boolean): StyleSpecification => ({
  version: 8,
  ...(globe && { projection: { type: 'globe' }, sky: { 'atmosphere-blend': 0.8 } }),
  sources: { grid },
  layers: [
    { id: 'land', type: 'background', paint: { 'background-color': land } },
    { id: 'grid', type: 'line', source: 'grid', paint: { 'line-color': ink, 'line-width': 1 } },
  ],
});
const slots = { belowGrid: 'grid' };

const placeSources: OverlayProps['sources'] = {
  cities: collection(cities.map(({ name, at }) =>
    ({ type: 'Feature', properties: { name }, geometry: { type: 'Point', coordinates: [...at] } }))),
};
const routeSources: OverlayProps['sources'] = { route: collection([line(cities.map(city => [...city.at]))]) };
const routeLayers: OverlayProps['layers'] = [
  { id: 'line', type: 'line', source: 'route', paint: { 'line-color': '#e0872f', 'line-width': 8 } },
];

function Places({ radius }: { radius: number }) {
  const layers = useMemo<OverlayProps['layers']>(() => [{
    id: 'dots', type: 'circle', source: 'cities',
    paint: { 'circle-radius': radius, 'circle-color': '#2f6fe0', 'circle-stroke-color': '#fff', 'circle-stroke-width': 2 },
  }], [radius]);
  return <Overlay scope="places" order={20} sources={placeSources} layers={layers} />;
}

/** Holds the camera so that panning does not re-render the rest of the page. */
function CameraMap({ dark, globe, children }: { dark: boolean; globe: boolean; children: ReactNode }) {
  const [view, setView] = useState<Camera>({ center: [135, 36], zoom: 4 });
  const style = useMemo(
    () => dark ? base('#222e40', '#475363', globe) : base('#ede8de', '#b9b2a3', globe), [dark, globe]);
  return (
    <Map style={style} slots={slots} view={view} projection={globe ? 'globe' : 'mercator'} onViewChange={setView}
      canvasStyle={{ height: 480 }}>
      {children}
    </Map>
  );
}

function App() {
  const [dark, setDark] = useState(false);
  const [globe, setGlobe] = useState(false);
  const [route, setRoute] = useState(true);
  const [radius, setRadius] = useState(7);
  const [selected, setSelected] = useState(1);
  return (
    <main style={{ maxWidth: 800, margin: '2rem auto', fontFamily: 'system-ui' }}>
      <h1>ml2drender + React</h1>
      <p style={{ display: 'flex', gap: '1rem', flexWrap: 'wrap' }}>
        <label><input type="checkbox" checked={dark} onChange={e => setDark(e.target.checked)} /> Night</label>
        <label><input type="checkbox" checked={globe} onChange={e => setGlobe(e.target.checked)} /> Globe</label>
        <label><input type="checkbox" checked={route} onChange={e => setRoute(e.target.checked)} /> Route</label>
        <label>Radius <input type="range" min={3} max={20} value={radius} onChange={e => setRadius(+e.target.value)} /></label>
        <label>Marker <select value={selected} onChange={e => setSelected(+e.target.value)}>
          {cities.map((city, i) => <option key={city.name} value={i}>{city.name}</option>)}
        </select></label>
      </p>
      <CameraMap dark={dark} globe={globe}>
        <Places radius={radius} />
        {route && <Overlay scope="route" slot="belowGrid" order={10} sources={routeSources} layers={routeLayers} />}
        <Marker lngLat={cities[selected].at}>
          <span style={{ display: 'block', marginTop: -56, padding: '2px 8px', borderRadius: 4, background: '#fff' }}>
            {cities[selected].name}
          </span>
        </Marker>
      </CameraMap>
    </main>
  );
}

createRoot(document.getElementById('root')!).render(<StrictMode><App /></StrictMode>);
