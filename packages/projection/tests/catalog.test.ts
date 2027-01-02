import assert from 'node:assert/strict';
import { test } from 'node:test';
import { epsg, epsgCodes } from '@ml2d/projection/epsg';

test('numbers, numeric strings and authority codes give independent definitions', () => {
  const japan = epsg('EPSG:6677');
  assert.equal(japan.name, 'EPSG:6677');
  assert.deepEqual(japan, epsg('6677'));
  assert.deepEqual(japan, epsg(6677));
  assert.deepEqual(japan, epsg('epsg:6677'));
  assert.equal(japan.projjson.coordinate_system!.axis[0].direction, 'north');
  japan.projjson.coordinate_system!.axis[0].direction = 'south';
  assert.equal(epsg(6677).projjson.coordinate_system!.axis[0].direction, 'north');
  assert.equal(epsg(6678).projjson.coordinate_system!.axis[0].direction, 'north');
});

test('catalog contains all WGS 84 UTM zones and Japanese plane rectangular systems', () => {
  assert.ok(Object.isFrozen(epsgCodes));
  assert.deepEqual(epsgCodes, [...new Set(epsgCodes)].sort((a, b) => a - b));
  for (const code of epsgCodes) {
    const { name, projjson } = epsg(code);
    assert.equal(name, 'EPSG:' + code);
    assert.deepEqual(projjson.id, { authority: 'EPSG', code });
  }
  for (let i = 1; i <= 60; i++) {
    assert.ok(epsgCodes.includes(32600 + i) && epsgCodes.includes(32700 + i));
  }
  for (let i = 1; i <= 19; i++) {
    assert.ok(epsgCodes.includes(2442 + i) && epsgCodes.includes(6668 + i));
  }
});

test('malformed inputs and missing definitions are distinguishable', () => {
  for (const invalid of [0, -1, NaN, Infinity, 4326.5, null, {}, 'EPSG:', '1e3', ' 4326', '4326x', 'ESRI:4326']) {
    // Exercise invalid callers from plain JavaScript too.
    assert.throws(() => Reflect.apply(epsg, undefined, [invalid]), TypeError);
  }
  assert.throws(() => epsg(999999), { name: 'RangeError', message: /EPSG:999999/ });
});
