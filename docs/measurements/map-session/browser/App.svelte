<script>
  import { onMount } from 'svelte';
  import Places from './Places.svelte';
  import { createEndpoint } from './session.ts';

  let canvas, context, endpoint, shown, drag, thread, running = false, queued, active;
  let worker = $state(true), night = $state(false), count = $state(300), selected = $state();
  let x = $state(0), y = $state(0), zoom = $state(10), ready = $state(false);
  let testedCount = $state(0), testing = $state(false), status = $state('Loading'), rows = $state([]), failed = $state(false);
  let rejectFrame, resolveFrame;
  const raf = () => new Promise(resolve => requestAnimationFrame(resolve));
  const current = () => ({ x, y, zoom, night, count, selected });

  function fail(error) {
    failed = true;
    status = String(error);
    rejectFrame?.(error);
  }
  function receive(message) {
    if (message.type === 'error') return fail(message.message);
    if (message.type === 'selection') {
      if (shown?.sequence === message.sequence && shown.revision === message.revision) selected = message.id;
      return;
    }
    const { sequence, revision, data, submit, render } = message;
    const arrived = performance.now();
    context.putImageData(new ImageData(data, 800, 480), 0, 0);
    shown = { sequence, revision };
    endpoint({ type: 'shown', ...shown });
    const end = performance.now();
    running = false;
    status = testing ? 'Comparing…' : 'Ready';
    resolveFrame?.({ submit, render, total: end - active.start,
      overhead: arrived - active.start - submit - render, upload: end - arrived });
    resolveFrame = rejectFrame = undefined;
    if (queued) dispatch();
  }
  function close() {
    if (thread) thread.terminate();
    else endpoint?.({ type: 'close' });
    endpoint = thread = shown = undefined;
  }
  function open(useWorker) {
    close();
    if (useWorker) {
      thread = new Worker(new URL('./worker.ts', import.meta.url), { type: 'module' });
      thread.onmessage = event => receive(event.data);
      thread.onerror = event => fail(event.message);
      endpoint = message => thread.postMessage(message);
    } else endpoint = createEndpoint(receive);
  }
  function dispatch() {
    active = queued;
    queued = undefined;
    running = true;
    if (!testing) status = 'Drawing…';
    if (!endpoint || active.worker !== !!thread) open(active.worker);
    endpoint({ type: 'render', view: active.view });
  }
  function request(view, useWorker) {
    queued = { view, worker: useWorker, start: performance.now() };
    if (!running) dispatch();
  }

  onMount(() => {
    context = canvas.getContext('2d', { alpha: false });
    ready = true;
    return close;
  });
  $effect(() => {
    if (ready && !testing && !failed) request(current(), worker);
  });
  function startDrag(event) {
    if (testing || event.button !== 0) return;
    canvas.setPointerCapture(event.pointerId);
    drag = { x, y, left: event.clientX, top: event.clientY, moved: false };
  }
  function move(event) {
    if (!drag || testing) return;
    const dx = event.clientX - drag.left, dy = event.clientY - drag.top;
    if (!drag.moved && Math.hypot(dx, dy) < 3) return;
    drag.moved = true;
    const scale = 800 / canvas.clientWidth / 2 ** (zoom - 10);
    x = Math.max(-380, Math.min(380, drag.x - dx * scale));
    y = Math.max(-280, Math.min(280, drag.y - dy * scale));
  }
  function endDrag(event) {
    if (drag && !drag.moved && shown && !testing) {
      const box = canvas.getBoundingClientRect();
      const point = [(event.clientX - box.left) * 800 / box.width, (event.clientY - box.top) * 480 / box.height];
      endpoint({ type: 'pick', point, ...shown });
    }
    drag = undefined;
  }

  function sample(view, useWorker) {
    return new Promise((resolve, reject) => {
      resolveFrame = resolve;
      rejectFrame = reject;
      request(view, useWorker);
    });
  }
  async function compare() {
    if (testing || running || failed) return;
    testing = true;
    status = 'Preparing…';
    rows = [];
    const base = current();
    testedCount = base.count;
    // Queue a UI task just before each draw. The delay measures availability
    // of the main event loop independently of when the map reaches the canvas.
    const channel = new MessageChannel();
    try {
      for (const useWorker of [worker, !worker]) {
        open(useWorker);
        const samples = [];
        for (let i = -10; i < 90; i++) {
          await raf();
          const t = i * Math.PI / 45;
          const task = new Promise(resolve => {
            const start = performance.now();
            channel.port1.onmessage = () => resolve(performance.now() - start);
            channel.port2.postMessage(null);
          });
          const result = await sample({ ...base, x: 145 * Math.sin(t), y: 45 * Math.cos(t),
            zoom: 10 + (1 - Math.cos(t)) / 3, night: i >= 45 ? !base.night : base.night }, useWorker);
          result.delay = await task;
          if (i >= 0) samples.push(result);
        }
        const percentile = (key, p = 0.5) => samples.map(s => s[key]).sort((a,b) => a-b)[Math.ceil(samples.length*p)-1].toFixed(2);
        rows.push([useWorker ? 'Worker' : 'Main', percentile('submit'), percentile('render'),
          percentile('overhead'), percentile('upload'), percentile('total'), percentile('total', .95), percentile('delay', .95)]);
      }
    } catch (error) {
      fail(error);
    } finally {
      channel.port1.close();
      channel.port2.close();
      testing = false;
    }
  }
</script>

<main>
  <header><div><small>ML2DRENDER  /  SESSION LAB</small><h1>River district</h1></div><output class:failed>{status}</output></header>
  <fieldset disabled={testing || failed}>
    <label>Thread<select bind:value={worker}><option value={false}>Main</option><option value={true}>Worker</option></select></label>
    <label>Base<select bind:value={night}><option value={false}>Day</option><option value={true}>Night</option></select></label>
    <Places bind:count {selected} />
  </fieldset>
  <div class="map">
    <canvas bind:this={canvas} width="800" height="480" aria-label="Synthetic map, drag to pan"
      onpointerdown={startDrag} onpointermove={move} onpointerup={endDrag} onpointercancel={() => drag = undefined}></canvas>
    <div class="zoom">
      <button aria-label="Zoom in" disabled={testing || zoom >= 12} onclick={() => zoom += .25}>+</button>
      <button aria-label="Zoom out" disabled={testing || zoom <= 10} onclick={() => zoom -= .25}>−</button>
    </div>
  </div>
  <section>
    <div><h2>Frame timings <span>ms</span></h2><p>90 frames per thread · 800 × 480 px · pan, zoom and switch base</p></div>
    <button class="compare" disabled={testing || failed || status !== 'Ready'} onclick={compare}>{testing ? 'Measuring…' : 'Compare threads'}</button>
  </section>
  <p><a href="?edits">Single-point edits</a> · <a href="?startup">First-frame transfer</a></p>
  <div class="results">
    <table><thead><tr>{#each ['Thread','Submit','Render','Other','Upload','Total p50','Total p95','UI p95'] as label}<th>{label}</th>{/each}</tr></thead>
      <tbody>
        {#each rows as row}
          <tr>{#each row as cell}<td>{cell}</td>{/each}</tr>
        {:else}
          <tr><td colspan="8">Run a comparison to see the median time for each step.</td></tr>
        {/each}
      </tbody>
    </table>
    {#if rows.length}
      <p>Last run · {testedCount.toLocaleString()} points. UI p95 is the delay of a queued main-thread task.</p>
    {/if}
  </div>
</main>
