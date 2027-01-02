// The package against real WebGL.
import { expect, type Page } from '@playwright/test';
import { test } from '@ml2d/testing/playwright';
import { differentPixels, MAX_DIFFERENT, open } from './page.ts';

/** Changes the map and waits until it has settled. */
async function change(page: Page, action: () => void) {
  await page.evaluate(`new Promise((resolve) => { window.map.once('idle', resolve); (${action})(); })`);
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
  'setSprite': () => { window.map.setSprite(`${location.origin}/sprites/basic-v9`); },
  'sprite images updated and removed': () => {
    const { map } = window;
    for (const [i, id] of map.listImages().entries()) {
      if (i % 3 === 0) map.removeImage(id);
      if (i % 3 !== 1) continue;
      const { data: { width, height }, pixelRatio } = map.getImage(id);
      const data = new Uint8Array(width * height * 4);
      for (let at = 0; at < data.length; at += 4) data.set([200, 0, 90, 255], at);
      map.updateImage(id, { width, height, data });
      if (pixelRatio !== 1) throw new Error('the fixture has pixel ratio 1');
    }
    // `updateImage` alone does not draw a frame.
    map.triggerRepaint();
  },
  // The sprite stays the one of the first pixel ratio. The fixtures have no other. Tiles that GL JS loaded
  // before keep sharp icon edges until they load again.
  'setPixelRatio': () => {
    window.map.setPixelRatio(2);
    window.map.refreshTiles('maplibre');
  },
  'setMissingStyleImageResolver': () => {
    const { map } = window;
    map.setMissingStyleImageResolver(async (id) => {
      await new Promise((resolve) => setTimeout(resolve, 50));
      map.addImage(id, { width: 20, height: 20, data: new Uint8Array(20 * 20 * 4).fill(200) });
    });
    map.addSource('icon', { type: 'geojson', data: { type: 'Point', coordinates: window.center } });
    map.addLayer({ id: 'icon', type: 'symbol', source: 'icon', layout: { 'icon-image': 'unknown', 'icon-allow-overlap': true } });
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
  // GL JS 6 draws no icon here. ml2drender, which has the image, would.
  'image added on styleimagemissing': [() => {
    const { map } = window;
    map.on('styleimagemissing', ({ id }) => { map.addImage(id, { width: 20, height: 20, data: new Uint8Array(20 * 20 * 4).fill(200) }); });
    map.addSource('icon', { type: 'geojson', data: { type: 'Point', coordinates: window.center } });
    map.addLayer({ id: 'icon', type: 'symbol', source: 'icon', layout: { 'icon-image': 'unknown', 'icon-allow-overlap': true } });
  }, /image 'unknown' was added after a tile had asked for it/],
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
    const allowed = name.includes('pitch') ? 4 * MAX_DIFFERENT : MAX_DIFFERENT;
    expect(differentPixels(webgl, settled)).toBeLessThanOrEqual(allowed);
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

test('settled: the sprite is requested once', async ({ page }) => {
  const requests: string[] = [];
  page.on('request', (request) => { if (request.url().includes('/sprites/')) requests.push(new URL(request.url()).pathname); });
  await page.goto('/app.html');
  await page.waitForFunction(() => window.events?.includes('idle'));
  expect(requests.sort()).toEqual(['/sprites/bright-v9.json', '/sprites/bright-v9.png']);
});
