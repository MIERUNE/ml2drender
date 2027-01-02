// The package against real WebGL.
import { type Browser, expect, type Page } from '@playwright/test';
import { installInContext, test } from '@ml2d/testing/playwright';
import type { Map as GLMap } from 'maplibre-gl';
import pixelmatch from 'pixelmatch';
import { PNG } from 'pngjs';

declare global {
  interface Window { map: GLMap; center: [number, number]; events: string[]; hits: number }
}

const SIZE = { width: 900, height: 600 };
// The defaults of GL JS's own render tests.
const THRESHOLD = 0.1285;
const ALLOWED = 0.00025;

async function open(browser: Browser, mode: 'webgl' | 'settled' | 'none') {
  const context = await browser.newContext({ viewport: SIZE });
  const check = mode === 'webgl' ? () => {} : await installInContext(context, { mode });
  const page = await context.newPage();
  await page.goto('/app.html');
  await page.waitForFunction(() => window.events?.includes('idle'));
  return { page, check, close: () => context.close() };
}

/** Changes the map and waits until it has settled. */
async function change(page: Page, action: () => void) {
  await page.evaluate(`new Promise((resolve) => { window.map.once('idle', resolve); (${action})(); })`);
}

function differentPixels(left: Buffer, right: Buffer): number {
  const [a, b] = [PNG.sync.read(left), PNG.sync.read(right)];
  return pixelmatch(a.data, b.data, undefined, a.width, a.height, { threshold: THRESHOLD });
}

const pictures: Record<string, () => void> = {
  'initial load': () => { window.map.triggerRepaint(); },
  'jump': () => { window.map.jumpTo({ center: [window.center[0] + 0.004, window.center[1]], zoom: 15.2 }); },
  'padding with bearing': () => { window.map.jumpTo({ bearing: 20, padding: { left: 200, top: 0, right: 0, bottom: 0 } }); },
  'pitch with bearing': () => { window.map.jumpTo({ pitch: 40, bearing: 20 }); },
  'max pitch': () => { window.map.jumpTo({ pitch: 60, bearing: 15 }); },
  'steep pitch with sky': () => {
    window.map.setMaxPitch(85);
    window.map.setSky({
      'sky-color': '#199EF3',
      'sky-horizon-blend': 0.5,
      'horizon-color': '#ffffff',
      'horizon-fog-blend': 0.5,
      'fog-color': '#0000ff',
      'fog-ground-blend': 0.5,
    });
    window.map.jumpTo({ pitch: 75, bearing: 15 });
  },
  'layer add and paint edit': () => {
    window.map.addSource('pin', { type: 'geojson', data: { type: 'Point', coordinates: window.center } });
    window.map.addLayer({ id: 'pin', type: 'circle', source: 'pin', paint: { 'circle-radius': 40, 'circle-color': 'red' } });
    window.map.setPaintProperty('pin', 'circle-color', 'blue');
  },
  'addImage': () => {
    const data = new Uint8Array(40 * 40 * 4);
    for (let i = 0; i < data.length; i += 4) data.set([255, i % 256, 0, 255], i);
    window.map.addImage('square', { width: 40, height: 40, data });
    window.map.addSource('icon', { type: 'geojson', data: { type: 'Point', coordinates: window.center } });
    window.map.addLayer({ id: 'icon', type: 'symbol', source: 'icon', layout: { 'icon-image': 'square', 'icon-allow-overlap': true } });
  },
  'setGlyphs': () => { window.map.setGlyphs(`${location.origin}/font2/{fontstack}/{range}.pbf`); },
  'setFeatureState': () => {
    window.map.addSource('state', { type: 'geojson', data: { type: 'Feature', id: 1, properties: {}, geometry: { type: 'Point', coordinates: window.center } } });
    window.map.addLayer({
      id: 'state', type: 'circle', source: 'state',
      paint: { 'circle-radius': 60, 'circle-color': ['case', ['boolean', ['feature-state', 'on'], false], 'red', 'blue'] },
    });
    window.map.setFeatureState({ source: 'state', id: 1 }, { on: true });
  },
};

