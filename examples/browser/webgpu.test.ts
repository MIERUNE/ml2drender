// Run after building the browser demo. The fixture and all of its data stay local.
import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { chromium } from 'playwright-core';
import { preview } from 'vite';

// CI machines have no GPU, except for Macs. Chrome's own software adapter runs the same shaders.
const GPU_ARGS = ['--enable-unsafe-webgpu', ...(process.env.CI && process.platform === 'linux' ? ['--enable-features=Vulkan', '--use-webgpu-adapter=swiftshader'] : [])];

function buildings() {
  // Stack floors on the same footprints so the upload is large but the source is small.
  const coordinates = Array.from({ length: 32 * 32 }, (_, i) => {
    const x = (i % 32 - 16) * 0.001 - 0.0004;
    const y = (Math.floor(i / 32) - 16) * 0.001 - 0.0004;
    const r = x + 0.0008, t = y + 0.0008;
    return [[[x, y], [r, y], [r, t], [x, t], [x, y]]];
  });
  return {
    version: 8,
    sources: { city: { type: 'geojson', data: { type: 'MultiPolygon', coordinates } } },
    layers: Array.from({ length: 80 }, (_, i) => ({
      id: 'floor-' + i, type: 'fill-extrusion', source: 'city',
      paint: { 'fill-extrusion-base': i * 3, 'fill-extrusion-height': i * 3 + 3, 'fill-extrusion-color': '#ff4400' },
    })),
  };
}

test('compare CPU and WebGPU frames, switch views and restore the renderer', async t => {
  const server = await preview({ root: import.meta.dirname, preview: { port: 0, host: '127.0.0.1' } });
  t.after(() => server.close());
  const browser = await chromium.launch({ channel: 'chrome', args: GPU_ARGS });
  t.after(() => browser.close());
  const page = await browser.newPage({ viewport: { width: 1280, height: 720 } });
  const base = server.resolvedUrls!.local[0];
  const errors: string[] = [];
  page.on('pageerror', e => errors.push(e.message));
  page.on('console', m => { if (m.type() === 'error') errors.push(m.text()); });
  const wasm = new Set<string>();
  await page.route('**/*', route => {
    const url = route.request().url();
    if (url.startsWith(base)) {
      if (url.endsWith('.wasm')) wasm.add(url);
      return route.continue();
    }
    if (url === 'https://tiles.openfreemap.org/styles/liberty') return route.fulfill({ json: {
      version: 8,
      sources: { dot: { type: 'geojson', data: { type: 'Point', coordinates: [0, 0] } } },
      layers: [
        { id: 'paper', type: 'background', paint: { 'background-color': '#112233' } },
        { id: 'dot', type: 'circle', source: 'dot', paint: { 'circle-color': '#ff4400', 'circle-radius': 28 } },
      ],
    } });
    return route.abort();
  });
  const select = page.locator('#top-b .engine');
  const ready = async () => {
    try {
      await page.waitForFunction(() => document.querySelector('#top-b .stats')?.textContent?.includes('Loaded in'), null, { timeout: 12000 });
    } catch (e) {
      console.error(await page.locator('#top-b').innerText(), errors);
      throw e;
    }
  };
  // The status is that of one pane, and a slow machine can take longer to show the picture.
  const shows = async (side: string, color: number[]) => {
    const read = () => page.locator('#pane-' + side + ' .maplibregl-canvas').evaluate(canvas => {
      const picture = canvas.previousElementSibling as HTMLCanvasElement;
      const ctx = document.createElement('canvas').getContext('2d')!;
      ctx.drawImage(picture, -picture.width / 2, -picture.height / 2);
      return [...ctx.getImageData(0, 0, 1, 1).data];
    });
    const end = performance.now() + 12000;
    let found = await read();
    while (String(found) !== String(color) && performance.now() < end) {
      await page.waitForTimeout(50);
      found = await read();
    }
    assert.deepEqual(found, color, `the center of pane ${side}`);
  };
  await page.goto(base + '#map=4/0/0&layout=two-up&style=liberty&a=continuous&b=continuous');
  await ready();
  assert.equal(wasm.size, 1);
  await select.selectOption('webgpu');
  await ready();
  assert.equal(await select.inputValue(), 'webgpu');
  assert.equal(wasm.size, 2);
  await shows('a', [255, 68, 0, 255]);
  await shows('b', [255, 68, 0, 255]);
  // Pan far enough to leave only the background at the center of both panes.
  await page.mouse.move(940, 380);
  await page.mouse.down();
  await page.mouse.move(1060, 380, { steps: 8 });
  await page.mouse.up();
  await page.waitForFunction(() => [...document.querySelectorAll('.maplibregl-canvas')].every(canvas => {
    const picture = canvas.previousElementSibling as HTMLCanvasElement;
    const ctx = document.createElement('canvas').getContext('2d')!;
    ctx.drawImage(picture, -picture.width / 2, -picture.height / 2);
    return ctx.getImageData(0, 0, 1, 1).data[0] === 17;
  }));
  await page.goto(base + '?switch#map=4/0/0&layout=two-up&style=liberty&a=continuous&b=webgpu');
  await ready();
  assert.equal(await select.inputValue(), 'webgpu');
  await page.locator('#projection [data-value=globe]').click();
  await page.waitForFunction(() => document.querySelector<HTMLOptionElement>('#top-b option[value=webgpu]')?.disabled);
  await ready();
  assert.equal(await select.inputValue(), 'continuous');
  await page.locator('#projection [data-value=flat]').click();
  await page.waitForFunction(() => document.querySelector<HTMLSelectElement>('#top-b .engine')?.value === 'webgpu');
  await ready();
  await shows('b', [255, 68, 0, 255]);
  await select.selectOption('continuous');
  await ready();
  await shows('b', [255, 68, 0, 255]);
  await page.goto(base + '?projection#map=4/0/0&layout=single&style=liberty&view=EPSG:8857&b=webgpu');
  await ready();
  assert.equal(await select.inputValue(), 'continuous');
  assert.match(await page.locator('#top-b .stats').innerText(), /CPU for this projection/);

  // Many buildings at once. A fallback can still produce the right pixels, so check the selected engine too.
  const liberty = 'https://tiles.openfreemap.org/styles/liberty';
  await page.route(liberty, route => route.fulfill({ json: buildings() }));
  await page.goto(base + '?buildings#map=14/0/0&layout=single&style=liberty&b=webgpu');
  await ready();
  assert.equal(await select.inputValue(), 'webgpu', await page.locator('#top-b .stats').innerText());
  // Roofs are a little lighter than their color.
  await shows('b', [255, 83, 8, 255]);
  await page.unroute(liberty);

  // Simulate a failed download of the separate prototype module.
  const gpuUrl = [...wasm][1];
  await page.route(gpuUrl, route => route.fulfill({ contentType: 'application/wasm', body: 'invalid' }));
  await page.goto(base + '?broken#map=4/0/0&layout=single&style=liberty&b=webgpu');
  await ready();
  assert.equal(await select.inputValue(), 'continuous');
  assert.match(await page.locator('#top-b .stats').innerText(), /WebGPU unavailable/);
  await shows('b', [255, 68, 0, 255]);
  await page.unroute(gpuUrl);

  // A shared URL still works in a browser without WebGPU.
  await page.addInitScript(() => Object.defineProperty(navigator, 'gpu', { value: undefined }));
  await page.goto(base + '?cpu#map=4/0/0&layout=single&style=liberty&b=webgpu');
  await ready();
  assert.equal(await select.inputValue(), 'continuous');
  assert.match(await page.locator('#top-b .stats').innerText(), /WebGPU unavailable: This browser does not support it/);
  await shows('b', [255, 68, 0, 255]);
  assert.deepEqual(errors, []);
});

