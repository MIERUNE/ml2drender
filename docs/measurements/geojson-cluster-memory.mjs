// Build both revisions with cargo build --locked --profile wasm -p ml2drender-wasm --target wasm32-unknown-unknown
// Run with node docs/measurements/geojson-cluster-memory.mjs before.wasm after.wasm
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { loadWasm } from '../../packages/ml2drender/src/wasm-bridge.ts';
import { check, outputText, withBytes, withOutput, withText } from '../../packages/ml2drender/src/wasm-memory.ts';

const modules = process.argv.slice(2).map(path => new WebAssembly.Module(readFileSync(path)));
assert.equal(modules.length, 2, 'Expected before.wasm and after.wasm');
const mib = 1024 ** 2;
const url = 'points.geojson';

function input(kind, count) {
  let seed = 2345;
  const random = () => ((seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0) / 2 ** 32 - 0.5);
  const points = Array.from({ length: count }, (_, i) => {
    if (kind === 'dense') return [random() * 0.03, random() * 0.03];
    if (kind === 'same') return [0, 0];
    if (kind === 'grid') return [(i % 100 - 50) * 1.5, (Math.floor(i / 100) - 50) * 1.2];
    return [random() * 360, random() * 156];
  });
  const reduce = kind === 'properties';
  const data = Buffer.from(JSON.stringify(reduce ? {
    type: 'FeatureCollection', features: points.map((coordinates, id) => ({
      type: 'Feature', id, properties: { weight: id % 5 - 2, code: String(id % 10) },
      geometry: { type: 'Point', coordinates },
    })),
  } : { type: 'MultiPoint', coordinates: points }));
  const style = JSON.stringify({
    version: 8,
    sources: { p: {
      type: 'geojson', data: url, cluster: true, clusterRadius: 50, maxzoom: 18, clusterMaxZoom: 16,
      generateId: true, clusterMinPoints: reduce ? 4 : 2,
      clusterProperties: reduce ? { sum: ['+', ['get', 'weight']], order: ['concat', ['get', 'code']] } : undefined,
    } },
    layers: [{ id: 'dots', source: 'p', type: 'circle', paint: {
      'circle-radius': 3, 'circle-color': ['case', ['has', 'cluster'], '#4455ff', '#aa1155'],
    } }],
  });
  return { style, data, center: points[0] };
}

async function run(module, { style, data, center }) {
  const w = await loadWasm(module, 256 * mib);
  const view = z => [...(z ? center : [0, 0]), z, 0, 256, 256, 1, 0, 0];
  const handle = withText(w, style, (p, l) => w.renderer_new(p, l, ...view(0)));
  check(w, handle);
  w.renderer_enable_feature_queries(handle);
  assert.equal(w.renderer_needs(handle), 1);
  w.clear_out();
  withText(w, url, (u, l) => withBytes(w, data, (p, k) => w.renderer_provide(handle, u, l, p, k, 1)));
  // Each source gets a fresh instance. Linear memory can only grow, so this
  // includes loading and indexing but excludes subsequent draws and queries.
  const peakMiB = w.memory.buffer.byteLength / mib;
  const outputs = [];
  for (const z of [0, 4, 9, 15, 18]) {
    if (z) check(w, w.renderer_set_view(handle, ...view(z)));
    assert.equal(w.renderer_needs(handle), 0);
    check(w, w.renderer_render(handle, 0));
    const pixels = withOutput(w, b => Buffer.from(b));
    assert.ok(pixels.some(Boolean), `Empty frame at z${z}`);
    const index = w.renderer_take_feature_index(handle);
    check(w, index);
    function query(op, clusterId) {
      const request = JSON.stringify({ op, source: 'p', clusterId, limit: 5, offset: 1 });
      return withText(w, request, (p, k) => {
        check(w, w.feature_index_query(index, p, k));
        return outputText(w);
      });
    }
    const hits = query('source');
    const features = JSON.parse(hits);
    assert.ok(features.length);
    const clusters = features.filter(h => h.properties.cluster);
    if (!z) assert.ok(clusters.length);
    const details = clusters.slice(0, 12).map(({ properties: { cluster_id: id } }) =>
      [query('clusterExpansionZoom', id), query('clusterChildren', id), query('clusterLeaves', id)]);
    outputs.push({ pixels, hits, details });
    w.feature_index_free(index);
  }
  w.renderer_free(handle);
  return { peakMiB, outputs };
}

for (const [kind, count] of [
  ['grid', 10000], ['world', 10000], ['dense', 50000], ['same', 50000],
  ['properties', 10000], ['world', 100000], ['world', 150000],
]) {
  const args = input(kind, count);
  const before = await run(modules[0], args);
  const after = await run(modules[1], args);
  assert.deepEqual(after.outputs, before.outputs, `Pixels or query results differ for ${kind} ${count}`);
  console.log(kind, count, { beforeMiB: before.peakMiB, afterMiB: after.peakMiB });
}