const unsupported: Record<string, [action: () => void, message: RegExp]> = {
  'pitched asymmetric padding': [() => {
    window.map.jumpTo({ pitch: 40, padding: { left: 200, top: 0, right: 0, bottom: 0 } });
  }, /pitched map with asymmetric padding/],
  'pitched fov': [() => {
    window.map.setPitch(40);
    window.map.setVerticalFieldOfView(50);
  }, /pitched map with setVerticalFieldOfView/],
  'roll': [() => { window.map.setRoll(15); }, /A rolled map/],
  'fill-extrusion': [() => {
    window.map.addLayer({ id: 'buildings', type: 'fill-extrusion', source: 'maplibre', 'source-layer': 'building', paint: { 'fill-extrusion-height': 20 } });
  }, /fill-extrusion layer 'buildings'/],
  'terrain': [() => {
    window.map.addSource('dem', { type: 'raster-dem', tiles: ['/dem/{z}/{x}/{y}.png'], tileSize: 256 });
    window.map.setTerrain({ source: 'dem' });
  }, /Terrain/],
  'canvas source': [() => {
    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = 10;
    const [x, y] = window.center;
    window.map.addSource('canvas', { type: 'canvas', canvas, animate: false, coordinates: [[x, y + 0.01], [x + 0.01, y + 0.01], [x + 0.01, y], [x, y]] } as never);
    window.map.addLayer({ id: 'canvas', type: 'raster', source: 'canvas' });
  }, /canvas source 'canvas'/],
  'custom layer': [() => { window.map.addLayer({ id: 'three', type: 'custom', render() {} }); }, /custom layer 'three'/],
};

for (const mode of ['settled', 'none'] as const) {
  test(`${mode}: the same events and click hits as WebGL`, async ({ browser }) => {
    const seen = await Promise.all((['webgl', mode] as const).map(async (each) => {
      const { page, check, close } = await open(browser, each);
      await page.mouse.click(700, 300);
      const result = await page.evaluate(() => ({ events: [...new Set(window.events)], hits: window.hits }));
      check();
      await close();
      return result;
    }));
    expect(seen[0].hits).toBeGreaterThan(0);
    expect(seen[1]).toEqual(seen[0]);
  });
}

test('settled fetches each tile, sprite and remote GeoJSON only once', async ({ page }) => {
  const counts = new Map<string, number>();
  const duplicates: string[] = [];
  await page.route('**/*', async (route) => {
    const url = route.request().url();
    const { pathname } = new URL(url);
    if (pathname === '/points.geojson') {
      const seen = (counts.get(url) ?? 0) + 1;
      counts.set(url, seen);
      if (seen > 1) {
        duplicates.push(url);
        return route.fulfill({ status: 500, body: 'duplicate request' });
      }
      return route.fulfill({
        contentType: 'application/json',
        body: JSON.stringify({
          type: 'FeatureCollection',
          features: [{ type: 'Feature', properties: {}, geometry: { type: 'Point', coordinates: [13.425, 52.496] } }],
        }),
      });
    }
    if (pathname.startsWith('/tiles/') || pathname.startsWith('/sprites/') || pathname.startsWith('/font/') || pathname === '/style.json') {
      const seen = (counts.get(url) ?? 0) + 1;
      counts.set(url, seen);
      if (seen > 1) {
        duplicates.push(url);
        return route.fulfill({ status: 500, body: 'duplicate request' });
      }
    }
    return route.fallback();
  });

  await page.goto('/app.html');
  await page.waitForFunction(() => window.events?.includes('idle'));
  await change(page, () => {
    window.map.addSource('remote-points', { type: 'geojson', data: `${location.origin}/points.geojson` });
    window.map.addLayer({ id: 'remote-points', type: 'circle', source: 'remote-points', paint: { 'circle-radius': 24, 'circle-color': '#ff0066' } });
  });

  const paintedRemotePoint = await page.evaluate(() => {
    const canvas = window.map.getCanvas();
    const { data } = canvas.getContext('2d')!.getImageData(0, 0, canvas.width, canvas.height);
    for (let i = 0; i < data.length; i += 4) {
      if (data[i] > 240 && data[i + 1] < 20 && data[i + 2] > 90 && data[i + 2] < 120) return true;
    }
    return false;
  });
  expect(paintedRemotePoint).toBe(true);
  expect(duplicates).toEqual([]);
  expect([...counts.keys()].some((url) => url.includes('/tiles/'))).toBe(true);
  expect([...counts.keys()].some((url) => url.includes('/sprites/bright-v9.json'))).toBe(true);
  expect([...counts.keys()].some((url) => url.includes('/sprites/bright-v9.png'))).toBe(true);
  expect([...counts.keys()].some((url) => url.endsWith('/points.geojson'))).toBe(true);
});