test('failed downloads keep WebGPU, retry with delays and recover', async t => {
  const server = await preview({ root: import.meta.dirname, preview: { port: 0, host: '127.0.0.1' } });
  t.after(() => server.close());
  const browser = await chromium.launch({ channel: 'chrome', args: GPU_ARGS });
  t.after(() => browser.close());
  const page = await browser.newPage({ viewport: { width: 1280, height: 720 } });
  const base = server.resolvedUrls!.local[0];
  let failing: (attempt: number) => boolean = () => false;
  let tiles = new Map<string, number>();
  await page.route('**/*', route => {
    const url = route.request().url();
    if (url.startsWith(base)) return route.continue();
    if (url === 'https://tiles.openfreemap.org/styles/liberty') return route.fulfill({ json: {
      version: 8,
      sources: { v: { type: 'vector', tiles: ['https://tiles.test/{z}/{x}/{y}'], maxzoom: 14 } },
      layers: [
        { id: 'paper', type: 'background', paint: { 'background-color': '#112233' } },
        { id: 'v', type: 'fill', source: 'v', 'source-layer': 'v' },
      ],
    } });
    if (!url.startsWith('https://tiles.test/')) return route.abort();
    const attempt = (tiles.get(url) ?? 0) + 1;
    tiles.set(url, attempt);
    // An empty body is an empty vector tile.
    return failing(attempt) ? route.fulfill({ status: 503 }) : route.fulfill({ body: '', headers: { 'access-control-allow-origin': '*' } });
  });
  const stats = page.locator('#top-b .stats');
  const says = (text: string) => page.waitForFunction(
    text => document.querySelector('#top-b .stats')?.textContent?.includes(text), text, { timeout: 12000 });
  for (const engine of ['webgpu', 'continuous']) {
    // Every tile fails once.
    tiles = new Map();
    failing = attempt => attempt === 1;
    await page.goto(base + `?once-${engine}#map=4/0/0&layout=single&style=liberty&b=${engine}`);
    await says('Some downloads failed, retrying');
    await says('Loaded in');
    assert.doesNotMatch(await stats.innerText(), /failed|unavailable/);
    assert.equal(await page.locator('#top-b .engine').inputValue(), engine);
    assert.ok(tiles.size > 0 && [...tiles.values()].every(n => n === 2));

    // Nothing arrives. In the first 2.5 seconds each tile is requested now and after one second.
    tiles = new Map();
    failing = () => true;
    await page.goto(base + `?never-${engine}#map=4/0/0&layout=single&style=liberty&b=${engine}`);
    await says('Some downloads failed, retrying');
    await page.waitForTimeout(2500);
    assert.equal(await page.locator('#top-b .engine').inputValue(), engine);
    assert.ok([...tiles.values()].every(n => n <= 3), JSON.stringify([...tiles]));
  }
});

