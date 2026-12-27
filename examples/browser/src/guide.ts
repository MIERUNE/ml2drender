import type { Crs } from './projections.ts';

export type Position = number[];
/** What the parameters of a projection refer to. Angles are in degrees. */
export interface Marks {
  center: { lat: number; lng: number };
  /** Mark the center itself. */
  point?: boolean;
  /** Mark how far things are from the center, for a projection that keeps this in meters. */
  distances?: boolean;
  /** Mark the meridian of the center. */
  meridian?: boolean;
  /** Standard parallels. */
  parallels?: number[];
  /** How far from the center the scale is true. */
  radius?: number;
  /** Where the line an oblique projection is made along goes from the center, clockwise from the top of the map. */
  bearing?: number;
}
/** `Marks` in the units of a CRS. */
export interface Guide { point?: Position; distancesFrom?: Position; lines: Position[][] }

const RADIANS = Math.PI / 180;

/** The position `distance` degrees from `center` on a sphere, in `direction` clockwise from north. */
export function away({ lat, lng }: Marks['center'], distance: number, direction: number): Position {
  // Exactly at a pole there is no direction to start in.
  const phi = Math.min(Math.max(lat, -89.999999), 89.999999) * RADIANS;
  const [r, d] = [distance * RADIANS, direction * RADIANS];
  const sin = Math.sin(phi) * Math.cos(r) + Math.cos(phi) * Math.sin(r) * Math.cos(d);
  const turn = Math.atan2(Math.sin(d) * Math.sin(r) * Math.cos(phi), Math.cos(r) - Math.sin(phi) * sin);
  return [lng + turn / RADIANS, Math.asin(sin) / RADIANS];
}

export function guide({ converter, extent }: Crs, { center, point: marked, distances, meridian, parallels = [], radius, bearing }: Marks): Guide {
  const { lat, lng } = center;
  const middle = converter.forward([lng, lat]);
  const placed = middle.every(Number.isFinite);
  const lines: Position[][] = [];
  const add = (positions: Position[]) => {
    let line: Position[] = [];
    for (const position of positions) {
      const p = converter.forward(position);
      const last = line.at(-1);
      // The far side of the earth has no position, and the seam of the map is a jump.
      const joined = p.every(Number.isFinite) && (!last || Math.hypot(p[0] - last[0], p[1] - last[1]) < extent / 8);
      if (!joined) {
        if (line.length > 1) lines.push(line);
        line = [];
      }
      if (p.every(Number.isFinite)) line.push(p);
    }
    if (line.length > 1) lines.push(line);
  };
  if (meridian) add(Array.from({ length: 181 }, (_, i) => [lng, i - 90]));
  // Just short of the seam, so that both ends stay on their own side.
  for (const parallel of parallels) add(Array.from({ length: 181 }, (_, i) => [lng + (i - 90) * 1.9999, parallel]));
  if (radius) add(Array.from({ length: 181 }, (_, i) => away(center, radius, i * 2)));
  if (bearing !== undefined && placed) {
    // Straight on the map, as far as the map goes.
    const [dx, dy] = [Math.sin(bearing * RADIANS), Math.cos(bearing * RADIANS)];
    add(Array.from({ length: 361 }, (_, i) => (i - 180) / 180 * extent).map(d => converter.inverse([middle[0] + dx * d, middle[1] + dy * d])));
  }
  return { point: marked && placed ? middle : undefined, distancesFrom: distances && placed ? middle : undefined, lines };
}

/** The longest distance to mark. Nothing on earth is much further away than this. */
const FARTHEST = 19_900;
/** Pixels between two circles, at least. */
const APART = 70;

export interface Ring { km: number; radius: number; label: Position }

/** Circles at round distances around `center`, in pixels, as far as a map of `width` by `height` shows them. */
export function rings([x, y]: Position, kmPerPixel: number, width: number, height: number): Ring[] {
  const least = APART * kmPerPixel;
  const power = 10 ** Math.floor(Math.log10(least));
  const step = power * [1, 2, 5, 10].find(n => n * power >= least)!;
  const outside = [Math.max(-x, 0, x - width), Math.max(-y, 0, y - height)];
  const nearest = Math.hypot(...outside) * kmPerPixel;
  const farthest = Math.min(Math.hypot(Math.max(x, width - x), Math.max(y, height - y)) * kmPerPixel, FARTHEST);
  // Toward the middle of the screen from a center that is not on it. Otherwise clear of the axes.
  const angle = nearest ? Math.atan2(height / 2 - y, width / 2 - x) : Math.PI / 4;
  const found: Ring[] = [];
  for (let i = Math.max(Math.ceil(nearest / step), 1); i * step <= farthest; i++) {
    const radius = i * step / kmPerPixel;
    found.push({ km: +(i * step).toPrecision(12), radius, label: [x + radius * Math.cos(angle), y + radius * Math.sin(angle)] });
  }
  return found;
}

const distance = (km: number) => km < 1 ? `${+(km * 1000).toPrecision(6)} m` : `${km.toLocaleString('en-US')} km`;

/** SVG of a guide for a map of `width` by `height` pixels with `middle` at its center. */
export function guideSvg({ point, distancesFrom, lines }: Guide, middle: Position, unitsPerPixel: number, width: number, height: number): string {
  const at = ([x, y]: Position) => [width / 2 + (x - middle[0]) / unitsPerPixel, height / 2 - (y - middle[1]) / unitsPerPixel];
  const text = (p: Position) => p.map(v => v.toFixed(1)).join(' ');
  let content = '';
  let d = lines.map(line => `M${line.map(p => text(at(p))).join('L')}`).join('');
  if (point) {
    const [x, y] = at(point).map(v => v.toFixed(1));
    d += `M${x} ${y}m-15 0h10m10 0h10M${x} ${y}m0-15v10m0 10v10m-5-15a5 5 0 1 0 10 0a5 5 0 1 0-10 0`;
  }
  if (distancesFrom) {
    const center = at(distancesFrom);
    const [x, y] = center.map(v => v.toFixed(1));
    const circles = rings(center, unitsPerPixel / 1000, width, height);
    const tag = (name: string) => circles.map(({ radius }) => `<circle class="${name}" cx="${x}" cy="${y}" r="${radius.toFixed(1)}" />`).join('');
    content = tag('edge') + tag('line') +
      circles.map(({ km, label: [lx, ly] }) => `<text x="${lx.toFixed(1)}" y="${ly.toFixed(1)}">${distance(km)}</text>`).join('');
  }
  return `${content}<path class="edge" d="${d}" /><path class="line" d="${d}" />`;
}
