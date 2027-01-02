<script lang="ts">
  import {
    type Crs, type MapCanvasProjection, type MapSnapshot, type StyleSpecification,
  } from '@ml2drender/wasm';
  import { createBrowserSession } from '@ml2drender/wasm/browser';
  import { Map, Marker, Overlay, type Camera, type OverlayProps } from '../src/index.ts';
  import type { HarnessState, HarnessStats } from './types.ts';

  const POINT = [0, 0] as const;
  const square = (r: number) => ({
    type: 'geojson' as const,
    data: { type: 'Polygon' as const, coordinates: [[[-r, -r], [r, -r], [r, r], [-r, r], [-r, -r]]] },
  });
  const makeBase = (color: string, globe = false): StyleSpecification => ({
    version: 8,
    ...(globe ? { projection: { type: 'globe' } } : {}),
    sources: { label: square(2) },
    layers: [
      { id: 'land', type: 'background', paint: { 'background-color': color } },
      { id: 'label', type: 'fill', source: 'label', paint: { 'fill-color': '#ffff00' } },
    ],
  });
  const slots = { belowLabel: 'label' };
  const sources = { area: square(5) };
  const fill = (color: string): OverlayProps['layers'] => [
    { id: 'fill', type: 'fill', source: 'area', paint: { 'fill-color': color, 'fill-antialias': false } },
  ];
  const fills: Record<string, OverlayProps['layers']> = {
    red: fill('#ff0000'), blue: fill('#0000ff'), green: fill('#00ff00'), broken: fill('not a color'),
  };
  const dotSources: OverlayProps['sources'] = { at: { type: 'geojson', data: { type: 'Point', coordinates: [...POINT] } } };
  const dotLayers: OverlayProps['layers'] = [
    { id: 'dot', type: 'circle', source: 'at', paint: { 'circle-radius': 6, 'circle-color': '#ff00ff' } },
  ];
  const makeOrtho = (): Crs => ({
    projjson: {
      type: 'ProjectedCRS',
      base_crs: { datum: { ellipsoid: { semi_major_axis: 6378137, inverse_flattening: 298.257223563 } } },
      conversion: {
        method: { name: 'Orthographic' },
        parameters: [
          { name: 'Latitude of natural origin', value: 0 },
          { name: 'Longitude of natural origin', value: 0 },
        ],
      },
    },
    tileMatrixSet: { origin: [-2e7, 2e7] as [number, number], extentAtZoom0: 4e7 },
  });

  let {
    state: current,
    view = $bindable<Camera>({ center: [0, 0], zoom: 4 }),
    customStyle = $bindable<StyleSpecification | undefined>(undefined),
    stats,
  }: {
    state: HarnessState;
    view: Camera;
    customStyle?: StyleSpecification;
    stats: HarnessStats;
  } = $props();

  const projection = $derived<MapCanvasProjection>(current.globe ? 'globe' : 'mercator');
  const crs = $derived(current.crs === 'ortho' ? makeOrtho() : undefined);
  const style = $derived(
    customStyle ?? makeBase(current.base === 'black' ? '#000000' : '#ffffff', current.globe),
  );

  // Unrelated effect that tracks only `current.base` so camera panning must not re-run it.
  $effect(() => {
    void current.base;
    stats.bystander++;
  });

  function createSession() {
    const execution = new URLSearchParams(location.search).get('execution') as 'main' | 'worker';
    const session = createBrowserSession({
      execution,
      overlayErrorPolicy: current.retain ? 'retain-last-valid' : 'reject',
      onError() {},
    });
    stats.created++;
    return {
      ...session,
      submit(next: MapSnapshot) {
        stats.submitted.push([...(next.overlays ?? [])].map(overlay => overlay.scope));
        return session.submit(next);
      },
      dispose() {
        stats.disposed++;
        session.dispose();
      },
    };
  }
</script>

{#if current.mounted}
  <Map
    {style}
    {crs}
    slots={current.overlays.length ? { ...slots } : slots}
    {view}
    {projection}
    createSession={current.plain ? undefined : createSession}
    sessionOptions={current.webgpu ? { renderer: 'webgpu', execution: current.webgpu } : undefined}
    onViewChange={current.still ? undefined : next => { if (!current.locked) view = next; }}
    onSubmit={current.plain ? undefined : outcome => stats.outcomes.push(outcome)}
    canvasStyle="width: 400px; height: 300px;"
  >
    {#each current.overlays as item (item.id)}
      <Overlay
        scope={item.id}
        order={item.order}
        layerSlot={item.slot}
        {sources}
        layers={[...fills[item.color ?? item.id]]}
      />
    {/each}
    {#if current.dot}
      <Overlay scope="dot" order={99} sources={dotSources} layers={dotLayers} />
      <Marker lngLat={[current.markerLng, 0]}>
        <i id="marker" style="display: block; width: 2px; height: 2px;"></i>
      </Marker>
    {/if}
  </Map>
{/if}
