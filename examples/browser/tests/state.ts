import assert from 'node:assert/strict';
import test from 'node:test';
import { activeEngine, defaults, fromHash, toHash } from '../src/state.ts';

test('links restore the whole comparison', () => {
  const state = defaults();
  Object.assign(state, { layout: 'split', style: 'liberty', globe: true, divider: 0.25, camera: { zoom: 14, lat: 35.68, lng: 139.76 } });
  Object.assign(state, { b: 'tiles', localFonts: false, overlapGlyphs: false });
  assert.deepEqual(fromHash(toHash(state), ['demotiles', 'liberty']), state);
});

test('links restore a projection, the graticule, the guides and the distortion', () => {
  const state = { ...defaults(), crs: 'EPSG:8857', graticule: true, guides: true, distortion: true };
  assert.deepEqual(fromHash(toHash(state), ['demotiles'], ['EPSG:8857']), state);
  assert.equal(fromHash(toHash(state), ['demotiles'], ['EPSG:3035']).crs, '');
  const moved = { ...state, center: { lat: 35.7, lng: -139.7 } };
  assert.deepEqual(fromHash(toHash(moved), ['demotiles'], ['EPSG:8857']), moved);
});

test('invalid links fall back to the defaults', () => {
  for (const hash of ['', '#3/35/139', '#map=x/1/2&layout=grid&divider=9&style=none&a=invalid', '#map=2/100/0']) {
    assert.deepEqual(fromHash(hash, ['demotiles']), defaults());
  }
});

test('a WebGPU comparison survives a visit to globe and projected views', () => {
  const state = { ...defaults(), a: 'continuous' as const, b: 'webgpu' as const };
  const restored = fromHash(toHash(state), ['demotiles']);
  assert.deepEqual(restored, state);
  assert.equal(activeEngine(restored.b, false, false, false), 'continuous');
  assert.equal(activeEngine(restored.b, true, false, true), 'continuous');
  assert.equal(activeEngine(restored.b, false, true, true), 'continuous');
  assert.equal(activeEngine(restored.b, false, false, true), 'webgpu');
  assert.equal(activeEngine('tiles', true, false, true), 'continuous');
  assert.equal(activeEngine('tiles', false, true, true), 'tiles');
});
