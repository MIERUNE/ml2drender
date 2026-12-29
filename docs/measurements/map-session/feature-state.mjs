// Run against either checkout from its root after pnpm build:wasm.
// Count only feature state transfers. Compare each frame with a fresh draw.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const native = process.argv.includes('--native');
const timing = process.argv.includes('--time');
const pkg = native ? 'ml2drender-node' : 'ml2drender';
const { createMapSession } = await import(pathToFileURL(resolve(`packages/${pkg}/src/index.ts`)).href);
const wasm = native ? undefined : await WebAssembly.compile(readFileSync('packages/ml2drender/wasm/ml2drender_wasm.wasm'));
const lengths = [];
const bases = [];

function instrument() {
  if (timing) return () => {};
  if (native) {
    const require = createRequire(import.meta.url);
    const { Renderer } = require(resolve(`packages/${pkg}/native/ml2drender.${process.platform}-${process.arch}.node`));
    const name = Renderer.prototype.syncFeatureStates ? 'syncFeatureStates' : 'setFeatureStates';
    const original = Renderer.prototype[name];
    Renderer.prototype[name] = function (...args) {
      lengths.push(Buffer.byteLength(args.at(-1) ?? ''));
      bases.push(args.length === 2 ? args[0] : 0);
      return original.apply(this, args);
    };
    return () => { Renderer.prototype[name] = original; };
  }
  const original = WebAssembly.instantiate;
  WebAssembly.instantiate = async module => {
    const { exports } = await original(module);
    const wrapped = { ...exports };
    for (const name of ['renderer_set_feature_states', 'renderer_sync_feature_states']) {
      if (exports[name]) wrapped[name] = (...args) => {
        lengths.push(args.at(-1));
        bases.push(args.length === 4 ? args[1] : 0);
        return exports[name](...args);
      };
    }
    return { exports: wrapped };
  };
  return () => { WebAssembly.instantiate = original; };
}

const style = {
  version: 8,
  sources: {
    s: {
      type: 'geojson',
      data: { type: 'Feature', id: 42, properties: {}, geometry: { type: 'Point', coordinates: [0, 0] } },
    },
  },
  layers: [{
    id: 'dots', type: 'circle', source: 's',
    paint: { 'circle-color': ['case', ['boolean', ['feature-state', 'selected'], false], '#ff5522', '#0077bb'] },
  }],
};
const view = { center: [0, 0], zoom: 1, width: 64, height: 64 };
const scoped = process.argv.includes('--overlay');
const base = { version: 8, sources: {}, layers: [] };
const fragment = { sources: style.sources, layers: style.layers };
const snapshot = featureState => scoped
  ? { style: base, view, overlays: [{ scope: 'pins', style: fragment, featureState }] }
  : { style, view, featureState };
const sum = values => values.reduce((total, length) => total + length, 0);
const restore = instrument();
console.log(timing ? 'entries,p50_ms,p95_ms' : 'entries,operation,submit_status,submit_calls,submit_bytes,render_calls,render_bytes,transfer,input_json_bytes,center_rgba');
try {
  for (const count of [1000, 10000]) {
    const session = createMapSession({ wasm, immutable: true });
    try {
      const all = Array.from({ length: count }, (_, id) => ({ source: 's', id, state: { selected: true } }));
      const changed = all.with(42, { source: 's', id: 42, state: { selected: false } });
      if (timing) {
        const times = [];
        for (let i = 0; i < 112; i++) {
          const input = snapshot(i % 2 ? changed : all);
          const start = performance.now();
          const result = await session.submit(input);
          const frame = await session.render(0);
          if (i >= 12) times.push(performance.now() - start);
          assert.equal(result.status, 'applied');
          assert.equal(frame.image.data[4 * (32 * 64 + 32)], i % 2 ? 0 : 255);
        }
        times.sort((a, b) => a - b);
        console.log([count, times[49].toFixed(3), times[94].toFixed(3)].join(','));
        continue;
      }
      for (const [step, featureState] of [['initial', all], ['unchanged', all], ['toggle_42', changed], ['remove_42', changed.toSpliced(42, 1)]]) {
        lengths.length = bases.length = 0;
        const { status } = await session.submit(snapshot(featureState));
        const submitted = lengths.splice(0);
        assert.equal(status, step === 'unchanged' ? 'unchanged' : 'applied');
        const frame = await session.render(0);
        assert(frame);
        const offset = 4 * (32 * 64 + 32);
        const rgba = Buffer.from(frame.image.data.slice(offset, offset + 4)).toString('hex');
        assert.equal(rgba, featureState === all ? 'ff5522ff' : '0077bbff');
        console.log([
          count, step, status, submitted.length, sum(submitted), lengths.length, sum(lengths),
          bases.length === 0 ? 'none' : bases[0] ? 'patch' : 'full',
          Buffer.byteLength(JSON.stringify(featureState)), rgba,
        ].join(','));
        const fresh = createMapSession({ wasm });
        try {
          assert.equal((await fresh.submit(snapshot(featureState))).status, 'applied');
          assert.deepEqual(frame.image.data, (await fresh.render(0)).image.data);
        } finally {
          fresh.dispose();
        }
      }
    } finally {
      session.dispose();
    }
  }
} finally {
  restore();
}
