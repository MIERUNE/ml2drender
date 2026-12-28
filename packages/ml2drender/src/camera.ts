import { coreView, mercatorLat, mercatorY, type ReadonlyView, type View } from './api.ts';

type Point = readonly [x: number, y: number];

/** An absolute change from the start of a Web Mercator gesture. */
export interface MercatorTransform {
  /** Anchor in CSS pixels from the top left. Defaults to the map center. */
  from?: readonly [x: number, y: number];
  /** Destination of the anchor, in CSS pixels. Defaults to `from`. */
  to?: readonly [x: number, y: number];
  /** Target zoom, clamped to the renderer's range of -2 through 22. */
  zoom?: number;
  /** Target bearing in degrees clockwise from north. */
  bearing?: number;
}

/** Size, orientation and visible insets for a Web Mercator bounds fit. */
export interface MercatorFitOptions extends Pick<View, 'width' | 'height' | 'pixelRatio' | 'margin' | 'bearing'> {
  /** CSS pixels to leave inside the viewport, either uniform or per edge. Defaults to zero. */
  padding?: number | { top?: number; right?: number; bottom?: number; left?: number };
  /** Greatest allowed zoom, from -2 through 22. Defaults to 22. */
  maxZoom?: number;
}

export const clampZoom = (zoom: number) => Math.max(-2, Math.min(22, zoom));
export const worldSize = (zoom: number) => 512 * 2 ** zoom;

// Match the flat ScreenCamera. At fractional density each bitmap dimension
// is rounded independently, then displayed at the requested CSS size.
function scale(size: number, ratio: number): number {
  const value = Math.round(size * ratio) / (size * ratio);
  if (!(value > 0)) throw new RangeError('Expected a non-empty output image');
  return value;
}

export function constrainY(y: number, height: number, world: number) {
  const edge = Math.min(0.5, height / (2 * world));
  return Math.max(edge, Math.min(1 - edge, y));
}

export type SessionView = View & {
  /** Optional origin of a whole-output-pixel drag, in degrees. A reuse hint
   * from attachMapCanvas. Ignored if the center is off the indicated grid. */
  pixelPanOrigin?: View['center'];
};

// One grid per gesture. Project the cumulative displacement so a delayed
// renderer can skip any number of samples without losing fractional motion.
export function pixelPan(view: ReadonlyView, origin: ReadonlyView['center']) {
  if (view.bearing || view.margin || view.zoom !== clampZoom(view.zoom)
    || !Array.isArray(origin) || origin.length !== 2 || !origin.every(Number.isFinite)) return;
  const world = worldSize(view.zoom);
  const pixels = world * (view.pixelRatio ?? 1);
  const y = mercatorY(origin[1]);
  const dx = Math.round((view.center[0] - origin[0]) / 360 * pixels);
  const dy = Math.round((mercatorY(view.center[1]) - y) * pixels);
  const endY = y + dy / pixels;
  if (dx !== (dx | 0) || dy !== (dy | 0) || y !== constrainY(y, view.height, world)
    || endY !== constrainY(endY, view.height, world)) return;
  const center: View['center'] = [dx ? origin[0] + dx / pixels * 360 : origin[0], dy ? mercatorLat(endY) : origin[1]];
  return { center, dx, dy };
}

// Rotate a screen displacement back into world axes before changing zoom.
function worldOffset(x: number, y: number, bearing: number, world: number): Point {
  const angle = bearing * (Math.PI / 180);
  const c = Math.cos(angle), s = Math.sin(angle);
  return [(x * c - y * s) / world, (x * s + y * c) / world];
}

/** Propose a pan, zoom and/or rotation of a flat Web Mercator view.
 * Pass the same starting view and `from` for every sample of a drag. The
 * anchor follows `to` unless constrained at the north or south world edge.
 * The caller decides whether to submit the result. No renderer is required. */
