import assert from 'node:assert/strict';
import test from 'node:test';
import type { StyleSpecification } from 'maplibre-gl';
import { crsLabel, isContinuousMode, isGlobeProjection, mapProjectionForMode, workerStyleForMode } from '../src/mode.ts';

const baseStyle: StyleSpecification = { version: 8, sources: {}, layers: [] };
const globeStyle: StyleSpecification = { ...baseStyle, projection: { type: 'globe' } };
const vpStyle: StyleSpecification = { ...baseStyle, projection: { type: 'vertical-perspective' } };
const interpGlobeStyle: StyleSpecification = {
  ...baseStyle,
  projection: { type: ['interpolate', ['linear'], ['zoom'], 8, 'vertical-perspective', 10, 'mercator'] as never },
};

test('globe mode implies continuous rendering and injects globe projection when absent', () => {
  assert.equal(isContinuousMode('raster'), false);
  assert.equal(isContinuousMode('gl'), false);
  assert.equal(isContinuousMode('continuous'), true);
  assert.equal(isContinuousMode('globe'), true);

  assert.equal(isGlobeProjection(undefined), false);
  assert.equal(isGlobeProjection({ type: 'mercator' }), false);
  assert.equal(isGlobeProjection(globeStyle.projection), true);
  assert.equal(isGlobeProjection(vpStyle.projection), true);
  assert.equal(isGlobeProjection(interpGlobeStyle.projection), true);

  assert.deepEqual(workerStyleForMode(baseStyle, 'globe').projection, { type: 'globe' });
  assert.equal(workerStyleForMode(vpStyle, 'globe').projection, vpStyle.projection);
  assert.equal(workerStyleForMode(interpGlobeStyle, 'globe').projection, interpGlobeStyle.projection);
});

test('only Globe mode supplies a default atmosphere, leaving the editor style intact', () => {
  assert.deepEqual(workerStyleForMode(baseStyle, 'globe').sky, { 'atmosphere-blend': 0.8 });
  assert.equal(baseStyle.sky, undefined);
  assert.equal(baseStyle.projection, undefined);

  const style: StyleSpecification = { ...vpStyle, sky: { 'sky-color': '#123456' } };
  assert.deepEqual(workerStyleForMode(style, 'globe').sky, { 'sky-color': '#123456', 'atmosphere-blend': 0.8 });
  assert.deepEqual(style.sky, { 'sky-color': '#123456' });
  for (const mode of ['continuous', 'raster', 'gl'] as const) {
    assert.equal(workerStyleForMode(style, mode), style);
  }
});

test('Globe mode respects an explicit atmosphere blend, including zero and zoom expressions', () => {
  const skies: StyleSpecification['sky'][] = [
    { 'atmosphere-blend': 0 },
    { 'atmosphere-blend': 0.35 },
    { 'atmosphere-blend': ['interpolate', ['linear'], ['zoom'], 0, 1, 5, 0] },
  ];
  for (const sky of skies) {
    assert.deepEqual(workerStyleForMode({ ...globeStyle, sky }, 'globe').sky, sky);
  }
});

test('map projection and header label match globe mode and style-declared globe in continuous mode', () => {
  // Globe mode ignores custom PROJJSON and preserves vertical-perspective if declared in the style.
  assert.deepEqual(mapProjectionForMode('globe', baseStyle, 'ml2d:1'), { type: 'globe' });
  assert.deepEqual(mapProjectionForMode('globe', vpStyle, 'ml2d:1'), { type: 'vertical-perspective' });
  assert.equal(crsLabel('globe', baseStyle, 'LAEA Europe'), 'Globe');
  assert.equal(crsLabel('globe', vpStyle, 'LAEA Europe'), 'Vertical Perspective');

  // Continuous mode honors style-declared globe when no PROJJSON is active, and PROJJSON when set.
  assert.deepEqual(mapProjectionForMode('continuous', globeStyle, undefined), { type: 'globe' });
  assert.deepEqual(mapProjectionForMode('continuous', globeStyle, 'ml2d:1'), { type: 'ml2d:1' });
  assert.deepEqual(mapProjectionForMode('continuous', baseStyle, undefined), { type: 'mercator' });
  assert.equal(crsLabel('continuous', globeStyle, undefined), 'Globe');
  assert.equal(crsLabel('continuous', globeStyle, 'LAEA Europe'), 'LAEA Europe');

  // Tile and GL modes stay on Mercator or the custom PROJJSON grid.
  assert.deepEqual(mapProjectionForMode('raster', globeStyle, undefined), { type: 'mercator' });
  assert.deepEqual(mapProjectionForMode('gl', globeStyle, 'ml2d:1'), { type: 'ml2d:1' });
  assert.equal(crsLabel('raster', globeStyle, undefined), 'Web Mercator');
});
