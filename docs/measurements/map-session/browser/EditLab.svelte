<script>
  import { onMount } from 'svelte';
  import { compareEdits } from './edit-bench.ts';

  let canvas, status = $state('Preparing'), rows = $state([]), failed = $state(false);
  onMount(() => {
    compareEdits(canvas, message => status = message).then(results => {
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
  <header><div><small>ML2DRENDER  /  SESSION LAB</small><h1>Single-point edits</h1></div><output class:failed>{status}</output></header>
  <section><p>One moving point · 800 × 480 px · 90 edits per run · keep this tab active</p><a href="./">Pan and zoom</a></section>
  <div class="map"><canvas bind:this={canvas} width="800" height="480" aria-label="Moving point in the Places layer"></canvas></div>
  {#if rows.length}
    <section><h2>Frame timings <span>ms</span></h2><p>UI p95 measures main-thread task delay.</p></section>
    <div class="results">
      <table><thead><tr><th>Thread</th><th>Points</th><th>First</th><th>First sync</th><th>Edit p50</th><th>Edit p95</th><th>UI p95</th></tr></thead>
        <tbody>{#each rows as r}<tr><td>{r.execution}</td><td>{r.count}</td><td>{r.initial}</td><td>{r.firstSubmit}</td><td>{r.p50}</td><td>{r.p95}</td><td>{r.ui95}</td></tr>{/each}</tbody>
      </table>
    </div>
    <section><h2>Payloads <span>bytes</span></h2><p>Medians per edit, except for the initial dataset and patch count.</p></section>
    <div class="results">
      <table><thead><tr><th>Thread</th><th>Points</th><th>First sent</th><th>Edit sent</th><th>Received</th><th>Uploaded</th><th>Patches</th></tr></thead>
        <tbody>{#each rows as r}<tr><td>{r.execution}</td><td>{r.count}</td><td>{r.firstBytes}</td><td>{r.sent}</td><td>{r.received}</td><td>{r.uploaded}</td><td>{r.patches}</td></tr>{/each}</tbody>
      </table>
    </div>
  {/if}
</main>