test('a lost GPU device is replaced, and the CPU draws until WebGPU works again', async t => {
  const server = await preview({ root: import.meta.dirname, preview: { port: 0, host: '127.0.0.1' } });
  t.after(() => server.close());
  const browser = await chromium.launch({ channel: 'chrome', args: GPU_ARGS });
  t.after(() => browser.close());
  const page = await browser.newPage({ viewport: { width: 1280, height: 720 } });
  const base = server.resolvedUrls!.local[0];
  await page.route('**/*', route => {
    const url = route.request().url();
    if (url.startsWith(base)) return route.continue();
    if (url !== 'https://tiles.openfreemap.org/styles/liberty') return route.abort();
    return route.fulfill({ json: { version: 8, sources: {}, layers: [{ id: 'paper', type: 'background', paint: { 'background-color': '#112233' } }] } });
  });
  const select = page.locator('#top-b .engine');
  const shows = (engine: string, text: string) => page.waitForFunction(([engine, text]) =>
    document.querySelector<HTMLSelectElement>('#top-b .engine')?.value === engine &&
    document.querySelector('#top-b .stats')?.textContent?.includes(text), [engine, text], { timeout: 12000 });
  await page.goto(base + '#map=4/0/0&layout=single&style=liberty&b=continuous');
  await shows('continuous', 'Loaded in');
  // Report a loss without waiting for a real one. The renderer ignores devices it destroyed itself.
  type Fake = { devices: number; broken: boolean; lose: () => void };
  const workers = page.workers();
  for (const worker of workers) await worker.evaluate(() => {
    const fake = (self as unknown as { fake: Fake }).fake = { devices: 0, broken: false, lose() {} };
    const { requestDevice } = GPUAdapter.prototype;
    GPUAdapter.prototype.requestDevice = async function (...args) {
      if (fake.broken) throw new Error('No device');
      const device = await requestDevice.apply(this, args);
      fake.devices++;
      Object.defineProperty(device, 'lost', { value: new Promise(resolve => {
        fake.lose = () => resolve({ reason: 'unknown', message: 'Simulated' });
      }) });
      return device;
    };
  });
  await select.selectOption('webgpu');
  await shows('webgpu', 'Loaded in');
  const counts = await Promise.all(workers.map(w => w.evaluate(() => (self as unknown as { fake: Fake }).fake.devices)));
  const worker = workers[counts.indexOf(1)];
  await worker.evaluate(() => (self as unknown as { fake: Fake }).fake.lose());
  while (await worker.evaluate(() => (self as unknown as { fake: Fake }).fake.devices) < 2) await page.waitForTimeout(50);
  await shows('webgpu', 'Loaded in');

  await worker.evaluate(() => {
    const { fake } = self as unknown as { fake: Fake };
    fake.broken = true;
    fake.lose();
  });
  await shows('continuous', 'Loaded in');
  assert.match(await page.locator('#top-b .stats').innerText(), /WebGPU unavailable: No device|WebGPU unavailable: The GPU device was lost/);
  assert.match(page.url(), /b=webgpu/, 'a reload tries WebGPU again');
  await worker.evaluate(() => { (self as unknown as { fake: Fake }).fake.broken = false; });
  await shows('webgpu', 'Loaded in');
  assert.doesNotMatch(await page.locator('#top-b .stats').innerText(), /unavailable/);
});
