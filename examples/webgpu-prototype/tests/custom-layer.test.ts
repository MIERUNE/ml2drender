// Compares a layer whose shapes the host builds with the CPU.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { errors, run } from './page.ts';

for (const projection of ['mercator', 'globe'] as const) test(`shapes of the host match the CPU (${projection})`, async t => {
  for (const { images, ...state } of await run('customLayer', projection)) {
    t.diagnostic(JSON.stringify(state));
    assert.deepEqual(state.skipped, []);
    assert.ok(state.shown > 1000, 'the shapes show');
    // A pixel or two of the background, on the edge of the globe.
    assert.ok(state.differ <= (projection === 'globe' ? 8 : 0), `${state.name}: ${state.differ} pixels differ, by up to ${state.max}`);
  }
});

test('no errors were reported', () => assert.deepEqual(errors, []));
