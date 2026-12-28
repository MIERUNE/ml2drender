import { createEditMap, type Execution } from './edit-host.ts';
import { parksURL, type Point } from './edit-engine.ts';
import { makePlaces, parks, xy } from './scene.ts';

const cache = new TextEncoder().encode(JSON.stringify({ type: 'FeatureCollection', features: parks }));
function assert(ok: unknown, message: string): asserts ok {
  if (!ok) throw new Error(message);
}
export async function load(url: string) {
  assert(url === parksURL, 'Unexpected resource');
  return cache;
}
const point = (id: number, x: number, y: number): Point => ({
  type: 'Feature', id, properties: {}, geometry: { type: 'Point', coordinates: xy(x, y) as [number, number] },
});
export const pixels = (canvas: HTMLCanvasElement) =>
  canvas.getContext('2d')!.getImageData(0, 0, canvas.width, canvas.height).data;

export async function verify(canvas: HTMLCanvasElement, features: Point[], execution: Execution) {
  const map = createEditMap(canvas, load, execution);
  const id = features.length - 1;
  const probes = [-210, -140, -70, 0, 70, 140, 210];
  const y = 90;
  let previous = 0;
  try {
    for (let i = 0; i < probes.length; i++) {
      const replace = point(id, probes[i], y);
      const skip = i === 3;
      const drawing = map.draw(i ? { replace } : { features: features.with(id, replace) }, skip);
      // Query the visible frame while its replacement is in flight.
      const picking = i ? map.pick([400 + probes[previous], 240 + y]) : undefined;
      if (i === 6) {
        canvas.width = canvas.width;
        canvas.dispatchEvent(new Event('contextrestored'));
      }
      const [result, picked] = await Promise.all([drawing, picking]);
      if (i) assert(picked?.includes(id), 'Lost a click during draw ' + i);
      if (i === 6) {
        assert(!result.patch && result.uploaded === canvas.width * canvas.height * 4, 'Stale patch after reset');
        if (execution === 'worker-packed') assert(result.received > result.uploaded, 'Expected full resend');
      }
      if (i === 2 || i === 5) assert(result.patch && result.uploaded > 0, 'Expected a dirty update at ' + i);
      if (i === 4) assert(!result.patch && result.base === result.sequence - 1, 'Missing skipped-frame fallback');
      if (i && execution !== 'main') assert(result.sent < 512, 'Resent the collection');
      if (execution === 'worker-packed' && !skip && result.patch) {
        assert(result.received === result.uploaded + result.rectBytes, 'Unexpected patch payload');
      }
      if (!skip) previous = i;

      // Fresh session, complete source, no retained pixels. Compare the displayed
      // canvas (including after the skip) and all old, skipped and new positions.
      const refCanvas = document.createElement('canvas');
      const ref = createEditMap(refCanvas, load, 'main');
      try {
        await ref.draw({ features: features.with(id, point(id, probes[previous], y)) });
        const actual = pixels(canvas), expected = pixels(refCanvas);
        assert(actual.every((v, j) => v === expected[j]), 'Canvas mismatch at ' + i);
        for (let j = 0; j < probes.length; j++) {
          const p = [400 + probes[j], 240 + y] as const;
          const hits = await map.pick(p);
          assert(hits.includes(id) === (j === previous), 'Wrong selected point at ' + i);
          assert(JSON.stringify(hits) === JSON.stringify(await ref.pick(p)), 'Hit order mismatch');
        }
      } finally { ref.dispose(); }
    }
  } finally { map.dispose(); }
}

async function checkLoader() {
  const canvas = document.createElement('canvas');
  const failed = createEditMap(canvas, async () => { throw new Error('fixture rejection'); });
  const input = { features: [point(0, 10, 10)] };
  try {
    const error = await failed.draw(input).then(() => '', String);
    assert(error.includes('fixture rejection'), 'Loader error lost: ' + error);
  } finally { failed.dispose(); }
  const started = Promise.withResolvers<AbortSignal>();
  const closing = createEditMap(canvas, (_, signal) => new Promise((_, reject) => {
    started.resolve(signal!);
    signal!.addEventListener('abort', () => reject(signal!.reason), { once: true });
  }));
  const pending = closing.draw(input).then(() => false, () => true);
  try {
    const signal = await Promise.race([started.promise, pending.then(() => undefined)]);
    closing.dispose();
    assert(signal?.aborted && await pending, 'Pending load survived disposal');
  } finally { closing.dispose(); }
}

const percentile = (values: number[], p = .5) => +values.sort((a, b) => a - b)[Math.ceil(values.length * p) - 1].toFixed(2);

async function measure(canvas: HTMLCanvasElement, features: Point[], execution: Execution) {
  const channel = new MessageChannel();
  let calls = 0;
  const start = performance.now();
  const map = createEditMap(canvas, url => { calls++; return load(url); }, execution);
  try {
    const first = await map.draw({ features });
    const initial = +(performance.now() - start).toFixed(1);
    const samples: (Awaited<ReturnType<typeof map.draw>> & { delay: number })[] = [];
    for (let i = -10; i < 90; i++) {
      await new Promise(requestAnimationFrame);
      const replace = point(features.length - 1, Math.round(230 * Math.sin(i * Math.PI / 45)), 90);
      const before = performance.now();
      const task = new Promise<number>(resolve => {
        channel.port1.onmessage = () => resolve(performance.now() - before);
        channel.port2.postMessage(null);
      });
      const frame = await map.draw({ replace });
      const delay = await task;
      if (i >= 0) samples.push({ ...frame, delay });
    }
    assert(cache.byteLength && calls === 1, 'Unexpected resource reload or detached cache');
    const stat = (key: keyof typeof samples[number], p = .5) => percentile(samples.map(s => Number(s[key])), p);
    return {
      execution, count: features.length, initial, firstSubmit: +first.submit.toFixed(2), firstBytes: first.sent, sent: stat('sent'), received: stat('received'),
      uploaded: stat('uploaded'), patches: samples.filter(s => s.patch).length,
      p50: stat('total'), p95: stat('total', .95), ui95: stat('delay', .95),
    };
  } finally {
    map.dispose();
    channel.port1.close();
    channel.port2.close();
  }
}

export async function compareEdits(canvas: HTMLCanvasElement, report: (message: string) => void) {
  const rows = [];
  for (const count of [300, 50000]) {
    const features = makePlaces(count).data.features as Point[];
    for (const execution of ['worker', 'main', 'worker-packed', 'worker-packed', 'main', 'worker'] as const) {
      report(execution + ' · ' + count + ' points');
      rows.push(await measure(canvas, features, execution));
    }
    report('Checking frames and picks · ' + count);
    for (const execution of ['main', 'worker', 'worker-packed'] as const) await verify(canvas, features, execution);
  }
  report('Checking loader');
  await checkLoader();
  return rows;
}
