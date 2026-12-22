<script>
  import { onDestroy } from 'svelte';

  let { create, snapshot, submitted, motion } = $props();
  const session = create();
  const presented = session.presented;
  const hit = $derived($presented?.queryRenderedFeatures([8, 8]).features[0]);
  const filter = $state(['==', ['id'], 0]);
  const center = $state([0, 0]);
  const images = $state({});

  export function setSquare(data) {
    if (!data) delete images.square;
    else if (images.square) images.square.data = data;
    else images.square = { data, width: 8, height: 8 };
  }

  export function select(id) {
    filter[2] = id;
  }

  export function pan([lng, lat]) {
    center[0] = lng;
    center[1] = lat;
  }

  $effect(() => {
    submitted(session.submit(snapshot(filter, center, images)));
  });

  onDestroy(() => session.dispose());
  onDestroy(() => motion.cancel());
</script>

{#if $presented}
  <output data-hit={hit?.id} data-scope={hit?.scope}>{$presented.revision} @ {$presented.project([0, 0])?.join(',')}</output>
{/if}
