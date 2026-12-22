// Run with a checkout of the control JS code as the argument. See README.md.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const control = pathToFileURL(resolve(process.argv[2], 'packages') + '/');
const trial = new URL('../../../packages/', import.meta.url);
const wasm = await WebAssembly.compile(readFileSync(new URL('ml2drender/wasm/ml2drender_wasm.wasm', trial)));
const view = { center: [0, 0], width: 64, height: 64, zoom: 2 };
const mode = process.argv[3] ?? 'anchor';
assert.ok(['anchor', 'small-update', 'large-update', 'default', 'membership'].includes(mode));
const label = 'x'.repeat(1024 * 1024);
const point = (label, x = 0) => ({
  type: 'geojson', data: { type: 'Feature', id: 42, properties: { label },
    geometry: { type: 'Point', coordinates: [x, 0] } },
});
const circle = (id, color) => ({
  id, type: 'circle', source: 'points', paint: { 'circle-radius': 8, 'circle-color': color },
});
const style = {
  version: 8, sources: { points: point(['small-update', 'membership'].includes(mode) ? label : '') },
  layers: Array.from({ length: 384 }, (_, i) => i === 12 ? circle('base12', '#ff0000')
    : { id: 'base' + i, type: 'background', layout: { visibility: 'none' } }),
};
const overlay = (x) => ({
  scope: 'tool', style: { version: 8, sources: { points: point(['small-update', 'membership'].includes(mode) ? '' : label, x) },
    layers: [circle('dot', '#00ff00')] },
});
const marker = overlay(0);
const defaultInput = color => ({
  style, view, overlays: [{ ...marker, style: { ...marker.style,
    state: { ink: { default: color } }, layers: [circle('dot', ['global-state', 'ink'])] } }],
});
const inputs = mode === 'membership' ? [{ style, view }, {
  style, view, overlays: [{ ...marker, beforeId: 'base16', style: {
    ...marker.style, state: { ink: { default: '#00ff00' } }, layers: [circle('dot', ['global-state', 'ink'])],
  } }],
}] : mode === 'default' ? ['#ff0000', '#00ff00'].map(defaultInput) : mode === 'anchor'
  ? ['base8', 'base16'].map(beforeId => ({ style, view, overlays: [{ ...marker, beforeId }] }))
  : [overlay(2.8125), marker].map(item => ({ style, view, overlays: [item] }));
console.log(mode);

function percentiles(values) {
  const sorted = values.toSorted((a, b) => a - b);
  return [0.5, 0.95].map(q => sorted[Math.ceil(q * sorted.length) - 1].toFixed(3)).join(' / ');
}

for (const pkg of ['ml2drender', 'ml2drender-node']) {
  const sessions = [];
  const rows = [[], []];
  try {
    for (const root of [control, trial]) {
      const { createMapSession } = await import(new URL(pkg + '/src/index.ts', root));
      sessions.push(createMapSession({ ...(pkg === 'ml2drender' ? { wasm } : {}),
        immutable: true, cache: { ttlMs: Infinity } }));
    }
    for (let i = 0; i < 50; i++) {
      const pixels = [];
      // Alternate which session goes first independently of the displayed color.
      for (const j of i % 4 < 2 ? [0, 1] : [1, 0]) {
        const start = performance.now();
        const outcome = await sessions[j].submit(inputs[i % 2]);
        const submitted = performance.now();
        const frame = await sessions[j].render();
        const end = performance.now();
        assert.equal(outcome.status, 'applied');
        assert.ok(frame && !frame.image.isLoading);
        if (i >= 10) rows[j].push([submitted - start, end - start]);
        pixels[j] = frame.image.data;
      }
      assert.deepEqual(pixels[0], pixels[1]);
      const center = (32 * 64 + 32) * 4;
      assert.deepEqual([...pixels[1].subarray(center, center + 4)], i % 2 ? [0, 255, 0, 255] : [255, 0, 0, 255]);
    }
    for (const [j, samples] of rows.entries()) {
      console.log(pkg, j ? 'patch' : 'control', 'submit ms', percentiles(samples.map(s => s[0])),
        'through render ms', percentiles(samples.map(s => s[1])));
    }
  } finally {
    for (const session of sessions) session.dispose();
  }
}
