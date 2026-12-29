<script>
  import { onMount } from 'svelte';
  import { compareStartup } from './startup.ts';

  const compareBuilds = new URLSearchParams(location.search).has('baseline');
  let canvas, status = $state('Preparing'), rows = $state([]), failed = $state(false);
  function median(group, key) {
    const values = group.map(row => row[key]).sort((a,b) => a-b);
    const mid = Math.floor(values.length / 2);
    return ((values[mid - 1] + values[mid]) / 2).toFixed(2);
  }
  onMount(() => {
    compareStartup(canvas, message => status = message, compareBuilds).then(results => {
      rows = results;
      status = 'Checks passed';
    }).catch(error => {
      failed = true;
      status = String(error);
      console.error(error);
    });
  });
</script>

<main>
  <header><div><small>ML2DRENDER  /  SESSION LAB</small><h1>First-frame transfer</h1></div><output class:failed>{status}</output></header>
  <section><p>Fresh Worker per draw · 10 rounds per dataset · keep this tab active</p><a href="./">Pan and zoom</a></section>
  <div class="map"><canvas bind:this={canvas} width="800" height="480" aria-label="Places in the district"></canvas></div>
  {#if rows.length}
    <section><h2>Median timings <span>ms</span></h2><p>Send includes encoding. First includes Worker creation and canvas upload.</p></section>
    <div class="results"><table>
      <thead><tr>{#if compareBuilds}<th>Build</th>{/if}<th>Input</th><th>Points</th><th>Properties</th><th>Bytes</th><th>Send</th><th>Decode</th><th>Submit sync</th><th>Settle</th><th>Render</th><th>First</th></tr></thead>
      <tbody>{#each rows.filter(r => r.pair === 1) as sample}
        {@const group = rows.filter(r => r.count === sample.count && r.kind === sample.kind && r.path === sample.path && r.build === sample.build)}
        <tr>{#if compareBuilds}<td>{sample.build}</td>{/if}<td>{sample.path === 'worker' ? 'JSON' : 'Float64'}</td><td>{sample.count}</td><td>{sample.kind}</td><td>{sample.sent}</td>
          {#each ['send', 'decode', 'sync', 'settle', 'render', 'first'] as key}<td>{median(group, key)}</td>{/each}
        </tr>
      {/each}</tbody>
    </table></div>
    <details><summary>Raw samples</summary><pre>{JSON.stringify(rows)}</pre></details>
  {/if}
</main>
