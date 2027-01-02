import epsg6677 from '../../../crates/epsg/data/6677.json' with { type: 'json' };
import { MapRenderer, type Crs, type ProjectedRenderer, type StyleSpecification } from '../../../packages/ml2drender/src/index.ts';

/** Easting and northing in EPSG:6677 metres (east first, north second). */
export type CrsPoint = readonly [east: number, north: number];
export type LngLat = readonly [lng: number, lat: number];

/**
 * JGD2024 / Japan Plane Rectangular CS IX (Tokyo area) with a power-of-two grid.
 * At zoom 12, 1 CSS px = 262144 / (512 * 2^12) = 0.125 m (~1:472 at 96 dpi).
 */
export const JAPAN_ZONE_IX: Crs = {
  name: 'EPSG:6677',
  projjson: epsg6677,
  tileMatrixSet: {
    origin: [-100_000, 100_000],
    extentAtZoom0: 262_144,
  },
};

const EMPTY_STYLE: StyleSpecification = { version: 8, sources: {}, layers: [] };

/**
 * Public-API-only CRS coordinate converter.
 *
 * Screen <-> CRS conversion now runs directly on `PresentedMap.crsToScreen` / `screenToCrs`
 * without Wasm calls. This helper remains only because `MapSession` does not yet accept
 * projected-CRS untiled batches directly, so initial/edited GeoJSON coordinates must still
 * be converted from EPSG:6677 metres to longitude/latitude.
 */
export class CrsTransform {
  readonly #renderer: MapRenderer;
  readonly #projected: ProjectedRenderer;

  private constructor(renderer: MapRenderer, crs: Crs) {
    this.#renderer = renderer;
    this.#projected = renderer.projected(crs);
  }

  static async create(crs: Crs, wasm?: WebAssembly.Module): Promise<CrsTransform> {
    const renderer = await MapRenderer.init(EMPTY_STYLE, { wasm, cache: { ttlMs: 0 } });
    return new CrsTransform(renderer, crs);
  }

  /** Degrees -> CRS [east, north] metres. */
  lngLatToCrs(lngLat: LngLat): CrsPoint {
    const out = this.#projected.project([lngLat[0], lngLat[1]]);
    if (!out) throw new RangeError(`Cannot project lngLat ${JSON.stringify(lngLat)} into CRS`);
    return [out[0], out[1]];
  }

  /** CRS [east, north] metres -> degrees. */
  crsToLngLat(xy: CrsPoint): LngLat {
    const out = this.#projected.unproject([xy[0], xy[1]]);
    if (!out) throw new RangeError(`Cannot unproject CRS point ${JSON.stringify(xy)}`);
    return [out[0], out[1]];
  }

  dispose(): void {
    this.#renderer.dispose();
  }
}

/** CRS metres per CSS pixel at a given QuadTileMatrixSet zoom. */
export function metresPerCssPixel(crs: Crs, zoom: number): number {
  const grid = crs.tileMatrixSet;
  if (!grid || !('extentAtZoom0' in grid)) {
    throw new TypeError('Expected a QuadTileMatrixSet');
  }
  return grid.extentAtZoom0 / (512 * 2 ** zoom);
}

/** Compute the zoom whose 96 dpi CSS scale equals `1 : scaleDenominator`. */
export function zoomForMapScale(crs: Crs, scaleDenominator: number): number {
  const grid = crs.tileMatrixSet;
  if (!grid || !('extentAtZoom0' in grid)) {
    throw new TypeError('Expected a QuadTileMatrixSet');
  }
  const metresPerPx = (0.0254 / 96) * scaleDenominator;
  return Math.log2(grid.extentAtZoom0 / (512 * metresPerPx));
}
