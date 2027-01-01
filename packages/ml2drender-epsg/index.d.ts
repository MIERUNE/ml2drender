/** The numeric EPSG codes in this offline catalog, in ascending order. */
export declare const epsgCodes: readonly number[];

/**
 * Resolve a code such as 6677, '6677' or 'EPSG:6677' for MapRenderer.projected().
 * Each call returns a fresh PROJJSON object. Add tileMatrixSet for tiles and cameras.
 * Throws RangeError for a code outside the catalog and TypeError for invalid input.
 */
export declare function epsg(code: number | string): {
  name: `EPSG:${number}`;
  projjson: { type: string; name: string; id: { authority: 'EPSG'; code: number } };
};
