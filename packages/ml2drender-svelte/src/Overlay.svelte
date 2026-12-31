<script lang="ts">
  import type { MapOverlay, OverlayRegistration } from '@ml2drender/wasm';
  import { untrack } from 'svelte';
  import { getMapContext, trackReactive, type OverlayProps } from './context.svelte.ts';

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
  $effect.pre(() => {
    void scope;
    void layerSlot;
    void beforeId;
    void order;
    for (const id of Object.keys(sources)) {
      if (sourceVersions && Object.prototype.hasOwnProperty.call(sourceVersions, id)) {
        void sourceVersions[id];
      } else {
        trackReactive(sources[id]);
      }
    }
    trackReactive(layers);
    trackReactive(styleState);
    trackReactive(baseSources);
    trackReactive(globalState);
    trackReactive(featureState);
    if (sourceVersions) trackReactive(sourceVersions);
    registration?.set(buildOverlay(), { order });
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
