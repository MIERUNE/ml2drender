import { Map, Marker, Overlay, useMap, usePresentedMap, type Camera, type MapHandle, type MapProps } from '@ml2d/react';
import type { StyleSpecification, SubmitOutcome } from '@ml2d/render';
import type { MapPointerEvent } from '@ml2d/render/browser';
import { memo, StrictMode, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import {
  basemaps, buildingLayers, buildingSources, categories, defaultColor, loadBasemap, pickLayers, placeLayers, places, placeSources, slots,
  type Basemap, type Category, type Place,
} from './places.ts';

function Status() {
  const { getSession } = useMap();
  const map = usePresentedMap();
  return (
    <>
      {map?.isLoading && <div className="bar" role="status">Loading <button onClick={() => void getSession()?.retryFailed()}>Retry</button></div>}
      <div className="credits">
        {map?.attributions.map(({ source, html }) => <span key={source}>{html.replace(/<[^>]*>|&copy;/g, '')}</span>)}
      </div>
    </>
  );
}

/** Holds the camera so that moving the map does not re-render the rest of the page. */
function CameraMap(props: Omit<MapProps, 'view' | 'onViewChange'>) {
  const [view, setView] = useState<Camera>({ center: [139.75, 35.68], zoom: 11 });
  return <Map {...props} view={view} onViewChange={setView} />;
}

const PlaceList = memo(({ shown, hovered, selected, onHover, onSelect }: {
  shown: readonly Place[]; hovered?: string; selected?: string;
  onHover: (id: string | undefined) => void; onSelect: (place: Place) => void;
}) => (
  <ul className="list">
    {shown.map(place => (
      <li key={place.id}>
        <button className={place.id === selected ? 'selected' : place.id === hovered ? 'hovered' : ''}
          onPointerEnter={() => onHover(place.id)} onPointerLeave={() => onHover(undefined)}
          onClick={() => onSelect(place)}>{place.name}</button>
      </li>
    ))}
  </ul>
));

function parse(text: string): unknown {
  try { return JSON.parse(text); } catch { return undefined; }
}

function App() {
  const [errors, setErrors] = useState(0);
  const map = useRef<MapHandle>(null);
  const [basemap, setBasemap] = useState<Basemap>('positron');
  const [style, setStyle] = useState<StyleSpecification>();
  const [enabled, setEnabled] = useState<readonly Category[]>(categories);
  const [hovered, setHovered] = useState<string>();
  const [selected, setSelected] = useState<Place>();
  const [building, setBuilding] = useState<number | string>();
  const [color, setColor] = useState(defaultColor);
  const [problem, setProblem] = useState('');

  useEffect(() => {
    let current = true;
    void loadBasemap(basemap).then(next => { if (current) setStyle(next); });
    return () => { current = false; };
  }, [basemap]);

  const shown = useMemo(() => places.filter(place => enabled.includes(place.category)), [enabled]);
  const sources = useMemo(() => placeSources(shown), [shown]);
  const parsed = useMemo(() => parse(color), [color]);
  const layers = useMemo(() => placeLayers(parsed ?? null), [parsed]);
  const state = useMemo(() => [
    ...(hovered ? [{ source: 'places', id: hovered, state: { hover: true } }] : []),
    ...(selected ? [{ source: 'places', id: selected.id, state: { selected: true } }] : []),
  ], [hovered, selected]);
  const outline = useMemo(() => building === undefined ? undefined : buildingLayers(building), [building]);

  function hover(event: MapPointerEvent | undefined) {
    const feature = event?.features[0];
    setHovered(feature?.layer.id === 'points' ? String(feature.id) : undefined);
  }
  async function pick({ features: [feature] }: MapPointerEvent) {
    setBuilding(feature?.layer.id === 'building' ? feature.id : undefined);
    setSelected(feature?.layer.id === 'points' ? places.find(place => place.id === feature.id) : undefined);
    if (feature?.layer.id === 'clusters' && feature.geometry?.type === 'Point') {
      const zoom = await map.current!.getSession()!.presented.getSnapshot()!.getClusterExpansionZoom({ scope: 'places', id: 'places' }, feature.properties.cluster_id as number);
      map.current?.flyTo({ center: feature.geometry.coordinates, zoom });
    }
  }
  const select = useCallback((place: Place) => {
    setSelected(place);
    map.current?.flyTo({ center: place.at, zoom: 15 });
  }, []);
  function submitted(outcome: SubmitOutcome) {
    if ('diagnostics' in outcome) setProblem(outcome.diagnostics.map(({ message }) => message).join('\n'));
  }

  return (
    <div className="app">
      <div className="panel">
        <select aria-label="Basemap" value={basemap} onChange={event => setBasemap(event.target.value as Basemap)}>
          {basemaps.map(name => <option key={name}>{name}</option>)}
        </select>
        <div>
          {categories.map(category => (
            <label key={category}>
              <input type="checkbox" checked={enabled.includes(category)} onChange={() => setEnabled(
                enabled.includes(category) ? enabled.filter(other => other !== category) : [...enabled, category])} /> {category}
            </label>
          ))}
        </div>
        <textarea aria-label="Color" className="expression" value={color} onChange={event => setColor(event.target.value)} />
        {problem && <p className="message" role="alert">{problem}</p>}
        {errors > 0 && <p className="message">{errors} failed downloads</p>}
        <PlaceList shown={shown} hovered={hovered} selected={selected?.id} onHover={setHovered} onSelect={select} />
      </div>
      {style && (
        <CameraMap ref={map} className="map" style={style} slots={slots} pickLayers={pickLayers} onHover={hover} onClick={pick}
          onSubmit={submitted} sessionOptions={{ onError: () => setErrors(count => count + 1) }}>
          <Overlay scope="places" order={2} sources={sources} layers={layers} featureState={state} />
          {outline && <Overlay scope="building" order={1} slot="belowLabels" baseSources={buildingSources} layers={outline} />}
          {selected && (
            <Marker lngLat={selected.at}>
              <div className="popup">{selected.name} <button onClick={() => setSelected(undefined)}>Close</button></div>
            </Marker>
          )}
          <Status />
        </CameraMap>
      )}
    </div>
  );
}

createRoot(document.getElementById('app')!).render(<StrictMode><App /></StrictMode>);
