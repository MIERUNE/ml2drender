import assert from 'node:assert/strict';
import test from 'node:test';
import { labelStats, motionStats } from '../replay/experience-metrics.ts';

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
