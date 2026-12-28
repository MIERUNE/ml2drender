<script lang="ts">
  import type { MapCanvasProjection, StyleSpecification } from '@ml2drender/wasm';
  import type { Feature } from 'geojson';
  import type { Camera, OverlayProps } from './context.svelte.ts';
  import Map from './Map.svelte';
  import Marker from './Marker.svelte';
  import Overlay from './Overlay.svelte';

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
  const makeBase = (land: string, ink: string, globe: boolean): StyleSpecification => ({
    version: 8,
    ...(globe ? { projection: { type: 'globe' }, sky: { 'atmosphere-blend': 0.8 } } : {}),
    sources: { grid },
    layers: [
      { id: 'land', type: 'background', paint: { 'background-color': land } },
      { id: 'grid', type: 'line', source: 'grid', paint: { 'line-color': ink, 'line-width': 1 } },
    ],
  });
  const slots = { belowGrid: 'grid' };
  const baseVersions = { grid: 1 };

  const placeSources: OverlayProps['sources'] = {
    cities: collection(cities.map(({ name, at }) =>
      ({ type: 'Feature', properties: { name }, geometry: { type: 'Point', coordinates: [...at] } }))),
  };
  const placeVersions = { cities: 1 };
  const routeSources: OverlayProps['sources'] = { route: collection([line(cities.map(city => [...city.at]))]) };
  const routeVersions = { route: 1 };
  const routeLayers: OverlayProps['layers'] = [
    { id: 'line', type: 'line', source: 'route', paint: { 'line-color': '#e0872f', 'line-width': 8 } },
  ];

  let dark = $state(false);
  let globe = $state(false);
  let route = $state(true);
  let radius = $state(7);
  let selected = $state(1);
  let view = $state<Camera>({ center: [135, 36], zoom: 4 });

  const projection = $derived<MapCanvasProjection>(globe ? 'globe' : 'mercator');
  const style = $derived(
    dark ? makeBase('#222e40', '#475363', globe) : makeBase('#ede8de', '#b9b2a3', globe),
  );
  const placeLayers = $derived<OverlayProps['layers']>([{
    id: 'dots', type: 'circle', source: 'cities',
    paint: { 'circle-radius': radius, 'circle-color': '#2f6fe0', 'circle-stroke-color': '#fff', 'circle-stroke-width': 2 },
  }]);
</script>

<main style="max-width: 800px; margin: 2rem auto; font-family: system-ui;">
  <h1>ml2drender + Svelte 5</h1>
  <p style="display: flex; gap: 1rem; flex-wrap: wrap;">
    <label><input type="checkbox" bind:checked={dark} /> Night</label>
    <label><input type="checkbox" bind:checked={globe} /> Globe</label>
    <label><input type="checkbox" bind:checked={route} /> Route</label>
    <label>Radius <input type="range" min="3" max="20" bind:value={radius} /></label>
    <label>
      Marker
      <select bind:value={selected}>
        {#each cities as city, i (city.name)}
          <option value={i}>{city.name}</option>
        {/each}
      </select>
    </label>
  </p>
  <Map
    {style}
    {slots}
    {view}
    {projection}
    sourceVersions={baseVersions}
    onViewChange={next => { view = next; }}
    canvasStyle="height: 480px;"
  >
    <Overlay scope="places" order={20} sources={placeSources} sourceVersions={placeVersions} layers={placeLayers} />
    {#if route}
      <Overlay scope="route" slot="belowGrid" order={10} sources={routeSources} sourceVersions={routeVersions} layers={routeLayers} />
    {/if}
    <Marker lngLat={cities[selected].at}>
      <span style="display: block; margin-top: -56px; padding: 2px 8px; border-radius: 4px; background: #fff;">
        {cities[selected].name}
      </span>
    </Marker>
  </Map>
</main>
