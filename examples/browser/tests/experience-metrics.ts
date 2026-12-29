import assert from 'node:assert/strict';
import test from 'node:test';
import { labelStats, motionStats, panResponse } from '../replay/experience-metrics.ts';

test('pan response includes coalesced inputs once and requires the last camera', () => {
  const inputs = [0, 5, 10, 15];
  const frames = [{ index: 1, at: 20 }, { index: 1, at: 21 }, { index: 3, at: 22 }];
  assert.deepEqual(panResponse(inputs, frames), { inputs: 4, displayed: 2, p50: 12, p95: 20, p99: 20 });
  assert.throws(() => panResponse(inputs, frames.slice(0, 2)), /Missing final/);
  assert.throws(() => panResponse(inputs, frames.reverse()), /camera order/);
  assert.throws(() => panResponse(inputs, [{ index: 3, at: 1 }]), /precedes input/);
});

test('nearest-rank draw percentiles and missed refreshes use different clocks', () => {
  const times = Array.from({ length: 100 }, (_, i) => 100 - i);
  const result = motionStats(times, [16.6, 16.7, 33.3, 50]);
  assert.deepEqual([result.p50, result.p95, result.p99, result.missed], [50, 95, 99, 3]);
  assert.equal(motionStats([5, 1000 / 60 + 8], [16.7]).overrun, 8);
});

test('a transient withdrawal counts once even when a label returns', () => {
  const frames = [[], ['a'], ['a', 'b'], ['b'], ['a', 'b'], ['b'], ['b', 'a']];
  assert.deepEqual(labelStats(frames.map(f => new Set(f))), { shown: 2, withdrawn: 1, returned: 1, final: 2 });
});

test('a permanent placement change is distinct from a disappearance and return', () => {
  const frames = [['a'], ['b'], ['b', 'c']];
  assert.deepEqual(labelStats(frames.map(f => new Set(f))), { shown: 3, withdrawn: 1, returned: 0, final: 2 });
});
