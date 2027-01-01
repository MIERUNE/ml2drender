// Compare two local workerd instances using the same synthetic resources and Wasm build.
// Start each with the local entry point and a different port (see static-worker.md).
import assert from 'node:assert/strict';
import { performance } from 'node:perf_hooks';

const [before, after, count = '40'] = process.argv.slice(2);
const pairs = Number(count);
assert(before !== after && [before, after].every(p => /^\d+$/.test(p) && +p > 0 && +p < 65536));
assert(Number.isSafeInteger(pairs) && pairs > 0 && pairs % 2 === 0, 'Use an even number of pairs');

const cases = [
  '/tiles/liberty/14/14552/6452.png',
  '/tiles/bright/14/14552/6452@2x.webp',
  '/static?center=139.76,35.68&zoom=14&width=600&height=315&ratio=2',
  '/static?bbox=139.74,35.66,139.78,35.70&width=1024&height=1024&ratio=2&bearing=15',
];

async function draw(port, path) {
  const start = performance.now();
  const res = await fetch('http://127.0.0.1:' + port + path, { redirect: 'error', signal: AbortSignal.timeout(30_000) });
  const file = Buffer.from(await res.arrayBuffer());
  const ms = performance.now() - start;
  assert.equal(res.status, 200, path);
  assert.equal(res.headers.get('content-type'), path.endsWith('webp') ? 'image/webp' : 'image/png');
  const mib = Number(res.headers.get('X-Wasm-Memory-MiB'));
  assert(mib > 0 && file.length > 0, 'Expected a local Worker image and memory probe');
  return { file, ms, mib };
}

function stats(values) {
  const sorted = values.toSorted((a, b) => a - b);
  const half = sorted.length / 2;
  return {
    median: (sorted[half - 1] + sorted[half]) / 2,
    p95: sorted[Math.ceil(sorted.length * .95) - 1],
  };
}

for (const path of cases) {
  const times = [[], []], peakMiB = [0, 0];
  for (let i = -6; i < pairs; i++) {
    const order = i % 2 ? [before, after] : [after, before];
    const first = await draw(order[0], path);
    const second = await draw(order[1], path);
    assert(first.file.equals(second.file), 'Different files for ' + path);
    const results = i % 2 ? [first, second] : [second, first];
    results.forEach(({ ms, mib }, index) => {
      if (i >= 0) times[index].push(ms);
      peakMiB[index] = Math.max(peakMiB[index], mib);
    });
  }
  const changes = times[1].map((ms, i) => 100 * (ms / times[0][i] - 1));
  console.log(JSON.stringify({
    path, pairs, ms: times.map(stats), pairedPercent: stats(changes).median,
    faster: changes.filter(x => x < 0).length, peakMiB,
  }));
}
