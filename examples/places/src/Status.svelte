<script lang="ts">
  import { getMap, getPresentedMap } from '@ml2drender/svelte';

  const { getSession } = getMap();
  const map = getPresentedMap();
</script>

{#if map.current?.isLoading}
  <div class="bar" role="status">Loading <button onclick={() => void getSession()?.retryFailed()}>Retry</button></div>
{/if}
<div class="credits">
  {#each map.current?.attributions ?? [] as { source, html } (source)}
    <span>{html.replace(/<[^>]*>|&copy;/g, '')}</span>
  {/each}
</div>
