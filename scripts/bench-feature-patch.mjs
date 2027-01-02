// node scripts/bench-feature-patch.mjs [path/to/previous/packages/ml2drender/src/feature-set.ts]
// Median thread CPU milliseconds. Excludes setup, postMessage and drawing.
import assert from 'node:assert/strict';
import { pathToFileURL } from 'node:url';
import * as current from '../packages/ml2drender/src/feature-set.ts';

const previous = process.argv[2] ? await import(pathToFileURL(process.argv[2]).href) : current;
const point = (id, y = 0) => ({
  type: 'Feature', id, properties: { group: id % 47 },
  geometry: { type: 'Point', coordinates: [id / 1000, y] },
});
function cpu() {
  const { user, system } = process.threadCpuUsage();
  return (user + system) / 1000;
}

for (const count of [10_000, 100_000]) {
  const points = Array.from({ length: count }, (_, i) => point(i));
  const old = previous.FeatureSet.from(points);
  const base = current.FeatureSet.from(points);
  const moves = Array.from({ length: 400 }, (_, i) => point(i * (count === 10_000 ? 23 : 239), 1));
  const additions = Array.from({ length: 100 }, (_, i) => point(count + i));
  const remove = Array.from({ length: 100 }, (_, i) => count - 1 - i);
  const upsert = [...moves, ...additions];

  function individual() {
    let set = old;
    for (const id of remove) set = set.remove(id);
    for (const feature of moves) set = set.update(feature);
    for (const feature of additions) set = set.insert(feature);
    return set;
  }
  const batch = () => base.patch({ upsert, remove });
  const a = individual(), b = batch();
  // Different module versions have distinct private row prototypes.
  assert.deepEqual(structuredClone([...b.features()]), structuredClone([...a.features()]));
  assert.deepEqual(structuredClone(current.diffFeatures(b, base)), structuredClone(previous.diffFeatures(a, old)));

  function run(api, before, edit) {
    const start = cpu();
    const after = edit();
    const ready = cpu();
    const wire = api.transferFeatures(after, before);
    const delta = api.diffFeatures(after, before);
    const end = cpu();
    assert.equal(wire.kind, 'patch');
    assert.equal(wire.edits.reduce((n, e) => n + e.rows.added.length, 0), upsert.length);
    assert.equal(delta.kind, 'patch');
    assert.equal(delta.upsert.length, upsert.length);
    assert.equal(delta.remove.length, remove.length);
    return [ready - start, end - start];
  }
  const times = [[], []];
  for (let i = -3; i < 15; i++) {
    for (const j of i % 2 ? [0, 1] : [1, 0]) {
      const sample = j ? run(current, base, batch) : run(previous, old, individual);
      if (i >= 0) times[j].push(sample);
    }
  }
  const median = (samples, k) => samples.map(t => t[k]).sort((a, b) => a - b)[7].toFixed(3);
  console.table(times.map((samples, i) => ({
    count, method: i ? 'batch' : 'individual',
    edit: median(samples, 0), includingTransferAndDiff: median(samples, 1),
  })));
}
