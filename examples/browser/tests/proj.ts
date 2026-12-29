import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { converter } from '../src/proj.ts';

const presets: any[] = JSON.parse(readFileSync(new URL('../src/projjson-presets.json', import.meta.url), 'utf8'));
const preset = (code: string) => converter(presets.find(p => p.key === code || p.label.endsWith(`(${code})`)).projjson);
const near = (a: number[], b: number[], most: number) => assert.ok(a.every((v, i) => Math.abs(v - b[i]) <= most), `${a} is not ${b}`);

test('the formulas of our own are those of PROJ', () => {
  // PROJ 9.8.1.
  near(preset('ESRI:54012').forward([150, 50]), [11960728.532415414, 6071482.405990218], 1e-5);
  near(preset('hammer').forward([150, 50]), [10371289.248649577, 6398017.780204226], 1e-5);
  near(preset('gnomonic-pacific').forward([150, 50]), [-2572814.360614624, 1181807.678050101], 1e-5);
  near(preset('perspective-japan').forward([150, 50]), [777089.2000227997, 1551792.3021301054], 1e-5);
});

test('proj4js reads the sets for a region or a dataset like PROJ', () => {
  // PROJ 9.8.1.
  near(preset('lcc-japan').forward([141.35, 43.06]), [106313.57805225148, 1420479.2209294506], 1e-4);
  near(preset('modis').forward([139.7, 35.7]), [12614863.896501817, 3969663.3555664886], 1e-4);
  near(preset('EPSG:9311').forward([-74, 40.7]), [2148235.6301010484, -133957.88725740826], 1e-4);
  near(preset('EPSG:5042').forward([140, -70]), [3441380.3596107913, 282229.778139106], 1e-4);
});

test('world maps go back to where they came from, up to their outline', () => {
  for (const code of ['ESRI:54012', 'hammer', 'ESRI:54042', 'ESRI:54077', 'ESRI:54003']) {
    const { forward, inverse } = preset(code);
    for (let lat = -85; lat <= 85; lat += 17) for (const lng of [-179.99, -120, 0, 1, 90, 179.99]) near(inverse(forward([lng, lat])), [lng, lat], 1e-8);
    const [x, y] = forward([180, 40]);
    assert.ok(inverse([x + 10, y]).every(Number.isNaN), code);
  }
});

test('perspectives have nothing behind the horizon', () => {
  const pacific = preset('gnomonic-pacific');
  near(pacific.inverse([0, 0]), [-175, 45], 1e-9);
  assert.ok(pacific.forward([5, -45]).every(Number.isNaN) && pacific.forward([5, 20]).every(Number.isNaN));
  const japan = preset('perspective-japan');
  near(japan.inverse([0, 0]), [138, 35], 1e-9);
  assert.ok(japan.forward([-120, 40]).every(Number.isNaN));
  assert.ok(japan.inverse([6e6, 0]).every(Number.isNaN));
  for (const { forward, inverse } of [pacific, japan]) for (const p of [[150, 40], [139, 20]]) near(inverse(forward(p)), p, 1e-9);
});

test('great circles are straight in a gnomonic map', () => {
  const { forward } = preset('gnomonic-pacific');
  const [a, b] = [[139.8, 35.5], [-118.4, 33.9]];
  const vector = ([lng, lat]: number[]) => [Math.cos(lat * Math.PI / 180) * Math.cos(lng * Math.PI / 180), Math.cos(lat * Math.PI / 180) * Math.sin(lng * Math.PI / 180), Math.sin(lat * Math.PI / 180)];
  const [u, v] = [vector(a), vector(b)];
  const [x, y, z] = u.map((c, i) => c + v[i]);
  const middle = forward([Math.atan2(y, x) * 180 / Math.PI, Math.atan2(z, Math.hypot(x, y)) * 180 / Math.PI]);
  const [p, q] = [forward(a), forward(b)];
  const off = ((q[0] - p[0]) * (middle[1] - p[1]) - (q[1] - p[1]) * (middle[0] - p[0])) / Math.hypot(q[0] - p[0], q[1] - p[1]);
  assert.ok(Math.abs(off) < 1e-3);
});

test('every preset can be converted there and back', () => {
  for (const { label, projjson } of presets) {
    const { south_latitude: s = -60, north_latitude: n = 60, west_longitude: w = -180, east_longitude: e = 180 } = projjson.bbox ?? {};
    const lng0 = projjson.conversion?.parameters.find((p: any) => /^Longitude of/.test(p.name))?.value ?? 0;
    const lat0 = projjson.conversion?.parameters.find((p: any) => /^Latitude of (natural|topocentric)/.test(p.name))?.value;
    // In the area of use, or close to the center of a view of one side of the earth.
    const p = projjson.bbox ? [w + ((e - w + 360) % 360 || 360) * 0.4, s + (n - s) * 0.6] : [lng0 + 5, (lat0 ?? 0) - 5];
    const { forward, inverse } = converter(projjson);
    const [lng, lat] = inverse(forward(p));
    assert.ok(Math.abs(((lng - p[0]) % 360 + 540) % 360 - 180) < 1e-6 && Math.abs(lat - p[1]) < 1e-6, `${label}: ${p} came back as ${[lng, lat]}`);
  }
});
