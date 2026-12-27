import { away, type Position } from './guide.ts';
import type { Crs } from './projections.ts';

/** Web Mercator in degrees of the equator. It goes on past the antimeridian, as the map does. */
export const webMercator: Crs = {
  name: 'mercator', definition: {}, origin: [-180, 180], extent: 360, area: 360,
  converter: {
    forward: ([lng, lat]) => [lng, Math.log(Math.tan(Math.PI / 4 + lat * Math.PI / 360)) * 180 / Math.PI],
    inverse: ([x, y]) => [x, Math.atan(Math.exp(y * Math.PI / 180)) * 360 / Math.PI - 90],
  },
};

/** An ellipse by its middle and the ends of two of its radii, in pixels. */
export interface Ellipse { middle: Position; north: Position; east: Position }

/** Pixels between two circles where the scale is that of the equator of Web Mercator, at least. */
const APART = 55;
/** Pixels between the places that are looked up on the screen. */
const SAMPLE = 32;
/** Those stretched more say little and cover the others, as at the far side of an azimuthal map. */
const MOST = 5;

/** Degrees between two circles. They divide a full turn. */
function spacing(least: number): number {
  if (least > 5) return [10, 15, 30].find(step => step >= least) ?? 30;
  const power = 10 ** Math.floor(Math.log10(least));
  return power * [1, 2, 5, 10].find(n => n * power >= least)!;
}

/**
 * Tissot's indicatrices: equally large circles on the earth, as `crs` draws them, on a map of `width` by `height`
 * pixels with `middle` at its center. Each has the shape an infinitely small one has, on a sphere: always round in a
 * conformal projection and always as large in an equal-area one.
 */
export function indicatrices({ converter, extent }: Crs, middle: Position, unitsPerPixel: number, width: number, height: number): Ellipse[] {
  const degreesPerPixel = unitsPerPixel * 360 / extent;
  const step = spacing(APART * degreesPerPixel);
  const radius = step * 0.3;
  const small = Math.min(step / 1000, 0.01);
  const at = ([x, y]: Position) => [width / 2 + (x - middle[0]) / unitsPerPixel, height / 2 - (y - middle[1]) / unitsPerPixel];
  const looked = new Set<string>();
  const found = new Map<string, Ellipse>();
  const add = (row: number, column: number, wide: number) => {
    const key = `${row} ${column}`;
    if (looked.has(key)) return;
    looked.add(key);
    const place = { lat: row * step, lng: (column + 0.5) * wide };
    const [p, n, e] = [[place.lng, place.lat], away(place, small, 0), away(place, small, 90)].map(q => at(converter.forward(q)));
    const [north, east] = [n, e].map(q => q.map((v, i) => (v - p[i]) * radius / small));
    // Also those without a position, or on the seam of the map.
    if (!(Math.max(Math.hypot(...north), Math.hypot(...east)) < MOST * radius / degreesPerPixel)) return;
    // The two sides of the antimeridian can be the same place.
    found.set(p.map(Math.round).join(' '), { middle: p, north, east });
  };
  // Around what the screen shows, so that it takes as long at any zoom.
  for (let y = -SAMPLE; y <= height + SAMPLE; y += SAMPLE) {
    for (let x = -SAMPLE; x <= width + SAMPLE; x += SAMPLE) {
      const [lng, lat] = converter.inverse([middle[0] + (x - width / 2) * unitsPerPixel, middle[1] - (y - height / 2) * unitsPerPixel]);
      if (!Number.isFinite(lng) || !Number.isFinite(lat)) continue;
      const south = Math.floor(lat / step);
      for (const row of [south, south + 1]) {
        // No circles on the poles, and fewer toward them.
        if (Math.abs(row * step) > 90 - step / 2) continue;
        const around = 360 / step;
        const fewer = [1, 2, 3, 4, 6, 12].find(m => m * Math.cos(row * step * Math.PI / 180) > 0.7 && Number.isInteger(+(around / m).toFixed(6))) ?? 12;
        const wide = step * fewer;
        const west = Math.floor(lng / wide - 0.5);
        for (const column of [west, west + 1]) add(row, column, wide);
      }
    }
  }
  return [...found.values()];
}

/** SVG of `ellipses`. */
export const distortionSvg = (ellipses: Ellipse[]) => ellipses.map(({ middle, north, east }) =>
  `<circle class="distortion" r="1" transform="matrix(${[...east, ...north, ...middle].map(v => v.toFixed(2)).join(' ')})" />`).join('');
