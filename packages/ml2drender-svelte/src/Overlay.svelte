<script lang="ts">
  import type { MapOverlay, OverlayRegistration } from '@ml2drender/wasm';
  import { untrack } from 'svelte';
  import { getMapContext, createChangeDetector, type OverlayProps } from './context.svelte.ts';

  const NO_SOURCES: MapOverlay['style']['sources'] = {};

  let {
    scope,
    sources = NO_SOURCES,
    layers,
    state: styleState,
    sourceVersions,
    baseSources,
    layerSlot,
    beforeId,
    globalState,
    featureState,
    order = 0,
  }: OverlayProps = $props();

  const { collector } = getMapContext();

  function buildOverlay(): MapOverlay {
    return {
      scope,
      style: { sources, layers, ...(styleState && { state: styleState }) },
      sourceVersions,
      baseSources,
      slot: layerSlot,
      beforeId,
      globalState,
      featureState,
    };
  }

  let registration: OverlayRegistration | undefined;

  // Update before registering: the first effect tracks props and is a no-op on mount, the second registers once.
  const changed = createChangeDetector();
  $effect.pre(() => {
    const next = buildOverlay();
    if (changed(next.style, sourceVersions, scope, layerSlot, beforeId, order, baseSources, globalState, featureState)) {
      registration?.set(next, { order });
    }
  });

  // Register once on mount and dispose on unmount so updates keep drawing order.
  $effect.pre(() => {
    const handle = untrack(() => collector.register(buildOverlay(), { order }));
    registration = handle;
    return () => {
      registration = undefined;
      handle.dispose();
    };
  });
</script>
