// Build offline from the same reviewed PROJJSON files as crates/epsg/build.rs.
import assert from 'node:assert/strict';
import { mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { pack } from './pack.js';

const data = new URL('../../crates/epsg/data/', import.meta.url);
const sources = readdirSync(data).filter(name => name.endsWith('.json')).map(name => {
  const crs = JSON.parse(readFileSync(new URL(name, data), 'utf8'));
  const code = crs.id.code;
  assert(Number.isInteger(code) && code > 0 && code <= 0xffffffff && crs.id.authority === 'EPSG', name);
  assert.equal(name, code + '.json');
  // Escape the dictionary marker inside JSON strings before compression.
  return { code, json: JSON.stringify(crs).replaceAll('~', '\\u007e') };
}).sort((a, b) => a.code - b.code);
assert(sources.length, 'Empty EPSG catalog');

const { dictionary, records } = pack(sources.map(source => source.json));
const lines = [
  '// Generated from the EPSG Geodetic Parameter Dataset via PROJ.',
  'export const dictionary = [', ...dictionary.map(text => '  ' + JSON.stringify(text) + ','), '];',
  'export const catalog = {',
  ...sources.map(({ code }, i) => '  ' + code + ': ' + JSON.stringify(records[i]) + ','),
  '};', '',
];
const dist = new URL('./dist/', import.meta.url);
mkdirSync(dist, { recursive: true });
writeFileSync(new URL('catalog.js', dist), lines.join('\n'));
