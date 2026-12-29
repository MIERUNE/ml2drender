import assert from 'node:assert/strict';
import test from 'node:test';
import {change, isConclusive, median, memoryChange, memoryRegressed, pairedChanges, retryRepeats, workload} from './bench-report.ts';

test('retry only above the gate and batch only independent warm renders', () => {
  assert.equal(retryRepeats(0.1, 0.1, true, [2, 5]), 0);
  assert.equal(retryRepeats(-0.2, 0.1, true, [2, 5]), 0);
  assert.equal(retryRepeats(0.101, 0.1, true, [2, 5]), 10);
  assert.equal(retryRepeats(0.2, 0.1, true, [5, 2]), 10);
  assert.equal(retryRepeats(0.2, 0.1, true, [120, 150]), 1);
  assert.equal(retryRepeats(0.2, 0.1, true, [0, 0]), 50);
  assert.equal(retryRepeats(0.2, 0.1, false, [2, 5]), 1);
});

test('markers follow the displayed percentage in both directions', () => {
  const mark = (ratio: number) => change(ratio, Array(15).fill(ratio));
  assert.equal(mark(-0.05), '-5.0% 🚀');
  assert.equal(mark(-0.01), '-1.0% 🟢');
  assert.equal(mark(-0.0094), '-0.9% ⚪');
  assert.equal(mark(0), '+0.0% ⚪');
  assert.equal(mark(0.0096), '+1.0% 🟠');
  assert.equal(mark(0.038), '+3.8% 🟠');
  assert.equal(mark(0.0499), '+5.0% 🔴');
});

test('color requires consistent paired changes, even when medians differ substantially', () => {
  const mark = (n: number, wins: number, delta: number) =>
    change(delta, Array.from({length: n}, (_, i) => i < wins ? delta : 0));
  assert.equal(mark(15, 11, 0.06), '+6.0% ≈');
  assert.equal(mark(15, 12, 0.06), '+6.0% 🔴');
  assert.equal(mark(9, 7, -0.02), '-2.0% ≈');
  assert.equal(mark(9, 8, -0.02), '-2.0% 🟢');
  assert.equal(mark(3, 3, -0.02), '-2.0% ≈');
  assert.equal(change(0.02, pairedChanges([1, 2, 1, 2, 1], [1.02, 1.99, 1.02, 1.99, 1.02])), '+2.0% ≈');
});

test('pairing limits the effect of a speed shift during a run', () => {
  const pairs = pairedChanges([10, 10, 20, 20, 20], [10, 10, 10, 20, 20]);
  assert.equal(median(pairs), 0);
  assert.equal(change(median(pairs), pairs), '+0.0% ⚪');
  assert.equal(change(0.02, [0.02, 0.02, 0.02, 0.001, 0.001]), '+2.0% ≈');
});

test('confidence labels do not affect the retry threshold', () => {
  const inconclusive = Array.from({length: 15}, (_, i) => i < 11 ? 0.12 : 0);
  const conclusive = Array.from({length: 15}, (_, i) => i < 12 ? 0.12 : 0);
  assert.equal(isConclusive(0.12, inconclusive), false);
  assert.equal(isConclusive(0.12, conclusive), true);
  assert.equal(retryRepeats(median(inconclusive), 0.1, true, [5, 6]), 8);
  assert.equal(retryRepeats(median(conclusive), 0.1, true, [5, 6]), 8);
});

test('WASM peak memory regression check requires both relative and absolute growth', () => {
  const mib = 1024 * 1024;
  assert.equal(memoryRegressed(34.6 * mib, 34.6 * mib, 0.1), false);
  assert.equal(memoryRegressed(34.6 * mib, 38.0 * mib, 0.1), false);
  assert.equal(memoryRegressed(34.6 * mib, 38.5 * mib, 0.1), true);
  // The gate is strictly above the threshold, even at a full MiB of growth.
  assert.equal(memoryRegressed(10 * mib, 11 * mib, 0.1), false);
  assert.equal(memoryRegressed(10 * mib, 11 * mib + 65536, 0.1), true);
  // Small absolute increases under 1 MiB do not fail the gate.
  assert.equal(memoryRegressed(4 * mib, 4.5 * mib, 0.1), false);
  assert.equal(memoryChange(34.6 * mib, 34.6 * mib), '+0.0% ⚪');
  assert.equal(memoryChange(34.6 * mib, 38.5 * mib), '+11.3% 🔴');
  assert.equal(memoryChange(34.6 * mib, 31.0 * mib), '-10.4% 🚀');
});

test('group styles by workload even when the synthetic case is expensive', () => {
  for (const style of ['bright', 'basic', 'satellite', 'dem', 'globe', 'americana', 'omt-liberty', 'omt-bright', 'omt-positron', 'real-world/nepal']) {
    assert.equal(workload(style), 'realistic');
  }
  for (const style of ['fill', 'line', 'globe-fill', 'lengths', 'lines', 'lines32', 'lineLabels', 'labels', 'uniqueLabels', 'japanese', 'akihabara', 'icons']) {
    assert.equal(workload(style), 'micro');
  }
  assert.throws(() => workload('new-style'), /Unclassified/);
});
