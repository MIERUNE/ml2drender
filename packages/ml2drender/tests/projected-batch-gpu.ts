// Use the real WebGPU Wasm frame builder and hit index without a device.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { openPainter, type PainterOption } from '../src/gpu-painter.ts';
import { createMapSession, type SessionOptions } from '../src/index.ts';
import { checkBatches } from './projected-batches.ts';

const read = (path: string) => readFileSync(new URL(path, import.meta.url));
const module = await WebAssembly.compile(read('../wasm/ml2drender_webgpu.wasm'));
const crs = JSON.parse(read('../../../crates/epsg/data/6677.json').toString());
for (const refusal of ['never', 'once', 'always']) {
  let prepared = 0;
  const options: SessionOptions & PainterOption = {
    queryable: true, progressive: false,
    [openPainter]: async () => ({
      module, dispose() {},
      paint(_core, width, height, _restart, frame) {
        assert.ok(frame().byteLength);
        prepared++;
        if (refusal === 'always' || (refusal === 'once' && prepared === 1)) return { refused: 'Simulated GPU refusal' };
        return { bitmap: { width, height, close() {} }, pending: false };
      },
    }),
  };
  const session = createMapSession(options);
  try {
    await checkBatches(session, crs);
    assert.ok(prepared > 0);
    assert.equal(session.presented.getSnapshot()?.renderer, refusal === 'always' ? 'cpu' : 'webgpu');
  } finally {
    session.dispose();
  }
}
