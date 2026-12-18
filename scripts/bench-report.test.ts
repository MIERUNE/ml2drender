import assert from 'node:assert/strict';
import test from 'node:test';
import {change, median, pairedChanges, workload} from './bench-report.ts';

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

test('group styles by workload even when the synthetic case is expensive', () => {
  for (const style of ['bright', 'basic', 'satellite', 'dem', 'americana', 'omt-liberty', 'omt-bright', 'omt-positron']) {
    assert.equal(workload(style), 'realistic');
  }
  for (const style of ['fill', 'line', 'lengths', 'lines', 'lines32', 'labels', 'japanese', 'akihabara', 'icons']) {
    assert.equal(workload(style), 'micro');
  }
  assert.throws(() => workload('new-style'), /Unclassified/);
});
