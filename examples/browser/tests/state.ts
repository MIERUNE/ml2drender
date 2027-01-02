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

test('links restore a turned camera, except in a CRS', () => {
  const state = { ...defaults(), camera: { zoom: 14, lat: 35.68, lng: 139.76, bearing: -30, pitch: 72.5, roll: 15 } };
  const hash = toHash(state);
  assert.match(hash, /^#map=14\/35\.68\/139\.76\/-30\/72\.5\/15&/);
  assert.deepEqual(fromHash(hash, ['demotiles']), state);
  assert.match(toHash({ ...state, camera: { ...state.camera, pitch: 0, roll: 0 } }), /139\.76\/-30&/);
  assert.match(toHash({ ...state, camera: { ...state.camera, bearing: 0, pitch: 0, roll: 0 } }), /139\.76&/);
  assert.equal(fromHash('#map=2/0/0/0/120', []).camera.pitch, 85);
  assert.equal(fromHash('#map=2/0/0/30/40&view=EPSG:8857', [], ['EPSG:8857']).camera.pitch, undefined);
  assert.deepEqual(fromHash('#map=2/0/0/x/40', []).camera, { zoom: 2, lat: 0, lng: 0 });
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
  assert.equal(activeEngine(restored.b, false, false), 'continuous');
  assert.equal(activeEngine(restored.b, true, true), 'webgpu');
  assert.equal(activeEngine(restored.b, false, true), 'webgpu');
  assert.equal(activeEngine('tiles', true, true), 'continuous');
  assert.equal(activeEngine('tiles', false, true), 'tiles');
});
