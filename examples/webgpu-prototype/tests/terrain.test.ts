import assert from 'node:assert/strict';
import { test } from 'node:test';
import { terrainFromTiles } from '../src/terrain.ts';

const cover = { z: 1, x: 0, y: 0, across: 2, down: 2 };
const tile = (x: number, y: number, h: number, z = 1) =>
  ({ x, y, z, elevations: new Float32Array(4).fill(h) });

test('the four tiles share one row, column and center vertex', () => {
  const tiles = [tile(0,0,0), tile(1,0,10), tile(0,1,20), tile(1,1,30)];
  const t = terrainFromTiles(cover, tiles, 1);
  assert.deepEqual([t.columns, t.rows], [3,3]);
  assert.deepEqual([...t.elevations], [0,5,10,10,15,20,20,25,30]);
  assert.deepEqual(t, terrainFromTiles(cover, tiles.reverse(), 1));
  assert.equal(t.bounds[0], -180);
  assert.equal(t.bounds[2], 180);
  assert.ok(Math.abs(t.bounds[3] - 85.051129) < 1e-6);
});

test('the right child samples its own quadrant and can replace its parent independently', () => {
  const parent = { z: 0, x: 0, y: 0, elevations: Float32Array.of(1,2,3,4) };
  const t = terrainFromTiles(cover, [parent], 2);
  assert.deepEqual([t.elevations[8],t.elevations[12],t.elevations[18]], [2,2.5,4]);
  const next = terrainFromTiles(cover, [parent, tile(1,0,12)], 2);
  assert.equal(next.elevations[8], 12);
  assert.equal(next.elevations[6], 1);
  assert.equal(next.elevations[7], 6.75);
  assert.equal(t.elevations[8], 2);
});

test('reject holes, invalid samples and grids larger than the renderer accepts', () => {
  const root = tile(0,0,12,0);
  assert.throws(() => terrainFromTiles(cover, [tile(1,0,12)]), /Missing/);
  assert.throws(() => terrainFromTiles(cover, [root, root]), /duplicate/);
  assert.throws(() => terrainFromTiles(cover, [root], 129), /resolution/);
  assert.throws(() => terrainFromTiles(cover, [tile(0,0,NaN,0)]), /elevation/);
  assert.throws(() => terrainFromTiles({ ...cover, x: 1 }, [root]), /cover/);
});
