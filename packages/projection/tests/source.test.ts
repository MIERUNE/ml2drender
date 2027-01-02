import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { test } from 'node:test';
import { epsg, epsgCodes } from '@ml2d/projection/epsg';

test('the packaged catalog reproduces every source PROJJSON file', () => {
  const data = new URL('../../../crates/epsg/data/', import.meta.url);
  const names = readdirSync(data).filter(name => name.endsWith('.json'));
  assert.deepEqual(epsgCodes.map(code => code + '.json').sort(), names.sort());
  for (const code of epsgCodes) {
    const source = JSON.parse(readFileSync(new URL(code + '.json', data), 'utf8'));
    assert.deepEqual(epsg(code).projjson, source, 'EPSG:' + code);
  }
});
