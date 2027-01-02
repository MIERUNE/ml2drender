// The GL JS API without WebGL: the same answers, events, HTML and picture as with it.
import { expect, type Page } from '@playwright/test';
import { test } from '@ml2d/testing/playwright';
import type * as GL from 'maplibre-gl';
import { differentPixels, MAX_DIFFERENT, open } from './page.ts';

declare global {
  interface Window { gl: typeof GL; log: string[]; ends: number }
}

const EVENTS = [
  'movestart', 'moveend', 'zoomstart', 'zoomend', 'rotatestart', 'rotateend', 'dragstart', 'dragend', 'boxzoomstart', 'boxzoomend',
  'click', 'dblclick', 'resize', 'style.load', 'error',
] as const;

/** Runs `action`, then waits for the end of the camera movement it starts. */
async function moved(page: Page, action: () => Promise<unknown>) {
  const before = await page.evaluate(() => window.ends);
  await action();
  await page.waitForFunction((count) => window.ends > count && !window.map.isMoving(), before);
}

async function drag(page: Page, from: [number, number], to: [number, number]) {
  await page.mouse.move(...from);
  await page.mouse.down();
  await page.mouse.move(...to, { steps: 5 });
  // Without a pause, the map keeps moving after the release by an amount that depends on timing.
  await page.waitForTimeout(300);
  await page.mouse.up();
}

/** Each returns what the API answered. */
const scenarios: Record<string, (page: Page) => Promise<unknown>> = {
  'controls': async (page) => {
    await page.evaluate(() => {
      const { gl, map } = window;
      map.addControl(new gl.NavigationControl({ visualizePitch: true }));
      map.addControl(new gl.FullscreenControl());
      map.addControl(new gl.GeolocateControl({}));
      map.addControl(new gl.GlobeControl());
      map.addControl(new gl.LogoControl());
      map.addControl(new gl.ScaleControl({ maxWidth: 120 }));
      map.addControl(new gl.AttributionControl({ compact: false, customAttribution: '© <b>Someone</b>' }));
      map.setBearing(40);
    });
    await moved(page, () => page.click('.maplibregl-ctrl-zoom-in'));
    await moved(page, () => page.click('.maplibregl-ctrl-compass'));
  },
  'markers and popups': async (page) => {
    await page.evaluate(() => {
      const { gl, map, center } = window;
      new gl.Marker({ color: 'blue', rotation: 45, offset: [150, 10], scale: 1.5 }).setLngLat(center).addTo(map);
      const marker = new gl.Marker({ draggable: true, className: 'dragged' }).setLngLat(center).addTo(map);
      marker.setPopup(new gl.Popup({ closeOnClick: false }).setHTML('<h3>Title</h3>'));
      marker.on('dragend', () => { window.log.push(`dropped ${marker.getLngLat()}`); });
      new gl.Popup({ className: 'closes' }).setLngLat([center[0] - 0.01, center[1]]).setText('closes on a click').addTo(map);
    });
    await drag(page, [450, 285], [550, 385]);
    await page.click('.dragged');
    await page.mouse.click(700, 500);
    return page.locator('.closes').count();
  },
  'gestures': async (page) => {
    await moved(page, () => drag(page, [450, 300], [350, 250]));
    await moved(page, () => page.mouse.dblclick(300, 300));
    await page.evaluate(() => { window.map.getCanvas().focus(); });
    await moved(page, () => page.keyboard.press('ArrowRight'));
    await moved(page, () => page.keyboard.press('Minus'));
    await page.keyboard.down('Shift');
    await moved(page, () => drag(page, [300, 200], [600, 420]));
    await page.keyboard.up('Shift');
  },
  'camera': async (page) => {
    await moved(page, () => page.evaluate(() => { window.map.easeTo({ zoom: 15.3, bearing: 15, duration: 200 }); }));
    await moved(page, () => page.evaluate(() => { window.map.flyTo({ center: [window.center[0] + 0.003, window.center[1]], zoom: 14.7, duration: 200 }); }));
    return page.evaluate(() => {
      const { map, center: [lng, lat] } = window;
      map.panBy([50, 20], { duration: 0 });
      map.setMaxBounds([[lng - 0.02, lat - 0.01], [lng + 0.02, lat + 0.01]]);
      map.fitBounds([[lng - 0.004, lat - 0.002], [lng + 0.004, lat + 0.002]], { padding: 40, duration: 0 });
      map.getContainer().style.width = '701px';
      map.resize();
      return [map.getBounds(), map.project([lng, lat]), map.unproject([10, 20]), map.cameraForBounds([[13, 52], [14, 53]])];
    });
  },
  'style edits and queries': (page) => page.evaluate(async () => {
    const { map, center: [lng, lat] } = window;
    const point = (id: number, dx: number) =>
      ({ type: 'Feature' as const, id, properties: {}, geometry: { type: 'Point' as const, coordinates: [lng + dx, lat] } });
    map.addSource('points', { type: 'geojson', data: { type: 'FeatureCollection', features: [point(1, 0), point(2, 0.004)] } });
    map.addLayer({ id: 'points', type: 'circle', source: 'points', paint: { 'circle-radius': 30, 'circle-color': ['global-state', 'color'] } });
    map.setGlobalStateProperty('color', 'green');
    const points = map.getSource<GL.GeoJSONSource>('points')!;
    points.updateData({ remove: [1], add: [point(3, -0.004)], update: [{ id: 2, newGeometry: point(2, 0.002).geometry }] });
    map.moveLayer('points', 'building');
    map.setLayerZoomRange('building', 18, 20);
    map.setFilter('points', ['!=', ['id'], 9]);
    map.setFeatureState({ source: 'points', id: 2 }, { on: true });
    map.removeFeatureState({ source: 'points', id: 2 }, 'on');
    map.removeLayer(map.getLayersOrder().at(-1)!);
    map.setPaintProperty('unknown', 'fill-color', 'red');
    await map.once('idle');
    return [
      map.getStyle(), map.getFeatureState({ source: 'points', id: 2 }), await points.getData(),
      map.queryRenderedFeatures().map(({ layer, id }) => [layer.id, id]), map.querySourceFeatures('maplibre', { sourceLayer: 'building' }).length,
    ];
  }),
  'clusters': (page) => page.evaluate(async () => {
    const { map, center: [lng, lat] } = window;
    const features = Array.from({ length: 40 }, (_, i) =>
      ({ type: 'Feature' as const, properties: { i }, geometry: { type: 'Point' as const, coordinates: [lng + (i % 8 - 4) * 0.002, lat + (Math.floor(i / 8) - 2) * 0.002] } }));
    map.addSource('clusters', { type: 'geojson', cluster: true, clusterRadius: 60, data: { type: 'FeatureCollection', features } });
    map.addLayer({ id: 'clusters', type: 'circle', source: 'clusters', paint: { 'circle-radius': ['step', ['get', 'point_count'], 10, 5, 25] } });
    await map.once('idle');
    const source = map.getSource<GL.GeoJSONSource>('clusters')!;
    const { cluster_id: id } = map.queryRenderedFeatures({ layers: ['clusters'] }).find(({ properties }) => properties.cluster)!.properties;
    return [await source.getClusterExpansionZoom(id), await source.getClusterLeaves(id, 50, 0), await source.getClusterChildren(id)];
  }),
  'setStyle': (page) => page.evaluate(async () => {
    window.map.setStyle('/style.json', { diff: false, transformStyle: (_, next) => ({ ...next, layers: next.layers.slice(0, 20) }) });
    await window.map.once('style.load');
  }),
  'layer events': async (page) => {
    await page.evaluate(() => {
      const { map, center } = window;
      map.addSource('pin', { type: 'geojson', data: { type: 'Point', coordinates: center } });
      map.addLayer({ id: 'pin', type: 'circle', source: 'pin', paint: { 'circle-radius': 40 } });
      for (const type of ['click', 'mouseenter', 'mouseleave'] as const) map.on(type, 'pin', () => { window.log.push(`pin ${type}`); });
      return map.once('idle').then(() => {});
    });
    await page.mouse.move(100, 100);
    await page.mouse.move(450, 300, { steps: 4 });
    await page.mouse.click(450, 300);
    await page.mouse.move(100, 100, { steps: 4 });
  },
};

