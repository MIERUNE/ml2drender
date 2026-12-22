<script>
  import { onDestroy } from 'svelte';

  let { create, snapshot, submitted } = $props();
  const session = create();
  const filter = $state(['==', ['id'], 0]);

  export function select(id) {
    filter[2] = id;
  }

  $effect(() => {
    submitted(session.submit(snapshot(filter)));
  });

  onDestroy(() => session.dispose());
</script>
