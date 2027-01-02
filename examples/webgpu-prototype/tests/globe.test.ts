// Compares layers on a globe with the CPU. A file of its own, so that it runs next to the other tests.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { errors, run } from './page.ts';

const TRANSITION = ['interpolate', ['linear'], ['zoom'], 1, 'vertical-perspective', 9, 'mercator'];
/** Almost a globe where the whole world shows. */
const SMALL = ['interpolate', ['linear'], ['zoom'], 0, 'vertical-perspective', 5, 'mercator'];
const CAMERAS = [['background', 'globe'], ['fill', 'globe'], ['line', 'globe'], ['raster', 'globe'], ['hillshade', 'globe'], ['relief', 'globe'],
  ['circle', 'globe'], ['sortedCircle', 'globe'], ['heatmap', 'globe'], ['heatmapLines', 'globe'], ['heatmapAreas', 'globe'], ['label', 'globe'], ['groundLabel', 'globe'], ['lineLabel', 'globe'], ['image', 'globe'], ['worldImage', 'globe'],
  ['fill', TRANSITION], ['line', TRANSITION], ['raster', TRANSITION], ['circle', TRANSITION], ['heatmap', TRANSITION], ['heatmapLines', TRANSITION], ['label', TRANSITION], ['groundLabel', TRANSITION], ['lineLabel', TRANSITION], ['image', TRANSITION],
  ['atmosphere', 'globe'], ['atmosphere', SMALL], ['background', SMALL], ['end', SMALL], ['endRaster', SMALL], ['endCircle', SMALL]] as const;
/** What a tilt changes. The small transitions of the CPU are not reliable then. */
const TILTED = CAMERAS.filter(([, projection]) => projection !== SMALL);
for (const [name, projection, pitch] of [...CAMERAS.map(c => [...c, 0] as const), ...TILTED.map(c => [...c, 50] as const)]) test(`a globe matches the CPU (${name}${projection === 'globe' ? '' : projection === SMALL ? ' in transition, small' : ' in transition'}${pitch ? ', tilted' : ''})`, async t => {
  const states = await run('globe', name, false, projection, pitch);
  states.forEach(({ images, ...state }) => t.diagnostic(JSON.stringify(state)));
  for (const { name: step, lost, missed, shown, wrong, skipped, uploaded } of states) {
    assert.equal(skipped, '[]');
    // The CPU draws a translated fill by another path. Near a pole some of its fills reach too far:
    // crates/core/src/tests/globe.rs compares the hits with the ground.
    assert.ok(wrong <= (projection === 'globe' && !pitch && name !== 'fill' ? 0 : name === 'end' ? 80 : 2), `ordered hits differ at ${wrong} places`);
    // The camera moves without geometry, unless it needs other tiles.
    if (step === 'again' || !pitch && step === 'a turn' && /^(fill|line|background|circle|heatmap)$/.test(name)) assert.equal(uploaded, 0);
    // A tilted view that turns shows some other tiles.
    if (step === 'a turn' && /^(fill|line|heatmap)$/.test(name)) assert.ok(uploaded < states[0]!.uploaded, `${uploaded} of ${states[0]!.uploaded} bytes`);
    // Fine shading near a pole is noise that no two samplings share.
    if (name === 'hillshade' && !/"zoom":(3|5|8)/.test(step)) continue;
    assert.ok(Math.max(lost, missed) <= shown * 0.08, `${step}: ${lost} and ${missed} of ${shown} pixels are elsewhere`);
  }
});

test('no errors were reported', () => assert.deepEqual(errors, []));