for (const [name, run] of Object.entries(scenarios)) {
  test(`settled: the same ${name} as with WebGL`, async ({ browser }, info) => {
    const [webgl, settled] = await Promise.all((['webgl', 'settled'] as const).map(async (mode) => {
      const { page, check, close } = await open(browser, mode);
      await page.evaluate(async (events) => {
        const library = '/maplibre-gl/maplibre-gl.mjs';
        window.gl = await import(library) as typeof GL;
        window.log = [];
        window.ends = 0;
        window.map.on('moveend', () => { window.ends++; });
        for (const type of events) window.map.on(type, (event) => { window.log.push('error' in event ? `error ${event.error.message}` : type); });
      }, EVENTS);
      const answer = await run(page);
      await page.mouse.move(0, 599);
      await page.evaluate(() => new Promise<void>((resolve) => { window.map.once('idle', () => resolve()); window.map.triggerRepaint(); }));
      const state = await page.evaluate(() => ({
        camera: [...window.map.getCenter().toArray(), window.map.getZoom(), window.map.getBearing()],
        log: window.log,
        html: [...document.querySelectorAll('.maplibregl-control-container, .maplibregl-marker, .maplibregl-popup')].map((element) => element.outerHTML),
      }));
      const png = await page.screenshot();
      await info.attach(mode, { body: png, contentType: 'image/png' });
      check();
      await close();
      const { camera, ...seen } = state;
      return { png, camera, seen: { answer, ...seen } };
    }));
    expect(settled.seen).toEqual(webgl.seen);
    // An animation adds up rounding errors that depend on how many frames it got.
    for (const [i, value] of webgl.camera.entries()) expect(settled.camera[i]).toBeCloseTo(value, 9);
    expect(differentPixels(webgl.png, settled.png)).toBeLessThanOrEqual(MAX_DIFFERENT);
  });
}
