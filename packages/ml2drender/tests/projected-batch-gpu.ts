// Use the real WebGPU Wasm frame builder and hit index without a device.
// Verifies that both WebGPU and CPU refusal fallback draw directly from the
// untiled projected batch via `renderer_batch` with identical ordered hits.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { openPainter, type PainterOption } from '../src/gpu-painter.ts';
import { createMapSession, MapRenderer, type SessionOptions } from '../src/index.ts';
import { checkBatches } from './projected-batches.ts';

const read = (path: string) => readFileSync(new URL(path, import.meta.url));
const module = await WebAssembly.compile(read('../wasm/ml2drender_webgpu.wasm'));
const crs = JSON.parse(read('../../../crates/epsg/data/6677.json').toString());

const hitsByMode: Record<string, unknown> = {};
for (const refusal of ['never', 'once', 'always'] as const) {
  let prepared = 0;
  const options: SessionOptions & PainterOption = {
    queryable: true, progressive: false,
    [openPainter]: async () => ({
      module, dispose() {},
      paint(_core, width, height, _restart, frame) {
        assert.ok(frame().byteLength);
        prepared++;
        if (refusal === 'always' || (refusal === 'once' && prepared === 1)) {
          return { refused: 'Simulated GPU refusal' };
        }
        return { bitmap: { width, height, close() {} }, pending: false };
      },
    }),
  };
  const session = createMapSession(options);
  try {
    await checkBatches(session, crs, style => MapRenderer.init(style, { wasm: module }));
    assert.ok(prepared > 0);
    assert.equal(session.presented.getSnapshot()?.renderer, refusal === 'always' ? 'cpu' : 'webgpu');

    // Compare ordered hits on the exact same EPSG:6677 batch between WebGPU and CPU fallback.
    const grid = { projjson: crs, tileMatrixSet: { origin: [-2097152, 2097152] as [number, number], extentAtZoom0: 4194304 } };
    const view = { center: [139.7667, 35.6824] as [number, number], zoom: 16, width: 256, height: 192, bearing: 15 };
    const style = {
      version: 8 as const,
      sources: { lots: { type: 'geojson' as const, data: { type: 'FeatureCollection' as const, features: [] } } },
      layers: [
        { id: 'lots', source: 'lots', type: 'fill' as const, paint: { 'fill-color': '#369' } },
        { id: 'edge', source: 'lots', type: 'line' as const, paint: { 'line-width': 2, 'line-color': '#111' } },
      ],
    };
    const shared: [number, number] = [-6032.123456789, -35230.987654321];
    const features = [1, 2].map(id => {
      const dx = id === 1 ? -15 : 15;
      return {
        type: 'Feature' as const, id, properties: {},
        geometry: {
          type: 'Polygon' as const,
          coordinates: [[shared, [shared[0] + dx, shared[1] + 10], [shared[0] + dx, shared[1] - 10], [shared[0], shared[1] - 10], shared]],
        },
      };
    });
    assert.equal((await session.submit({ style, crs: grid, view, batches: { lots: { revision: 1, features } } })).status, 'applied');
    const frame = (await session.render())!;
    assert.ok(session.presentFrame(frame, () => {}));
    const shown = session.presented.getSnapshot()!;
    assert.equal(shown.renderer, refusal === 'always' ? 'cpu' : 'webgpu');
    const probes = [shared, [shared[0] - 8, shared[1]], [shared[0] + 8, shared[1]]] as const;
    hitsByMode[refusal] = probes.map(xy =>
      shown.queryRenderedFeatures(shown.crsToScreen(xy)!).features.map(f => [f.layer.id, f.id]),
    );
  } finally {
    session.dispose();
  }
}

assert.deepEqual(hitsByMode.never, hitsByMode.always, 'WebGPU and direct CPU fallback must return identical ordered hits');
assert.deepEqual(hitsByMode.once, hitsByMode.always, 'Recovered GPU session must match CPU ordered hits');
console.log('ok: projected batches across WebGPU frame builder and direct CPU fallback');
