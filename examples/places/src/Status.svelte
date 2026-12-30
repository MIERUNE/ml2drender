<script lang="ts">
  import { getPresentedMap } from '@ml2drender/svelte';

  let { onRetry }: { onRetry: () => void } = $props();
  const map = getPresentedMap();
</script>

{#if map.current?.isLoading}
  <div class="bar" role="status">Loading <button onclick={onRetry}>Retry</button></div>
{/if}
<div class="credits">
  {#each map.current?.attributions ?? [] as { source, html } (source)}
    <span>{html.replace(/<[^>]*>|&copy;/g, '')}</span>
  {/each}
</div>
