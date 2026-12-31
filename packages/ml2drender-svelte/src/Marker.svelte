<script lang="ts">
  import { getPresentedMap, type MarkerProps } from './context.svelte.ts';

  let { lngLat, children }: MarkerProps = $props();

  const presented = getPresentedMap();

  const point = $derived.by(() => {
    const map = presented.current;
    if (!map) return null;
    const [lng, lat] = lngLat;
    // Longitudes keep their world copy, also after panning around the globe. Use the copy closest to the center.
    return map.project([lng + 360 * Math.round((map.view.center[0] - lng) / 360), lat]);
  });
</script>

{#if point}
  <div
    style="position: absolute; left: 0; top: 0; pointer-events: none; transform: translate({point[0]}px, {point[1]}px) translate(-50%, -50%);"
  >
    {@render children?.()}
  </div>
{/if}
