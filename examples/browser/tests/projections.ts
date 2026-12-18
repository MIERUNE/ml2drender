import assert from 'node:assert/strict';
import test from 'node:test';
import { clipToCrs } from '../src/projections.ts';

function clip(coordinates: number[][], forward: (p: number[]) => number[]) {
  return clipToCrs({ type: 'LineString', coordinates }, {
    name: 'test', definition: {}, extent: 360, origin: [-180, 180], converter: { forward, inverse: p => p },
  });
}

test('short continuous edges need only endpoints and a midpoint', () => {
  let calls = 0;
  const line = Array.from({ length: 101 }, (_, x) => [x, 1]);
  const result = clip(line, p => { calls++; return p; });
  assert.deepEqual(result, { type: 'MultiLineString', coordinates: [line] });
  assert.ok(calls <= 301);
});

test('cut edges at a projection seam and at an unplaceable interval', () => {
  const seam = clip([[179, 0], [-179, 0]], ([x, y]) => [x > 180 ? x - 360 : x, y]);
  assert.equal(seam.coordinates.length, 2);
  assert.ok(Math.abs(seam.coordinates[0].at(-1)[0] - 180) < 1e-6);
  const gap = clip([[-2, 0], [2, 0]], p => Math.abs(p[0]) < 1 ? [NaN, NaN] : p);
  assert.deepEqual(gap.coordinates, [[[-2, 0], [-1, 0]], [[1, 0], [2, 0]]]);
});
