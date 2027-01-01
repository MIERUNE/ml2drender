import { catalog, dictionary } from './dist/catalog.js';

// Expand shared text once, leaving the individual definitions packed.
const fragments = [];
const expand = text => text.replace(/~(..)/g, (_, id) => fragments[parseInt(id, 36)]);
for (const text of dictionary) fragments.push(expand(text));

export const epsgCodes = Object.freeze(Object.keys(catalog).map(Number));

export function epsg(code) {
  if (typeof code === 'string') {
    const match = /^(?:EPSG:)?([1-9][0-9]*)$/i.exec(code);
    if (!match) throw new TypeError('Expected an EPSG code such as 6677 or "EPSG:6677"');
    code = Number(match[1]);
  }
  if (!Number.isSafeInteger(code) || code <= 0) throw new TypeError('Expected a positive integer EPSG code');
  const crs = catalog[code];
  if (!crs) throw new RangeError(`EPSG:${code} is not in the offline catalog. Supply a PROJJSON object instead.`);
  return { name: `EPSG:${code}`, projjson: JSON.parse(expand(crs)) };
}
