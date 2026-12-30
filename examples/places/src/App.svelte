<script lang="ts">
  import { Map, Marker, Overlay, type Camera } from '@ml2drender/svelte';
  import type { RenderedFeature, StyleSpecification, SubmitOutcome } from '@ml2drender/wasm';
  import { bindPicking, createHost } from './host.ts';
  import {
    basemaps, buildingLayers, buildingSources, categories, defaultColor, loadBasemap, placeLayers, places, placeSources, slots,
    type Basemap, type Category, type Place,
  } from './places.ts';
  import Status from './Status.svelte';

  let errors = $state(0);
  const host = createHost({ onError: () => { errors++; } });
  let basemap = $state<Basemap>('positron');
  let style = $state.raw<StyleSpecification>();
  let enabled = $state<Category[]>([...categories]);
  let hovered = $state<string>();
  let selected = $state.raw<Place>();
  let building = $state<number | string>();
  let color = $state(defaultColor);
  let problem = $state('');
  let view = $state.raw<Camera>({ center: [139.75, 35.68], zoom: 11 });

  $effect(() => {
    let current = true;
    void loadBasemap(basemap).then(next => { if (current) style = next; });
    return () => { current = false; };
  });

  function parse(text: string): unknown {
    try { return JSON.parse(text); } catch { return undefined; }
  }

  const shown = $derived(places.filter(place => enabled.includes(place.category)));
  const sources = $derived(placeSources(shown));
  const layers = $derived(placeLayers(parse(color) ?? null));
  const featureState = $derived([
    ...(hovered ? [{ source: 'places', id: hovered, state: { hover: true } }] : []),
    ...(selected ? [{ source: 'places', id: selected.id, state: { selected: true } }] : []),
  ]);
  const outline = $derived(building === undefined ? undefined : buildingLayers(building));

  function flyTo(target: { center: readonly [number, number]; zoom?: number }) {
    host.flyTo(target, next => { view = next; });
  }
  async function pick(feature: RenderedFeature | undefined) {
    building = feature?.layer.id === 'building' ? feature.id : undefined;
    selected = feature?.layer.id === 'points' ? places.find(place => place.id === feature.id) : undefined;
    if (feature?.layer.id === 'clusters' && feature.geometry?.type === 'Point') {
      const zoom = await host.presented()!.getClusterExpansionZoom({ scope: 'places', id: 'places' }, feature.properties.cluster_id as number);
      flyTo({ center: feature.geometry.coordinates, zoom });
    }
  }
  function submitted(outcome: SubmitOutcome) {
    if ('diagnostics' in outcome) problem = outcome.diagnostics.map(({ message }) => message).join('\n');
  }
  const picking = (stage: HTMLElement) => bindPicking(stage, host, {
    hover(feature) { hovered = feature?.layer.id === 'points' ? String(feature.id) : undefined; },
    click: pick,
  });
</script>

<div class="app">
  <div class="panel">
    <select aria-label="Basemap" bind:value={basemap}>
      {#each basemaps as name (name)}<option>{name}</option>{/each}
    </select>
    <div>
      {#each categories as category (category)}
        <label><input type="checkbox" value={category} bind:group={enabled} /> {category}</label>
      {/each}
    </div>
    <textarea aria-label="Color" class="expression" bind:value={color}></textarea>
    {#if problem}<p class="message" role="alert">{problem}</p>{/if}
    {#if errors}<p class="message">{errors} failed downloads</p>{/if}
    <ul class="list">
      {#each shown as place (place.id)}
        <li>
          <button class={place.id === selected?.id ? 'selected' : place.id === hovered ? 'hovered' : ''}
            onpointerenter={() => { hovered = place.id; }} onpointerleave={() => { hovered = undefined; }}
            onclick={() => { selected = place; flyTo({ center: place.at, zoom: 15 }); }}>{place.name}</button>
        </li>
      {/each}
    </ul>
  </div>
  {#if style}
    <div class="stage" {@attach picking}>
      <Map class="map" {style} {slots} {view} createSession={host.createSession} onSubmit={submitted}
        onViewChange={next => { host.stopFlight(); view = next; }}>
        <Overlay scope="places" order={2} {sources} {layers} {featureState} />
        {#if outline}
          <Overlay scope="building" order={1} layerSlot="belowLabels" baseSources={buildingSources} layers={outline} />
        {/if}
        {#if selected}
          <Marker lngLat={selected.at}>
            <div class="popup">{selected.name} <button onclick={() => { selected = undefined; }}>Close</button></div>
          </Marker>
        {/if}
        <Status onRetry={host.retry} />
      </Map>
    </div>
  {/if}
</div>
