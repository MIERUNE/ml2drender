import assert from 'node:assert/strict';
import test from 'node:test';
import {change} from './bench-report.ts';

test('markers follow the displayed percentage in both directions', () => {
  assert.equal(change(-0.05, 0), '-5.0% 🚀');
  assert.equal(change(-0.01, 0), '-1.0% 🟢');
  assert.equal(change(-0.0094, 0), '-0.9% ⚪');
  assert.equal(change(0, 0), '+0.0% ⚪');
  assert.equal(change(0.0096, 0), '+1.0% 🟠');
  assert.equal(change(0.038, 1.2), '+3.8% 🟠');
  assert.equal(change(0.0499, 0), '+5.0% 🔴');
});

test('spread qualifies a colored change without hiding the direction', () => {
  assert.equal(change(-0.02, 2), '-2.0% 🟢 ≈');
  assert.equal(change(0.06, 8), '+6.0% 🔴 ≈');
  assert.equal(change(0.008, 4), '+0.8% ⚪');
});
