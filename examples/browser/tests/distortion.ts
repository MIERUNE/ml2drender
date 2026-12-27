import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { type Ellipse, indicatrices, webMercator } from '../src/distortion.ts';
import { converter } from '../src/proj.ts';

const presets = JSON.parse(readFileSync(new URL('../src/projjson-presets.json', import.meta.url), 'utf8'));
const WORLD = 2 * Math.PI * 6378137;
const crs = (code: string) => ({ ...webMercator, extent: WORLD, converter: converter(presets.find((p: any) => p.key === code || p.label.endsWith(`(${code})`)).projjson) });
const world = (c: ReturnType<typeof crs>, zoom = 0.5, middle = [0, 0]) => indicatrices(c, middle, c.extent / (512 * 2 ** zoom), 900, 700);
const area = ({ north: [a, b], east: [c, d] }: Ellipse) => Math.PI * Math.abs(a * d - b * c);
const round = ({ north: [a, b], east: [c, d] }: Ellipse) =>
  Math.abs(a * c + b * d) / (Math.hypot(a, b) * Math.hypot(c, d)) < 0.02 && Math.abs(Math.hypot(a, b) / Math.hypot(c, d) - 1) < 0.02;
const spread = (values: number[]) => Math.max(...values) / Math.min(...values);

test('a conformal projection keeps circles round, not their size', () => {
  for (const c of [webMercator, crs('EPSG:3395')]) {
    const ellipses = world(c);
    assert.ok(ellipses.length > 30 && ellipses.every(round));
    assert.ok(spread(ellipses.map(area)) > 3.5);
  }
});

test('an equal-area projection keeps their size, not their shape', () => {
  for (const code of ['EPSG:8857', 'ESRI:54009', 'gall-peters']) {
    const ellipses = world(crs(code));
    assert.ok(ellipses.length > 30 && !ellipses.every(round), code);
    assert.ok(spread(ellipses.map(area)) < 1.03, code);
  }
});

test('there are as many at any zoom, on the screen', () => {
  for (const zoom of [2, 5, 9, 14, 20]) {
    const { length } = world(webMercator, zoom, webMercator.converter.forward([139.77, 35.68]));
    assert.ok(length > 30 && length < 400, `${zoom}: ${length}`);
  }
});
