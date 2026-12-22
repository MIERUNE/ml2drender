<script>
  import { onDestroy } from 'svelte';

  let { create, snapshot, submitted } = $props();
  const session = create();
  const presented = session.presented;
  const filter = $state(['==', ['id'], 0]);
  const center = $state([0, 0]);

  export function select(id) {
    filter[2] = id;
  }

  export function pan(lng) {
    center[0] = lng;
  }

  $effect(() => {
    submitted(session.submit(snapshot(filter, center)));
  });

  onDestroy(() => session.dispose());
</script>

{#if $presented}
  <output>{$presented.revision} @ {$presented.project([0, 0])?.join(',')}</output>
{/if}
