// Compare the same GL JS globe scenes in two local Wasm builds, without debug overlays.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {MapRenderer} from '../../packages/ml2drender/src/index.ts';
import {change, median, pairedChanges} from '../../scripts/bench-report.ts';

const files = process.argv.slice(2);
assert.equal(files.length, 2, 'expected baseline and candidate Wasm paths');
const modules = await Promise.all(files.map(path => WebAssembly.compile(readFileSync(path))));
const root = new URL('../../fixtures/render/', import.meta.url);
globalThis.fetch = async input => {
  const url = input instanceof Request ? input.url : String(input);
  const path = decodeURIComponent(url.slice('local://'.length));
  assert(url.startsWith('local://'));
  assert.match(path, /^glyphs\/[a-zA-Z ,]+\/[0-9]+-[0-9]+\.pbf$/);
  return new Response(readFileSync(new URL('assets/' + path, root)));
};

const now = () => {
  const {user, system} = process.threadCpuUsage();
  return user + system;
};
const rounds = 120, draws = 48;
for (const id of ['collision-text-line-equator', 'collision-text-line-pole-to-pole', 'text-point-pole-to-pole']) {
  const style = JSON.parse(readFileSync(new URL('tests/projection/globe/' + id + '/style.json', root), 'utf8'));
  const {width, height} = style.metadata.test;
  const view = {width, height, center: style.center ?? [0, 0], zoom: style.zoom, pixelRatio: 1};
  delete style.metadata;
  const runs = [];
  for (const wasm of modules) {
    const renderer = await MapRenderer.init(structuredClone(style), {wasm});
    const initial = Buffer.from((await renderer.renderView(view)).data);
    runs.push({renderer, initial, times: []});
  }
  for (let i = -6; i < rounds; ++i) {
    for (const run of i % 2 ? [runs[1], runs[0]] : runs) {
      let image;
      const start = now();
      for (let j = 0; j < draws; ++j) image = await run.renderer.renderView(view);
      const elapsed = (now() - start) / draws;
      assert(run.initial.equals(Buffer.from(image.data)), id + ' changed on redraw');
      if (i >= 0) run.times.push(elapsed);
    }
  }
  const [base, head] = runs;
  const pairs = pairedChanges(base.times, head.times);
  console.log(id, ...runs.map(r => median(r.times).toFixed(2)), 'us', change(median(pairs), pairs),
    'identical RGBA:', base.initial.equals(head.initial));
}
