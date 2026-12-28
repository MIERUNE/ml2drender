import { createEditMap } from './edit-host.ts';
import { load, pixels, verify } from './edit-bench.ts';
import { makePlaces } from './scene.ts';
import { decodeInput, encodeInput } from './point-input.ts';
import type { Point } from './edit-engine.ts';

type Path = 'worker' | 'worker-flat';

async function firstFrame(canvas: HTMLCanvasElement, features: Point[], path: Path, baseline: boolean) {
  const start = performance.now();
  const map = createEditMap(canvas, load, path, baseline);
  try {
    const { sent, submit: send, phases, received, uploaded, patch } = await map.draw({ features });
    const first = performance.now() - start;
    const size = canvas.width * canvas.height * 4;
    if (patch || received !== size || uploaded !== size) throw new Error('Expected a full RGBA frame');
    const hits = await Promise.all([190, 400, 610].map(x => map.pick([x, 330])));
    return { sample: { sent, send, ...phases, first }, hits: JSON.stringify(hits) };
  } finally {
    map.dispose();
  }
}

function checkRoundTrip(features: Point[]) {
  const { payload, transfer } = encodeInput({ features }, true);
  const decoded = decodeInput(structuredClone(payload, { transfer }));
  if (!('features' in decoded) || decoded.features.length !== features.length) throw new Error('Wrong length');
  for (const [i, f] of features.entries()) {
    const copy = decoded.features[i];
    if (f.id !== copy.id || !f.geometry.coordinates.every((v, j) => Object.is(v, copy.geometry.coordinates[j]))
      || JSON.stringify(f.properties) !== JSON.stringify(copy.properties)) throw new Error('Mismatch at row ' + i);
  }
}

export async function compareStartup(canvas: HTMLCanvasElement, report: (message: string) => void, compareBuilds = false) {
  const rows = [];
  const paths: Path[] = ['worker', 'worker-flat'];
  const datasets = [];
  for (const count of [300, 50000]) {
    const points = makePlaces(count).data.features as Point[];
    for (const named of [false, true]) {
      const features = named ? points.map(f => ({
        ...f, properties: { name: 'Place ' + f.id, rank: f.id % 10 },
      })) : points;
      datasets.push({ count, features, kind: named ? 'name + rank' : 'empty' });
    }
  }
  for (const { count, features, kind } of datasets) {
    // In build comparisons, reverse each matched pair on alternate rounds.
    // Rotate the input order independently so neither input always starts a round.
    for (let pair = 0; pair <= 10; pair++) {
      report(count + ' · ' + kind + ' · ' + (pair || 'warm-up'));
      let reference: { image: Uint8ClampedArray; hits: string } | undefined;
      const reverse = compareBuilds ? pair % 4 >= 2 : pair % 2 === 0;
      const builds = compareBuilds ? (pair % 2 ? [true, false] : [false, true]) : [false];
      for (const path of reverse ? paths.toReversed() : paths) for (const baseline of builds) {
        await new Promise(requestAnimationFrame);
        if (document.hidden) throw new Error('Keep the benchmark tab active');
        const { sample, hits } = await firstFrame(canvas, features, path, baseline);
        const image = pixels(canvas);
        if (reference && (reference.hits !== hits || !reference.image.every((v, i) => v === image[i]))) {
          throw new Error('First-frame pixels or picks differ');
        }
        reference = { image, hits };
        if (pair) rows.push({ count, kind, pair, path, build: baseline ? 'base' : 'current', ...sample });
      }
    }
  }
  // Fresh reference sessions exercise the current build only. Keep them
  // outside all timings so they cannot warm up one side of the next pair.
  for (const { features } of datasets) {
    report('Checking inputs, clicks and edits');
    checkRoundTrip(features);
    await verify(canvas, features, 'worker-flat');
  }
  return rows;
}
