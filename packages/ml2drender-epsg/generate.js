// Explicit maintenance command. Regular builds use only the committed files.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readdirSync, writeFileSync } from 'node:fs';

const data = new URL('../../crates/epsg/data/', import.meta.url);
const requested = process.argv.slice(2);
const codes = requested.length ? requested : readdirSync(data).filter(n => n.endsWith('.json')).map(n => n.slice(0, -5));
for (const code of codes) {
  assert(/^[1-9][0-9]*$/.test(code) && Number(code) <= 0xffffffff, 'Expected a numeric EPSG code');
  const crs = JSON.parse(execFileSync('projinfo', ['-q', '-o', 'PROJJSON', 'EPSG:' + code], {
    encoding: 'utf8', env: { PATH: process.env.PATH, PROJ_NETWORK: 'OFF' },
  }));
  assert.deepEqual(crs.id, { authority: 'EPSG', code: Number(code) });
  // Preserve the field order of the existing sources across PROJ exports.
  const { base_crs, coordinate_system, conversion, ...fields } = crs;
  if (conversion) {
    const { method, parameters, ...other } = conversion;
    Object.assign(fields, { base_crs, coordinate_system, conversion: { ...other, method, parameters } });
  }
  const source = conversion ? fields : crs;
  assert.deepEqual(source, crs);
  writeFileSync(new URL(code + '.json', data), JSON.stringify(source, null, 2) + '\n');
}
