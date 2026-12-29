// The Vitest entry point in browser mode, as a user would set it up.
import { Map as GLMap, setWorkerUrl } from 'maplibre-gl';
import workerUrl from 'maplibre-gl/dist/maplibre-gl-worker.mjs?url';
import { expect, inject, test } from 'vitest';

setWorkerUrl(workerUrl);

test('paints the settled map without WebGL', async () => {
  const container = document.createElement('div');
  container.style.cssText = 'width: 400px; height: 300px';
  document.body.append(container);
  const map = new GLMap({ container, style: `${inject('origin')}/style.json`, center: [13.425, 52.496], zoom: 14 });
  await map.once('idle');

  expect(map.queryRenderedFeatures().length).toBeGreaterThan(0);
  const { data } = map.getCanvas().getContext('2d')!.getImageData(0, 0, 400, 300);
  expect(new Set(new Uint32Array(data.buffer)).size).toBeGreaterThan(50);
  map.remove();
});
