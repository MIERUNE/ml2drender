import { catalog, dictionary } from './catalog.ts';
import type { Definition } from './definition.ts';

// Expand shared text once, leaving the individual definitions packed.
const fragments: string[] = [];
const expand = (text: string) => text.replace(/~(..)/g, (_, id: string) => fragments[parseInt(id, 36)]);
for (const text of dictionary) fragments.push(expand(text));

/** The numeric EPSG codes in this offline catalog, in ascending order. */
export const epsgCodes = Object.freeze(Object.keys(catalog).map(Number));

/**
 * Resolve a code such as 6677, '6677' or 'EPSG:6677' for MapRenderer.projected().
 * Each call returns a fresh PROJJSON object. Add tileMatrixSet for tiles and cameras.
 * Throws RangeError for a code outside the catalog and TypeError for invalid input.
 */
export function epsg(code: number | string): Definition {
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
