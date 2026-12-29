import assert from 'node:assert/strict';
import test from 'node:test';
import { guide, rings } from '../src/guide.ts';

const crs = (forward: (p: number[]) => number[]) =>
  ({ name: 'test', definition: {}, extent: 360, area: 360, origin: [-180, 180] as [number, number], converter: { forward, inverse: (p: number[]) => p } });

test('a center is a point, if the map shows it', () => {
  assert.deepEqual(guide(crs(p => p), { center: { lat: 35, lng: 139 }, point: true }), { point: [139, 35], distancesFrom: undefined, lines: [] });
  assert.equal(guide(crs(() => [NaN, NaN]), { center: { lat: 35, lng: 139 }, point: true }).point, undefined);
});

test('distances need no mark at the center', () => {
  assert.deepEqual(guide(crs(p => p), { center: { lat: 35, lng: 139 }, distances: true }), { point: undefined, distancesFrom: [139, 35], lines: [] });
});

test('the central meridian ends where the map does', () => {
  const { point, lines } = guide(crs(([x, y]) => Math.abs(y) > 81 ? [NaN, NaN] : [x, y]), { center: { lat: 0, lng: 140 }, meridian: true });
  assert.equal(point, undefined);
  assert.equal(lines.length, 1);
  assert.deepEqual([lines[0][0], lines[0].at(-1)], [[140, -81], [140, 81]]);
});

test('standard parallels are cut at the seam of the map', () => {
  const { lines } = guide(crs(([x, y]) => [x > 100 ? x - 360 : x, y]), { center: { lat: 40, lng: 0 }, meridian: true, parallels: [30, 50] });
  assert.equal(lines.length, 5);
  assert.deepEqual(lines.slice(1).map(line => line[0][1]), [30, 30, 50, 50]);
});

test('the scale is true on a circle, which is a parallel around a pole', () => {
  const [line] = guide(crs(p => p), { center: { lat: 90, lng: 0 }, radius: 20 }).lines;
  for (const [, lat] of line) assert.ok(Math.abs(lat - 70) < 1e-5);
  const [oblique] = guide(crs(p => p), { center: { lat: 0, lng: 100 }, radius: 20 }).lines;
  for (const [lng, lat] of oblique) assert.ok(Math.abs(Math.cos(lat * Math.PI / 180) * Math.cos((lng - 100) * Math.PI / 180) - Math.cos(Math.PI / 9)) < 1e-9);
});

test('the line of an oblique projection goes through its center', () => {
  const { point, lines: [line] } = guide(crs(([x, y]) => Math.abs(y) > 85 ? [NaN, NaN] : [x, y]), { center: { lat: 45, lng: 10 }, point: true, bearing: 45 });
  assert.deepEqual(point, [10, 45]);
  for (const [x, y] of line) assert.ok(Math.abs(x - y + 35) < 1e-9);
  assert.ok(line[0][1] < -80 && line.at(-1)![1] > 80);
});

test('circles are at round distances and stop at the far side of the earth', () => {
  const around = rings([350, 400], 59, 700, 800);
  assert.deepEqual(around.map(({ km }) => km), [5000, 10000, 15000, 20000].filter(km => km < 19900));
  assert.equal(around[0].radius, 5000 / 59);
  assert.deepEqual(rings([350, 400], 0.001, 700, 800).map(({ km }) => km), [0.1, 0.2, 0.3, 0.4, 0.5]);
});

test('from a center off the screen only the circles on it are drawn', () => {
  const beside = rings([-1000, 400], 10, 700, 800);
  assert.deepEqual([beside[0].km, beside.at(-1)!.km], [10000, 17000]);
  for (const { label: [x, y] } of beside) assert.ok(x >= 0 && x <= 750 && y === 400);
});
