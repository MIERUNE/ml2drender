import assert from 'node:assert/strict';
import test from 'node:test';
import {quirks, verdict} from './check-upstream-bugs.ts';

test('only a changed upstream needs a look', () => {
  assert.equal(verdict({state: 'open'}), undefined);
  assert.equal(verdict({state: 'open', pull_request: {merged_at: null}}), undefined);
  assert.equal(verdict({state: 'closed', state_reason: 'not_planned'}), undefined);
  assert.equal(verdict({state: 'closed', state_reason: 'completed'}), 'closed (completed)');
  assert.equal(verdict({state: 'closed', pull_request: {merged_at: '2026-09-29T01:02:03Z'}}), 'merged 2026-09-29');
  assert.equal(verdict({state: 'closed', pull_request: {merged_at: null}}), 'closed without merging');
});

test('quirk comments give their link and place', () => {
  const link = 'https://github.com/maplibre/maplibre-gl-js/pull/8604';
  const grep = `crates/a.rs:12:  // GL JS quirk: ${link}. Walls.\ncrates/b.rs:3:// See ${link}\n`;
  assert.deepEqual(quirks(grep), [[link, 'crates/a.rs:12']]);
});