export function transformMercatorView(view: ReadonlyView, change: MercatorTransform): View {
  const { lng, lat, zoom, bearing, width, height, pixelRatio } = coreView(view, false);
  const { from, to = from, zoom: target = zoom, bearing: angle = bearing } = change;
  if (!Number.isFinite(target) || !Number.isFinite(angle)) throw new RangeError('Expected finite zoom and bearing');
  const sx = scale(width, pixelRatio), sy = scale(height, pixelRatio);
  const offset = (point: Point | undefined, degrees: number, world: number): Point => {
    if (point === undefined) return [0, 0];
    const [x, y] = point;
    if (!Number.isFinite(x) || !Number.isFinite(y)) throw new RangeError('Expected a finite CSS point');
    return worldOffset(x * sx - width / 2, y * sy - height / 2, degrees, world);
  };
  const nextZoom = clampZoom(target);
  const before = worldSize(clampZoom(zoom)), after = worldSize(nextZoom);
  const [x0, y0] = offset(from, bearing, before);
  const [x1, y1] = offset(to, angle, after);
  const next: View = { ...view, center: [lng, lat], zoom: nextZoom };
  if (angle !== bearing) next.bearing = angle;
  // Exact no-ops must keep equal inputs equal, including an omitted bearing.
  if (x0 === x1 && y0 === y1 && before === after) return next;
  const startY = mercatorY(lat);
  const visibleY = constrainY(startY, height, before);
  const endY = constrainY(visibleY + (y0 - y1), height, after);
  next.center = [lng + 360 * (x0 - x1), endY === startY ? lat : mercatorLat(endY)];
  if (!next.center.every(Number.isFinite)) throw new RangeError('Camera movement exceeds the coordinate range');
  return next;
}

/** Fit [west, south, east, north] to a flat Web Mercator viewport, before
 * or after mounting a map. West greater than east crosses the antimeridian.
 * A point uses `maxZoom`. The renderer's zoom and polar limits still apply. */
export function fitMercatorBounds(
  bounds: readonly [west: number, south: number, east: number, north: number],
  options: MercatorFitOptions,
): View {
  const { width, height, bearing, pixelRatio } = coreView({ ...options, center: [0, 0], zoom: 0 }, false);
  const { padding = 0, maxZoom = 22, margin } = options;
  if (!Number.isFinite(maxZoom) || maxZoom !== clampZoom(maxZoom)) throw new RangeError('maxZoom must be in -2..=22');
  if (typeof padding !== 'number' && (!padding || typeof padding !== 'object' || Array.isArray(padding))) {
    throw new RangeError('Expected a number or per-edge padding');
  }
  const { top = 0, right = 0, bottom = 0, left = 0 } = typeof padding === 'number'
    ? { top: padding, right: padding, bottom: padding, left: padding } : padding;
  if (![top, right, bottom, left].every(n => Number.isFinite(n) && n >= 0)
    || left + right >= width || top + bottom >= height) {
    throw new RangeError('Expected non-negative padding leaving room for the map');
  }
  const [west, south, east, north] = bounds;
  const span = east - west + (east < west ? 360 : 0);
  if (![west, south, east, north].every(Number.isFinite) || span < 0 || span > 360 || south > north) {
    throw new RangeError('Expected [west, south, east, north] within one world');
  }
  const sx = scale(width, pixelRatio), sy = scale(height, pixelRatio);
  const y0 = mercatorY(north), y1 = mercatorY(south);
  const dx = span / 360, dy = y1 - y0;
  // Project all four corners by taking the extent along each rotated axis.
  const angle = bearing * (Math.PI / 180);
  const c = Math.abs(Math.cos(angle)), s = Math.abs(Math.sin(angle));
  const fitX = (width - left - right) * sx / (dx * c + dy * s);
  const fitY = (height - top - bottom) * sy / (dx * s + dy * c);
  const zoom = clampZoom(Math.min(maxZoom, Math.log2(Math.min(fitX, fitY) / 512)));
  const world = worldSize(zoom);
  const [ox, oy] = worldOffset(
    ((width + left - right) * sx - width) / 2,
    ((height + top - bottom) * sy - height) / 2,
    bearing, world,
  );
  const center: View['center'] = [west + span / 2 - 360 * ox, mercatorLat(constrainY((y0 + y1) / 2 - oy, height, world))];
  return { center, zoom, bearing, width, height, pixelRatio, margin };
}
