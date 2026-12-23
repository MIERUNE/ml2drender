import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {join, resolve} from 'node:path';
import test from 'node:test';
import {MapRenderer} from '../packages/ml2drender/src/index.ts';
import {renderFixture, worldTile} from './render-fixtures.ts';

const root = resolve(import.meta.dirname, '..');
const fixtures = join(root, 'fixtures/render');
const load = (id: string) => renderFixture(fixtures, join(fixtures, 'tests', id, 'style.json'));

test('the Norwegian map uses the upstream camera and packaged tiles', () => {
  const fixture = load('real-world/norway')!;
  assert.equal(fixture.frames.length, 1);
  assert.deepEqual(fixture.frames[0].view.center, [10.8181, 64.863174]);
  assert.equal(fixture.frames[0].view.zoom, 12);
  assert.ok(fixture.style.layers.length > 0);
  assert.throws(() => worldTile(fixtures, 'http://localhost:2901/../0-0-0.mvt'), /Unexpected/);
  assert.throws(() => worldTile(fixtures, 'http://localhost:2901/missing/0-0-0.mvt'), /ENOENT/);
});

test('timed camera and runtime style changes stay excluded', () => {
  assert.equal(load('regressions/mapbox-gl-js#5740'), undefined);
  assert.equal(load('visibility/zoom/in-range'), undefined);
});

test('each wait captures its own global and feature state', () => {
  const global = load('global-state/set-property')!;
  assert.deepEqual(global.frames.map(f => f.options.globalState), [undefined, {color: 'cyan'}]);
  const vector = load('remove-feature-state/vector-source')!;
  const features = vector.frames.map(f => f.options.featureState![0]);
  assert.deepEqual(features.map(f => f.state), [{color: 'red'}, {}]);
  assert.equal(features[0].sourceLayer, 'poi_label');
});

test('WASM retains and removes feature state across zooms on one renderer (#8026)', async () => {
  const {style, frames} = load('regressions/mapbox-gl-js#8026')!;
  assert.deepEqual(frames.map(f => f.view.zoom), [2, 3, 3, 2]);
  const wasm = await WebAssembly.compile(readFileSync(join(root, 'target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm')));
  const renderer = await MapRenderer.init(style, {wasm});
  const colors = [];
  for (const {view, options} of frames) {
    const {data} = await renderer.renderView(view, options);
    const center = 4 * (Math.floor(view.height / 2) * view.width + Math.floor(view.width / 2));
    colors.push([...data.slice(center, center + 4)]);
  }
  const red = [255, 0, 0, 255], black = [0, 0, 0, 255];
  assert.deepEqual(colors, [red, red, black, black]);
});