test('settled calls custom addProtocol handler only once per URL', async ({ browser }) => {
  const context = await browser.newContext({ viewport: SIZE });
  const check = await installInContext(context, { mode: 'settled', protocols: ['mock'] });
  const page = await context.newPage();
  await page.goto('/app.html');
  await page.waitForFunction(() => window.events?.includes('idle'));
  const calls = await page.evaluate(async () => {
    const moduleUrl = '/maplibre-gl/maplibre-gl.mjs';
    const gl = await import(moduleUrl) as {
      addProtocol(scheme: string, handler: (req: { url: string }) => Promise<{ data: ArrayBuffer }>): void;
      removeProtocol(scheme: string): void;
    };
    const seen: Record<string, number> = {};
    gl.addProtocol('mock', async ({ url }) => {
      seen[url] = (seen[url] ?? 0) + 1;
      const real = url.replace(/^mock:\/\//, `${location.origin}/`);
      const response = await fetch(real);
      return { data: await response.arrayBuffer() };
    });
    await new Promise<void>((resolve) => {
      window.map.once('idle', () => resolve());
      window.map.addSource('proto', { type: 'vector', tiles: ['mock://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14 });
      window.map.addLayer({ id: 'proto-water', type: 'fill', source: 'proto', 'source-layer': 'water', paint: { 'fill-color': '#00ccff' } });
    });
    gl.removeProtocol('mock');
    return seen;
  });
  check();
  await context.close();
  expect(Object.keys(calls).length).toBeGreaterThan(0);
  expect(Object.values(calls).every((count) => count === 1)).toBe(true);
});

test('settled wraps Thai labels at word boundaries', async ({ page }) => {
  // GL JS can supply a single glyph per code point for this name, without combined glyphs.
  const text = 'โรงพยาบาลนครนายก';
  await page.route('**/style.json', route => route.fulfill({ json: {
    version: 8,
    sources: { p: { type: 'geojson', data: { type: 'Point', coordinates: [13.425, 52.496] } } },
    layers: [{ id: 'l', type: 'symbol', source: 'p', layout: {
      'text-field': text, 'text-font': ['sans-serif'], 'text-max-width': 5, 'text-line-height': 3,
    } }],
  } }));
  await page.goto('/app.html');
  await page.waitForFunction(() => window.events?.includes('idle'));
  const lines = await page.evaluate(() => {
    const canvas = window.map.getCanvas();
    const { data } = canvas.getContext('2d')!.getImageData(0, 0, canvas.width, canvas.height);
    const rows = new Set<number>();
    for (let i = 3; i < data.length; i += 4) if (data[i]) rows.add(Math.floor(i / (4 * canvas.width)));
    return [...rows].filter((y, i, all) => !i || y - all[i - 1] > 16).length;
  });
  expect(lines).toBeGreaterThan(1);
});

for (const [name, action] of Object.entries(pictures)) {
  test(`settled: ${name} looks like WebGL`, async ({ browser }, info) => {
    const [webgl, settled] = await Promise.all((['webgl', 'settled'] as const).map(async (mode) => {
      const { page, check, close } = await open(browser, mode);
      await change(page, action);
      const png = await page.screenshot();
      await info.attach(mode, { body: png, contentType: 'image/png' });
      check();
      await close();
      return png;
    }));
    // Tilted fill edges round slightly differently between software and GPU rasterizers (~0.03–0.06% on dense Berlin).
    const allowed = name.includes('pitch') ? 0.001 : ALLOWED;
    expect(differentPixels(webgl, settled)).toBeLessThanOrEqual(allowed * SIZE.width * SIZE.height);
  });
}

for (const [name, [action, message]] of Object.entries(unsupported)) {
  test(`settled: ${name} fails and is named`, async ({ browser }) => {
    const { page, check, close } = await open(browser, 'settled');
    await page.evaluate(`(${action})()`);
    await expect(() => expect(check).toThrow(message)).toPass({ timeout: 5000 });
    await close();
  });
}
