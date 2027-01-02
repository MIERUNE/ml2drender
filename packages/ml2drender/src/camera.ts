import { type CoreBox, type ProjectionMath, type ScreenCamera, type StyleCameraState, coreView, mercatorLat, mercatorY, type ReadonlyView, type View } from './api.ts';

type Point = readonly [x: number, y: number];

const DEG = Math.PI / 180;
const RAD = 180 / Math.PI;
const MAX_LAT = 85.0511287798066;

/** Spherical style projections supported by {@link transformGlobeView}. */
export type GlobeProjection = 'globe' | 'vertical-perspective';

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

/** An absolute change from the start of a globe or vertical-perspective gesture. */
export interface GlobeTransform extends MercatorTransform {
  /** `'globe'` transitions to Web Mercator between zoom 11 and 12 (default);
   * `'vertical-perspective'` remains spherical at every zoom. */
  readonly projection?: GlobeProjection;
}

/** Size, orientation and visible insets for a Web Mercator bounds fit. */
export interface MercatorFitOptions extends Pick<View, 'width' | 'height' | 'pixelRatio' | 'margin' | 'bearing'> {
  /** CSS pixels to leave inside the viewport, either uniform or per edge. Defaults to zero. */
  padding?: number | { top?: number; right?: number; bottom?: number; left?: number };
  /** Greatest allowed zoom, from -2 through 22. Defaults to 22. */
  maxZoom?: number;
}

export const clampZoom = (zoom: number) => Math.max(-2, Math.min(22, zoom));
export const clampGlobeLat = (lat: number) => Math.max(-MAX_LAT, Math.min(MAX_LAT, lat));
export const worldSize = (zoom: number) => 512 * 2 ** zoom;

/** Match `ml-style-vm` / MapLibre GL JS globeness (1 = sphere, 0 = flat Web Mercator). */
export function globeWeight(zoom: number, projection: GlobeProjection = 'globe'): number {
  if (projection === 'vertical-perspective') return 1;
  if (zoom <= 11) return 1;
  if (zoom >= 12) return 0;
  return 12 - zoom;
}

function wrapDeltaDeg(degrees: number): number {
  const d = degrees % 360;
  return d > 180 ? d - 360 : d < -180 ? d + 360 : d;
}

function wrapPi(rad: number): number {
  let r = (rad + Math.PI) % (2 * Math.PI);
  if (r < 0) r += 2 * Math.PI;
  return r - Math.PI;
}

// Match the flat ScreenCamera. At fractional density each bitmap dimension
// is rounded independently, then displayed at the requested CSS size.
function scale(size: number, ratio: number): number {
  const value = Math.round(size * ratio) / (size * ratio);
  if (!(value > 0)) throw new RangeError('Expected a non-empty output image');
  return value;
}

// Match ScreenCamera::scale() and ScreenCamera::rotate() in crates/core/src/screen.rs.
function screenScale(size: number, ratio: number): number {
  const value = Math.round(size * ratio) / size;
  if (!(value > 0)) throw new RangeError('Expected a non-empty output image');
  return value;
}

function rotateScreen(x: number, y: number, bearing: number, sx: number, sy: number): [number, number] {
  const rad = bearing * DEG;
  const s = Math.sin(rad), c = Math.cos(rad);
  return [x * c - y * s * (sy / sx), x * s * (sx / sy) + y * c];
}

interface GlobeParams {
  readonly lng0: number;
  readonly phi0: number;
  readonly sinph0: number;
  readonly cosph0: number;
  readonly radius: number;
  readonly dist: number;
  readonly hOverR: number;
  readonly horizonZ: number;
  readonly diskRadius: number;
  readonly world: number;
  readonly centerMy: number;
  readonly weight: number;
}

function makeGlobeParams(lng0: number, lat0: number, zoom: number, height: number, weight: number): GlobeParams {
  const world = worldSize(zoom);
  const clampedLat0 = clampGlobeLat(lat0);
  const phi0 = Math.max(-90, Math.min(90, lat0)) * DEG;
  const sinph0 = Math.sin(phi0);
  const cosph0 = Math.cos(phi0);
  const planetScale = Math.cos(Math.abs(clampedLat0) * DEG);
  const radius = world / (2 * Math.PI) / planetScale;
  const dist = 1.5 * height;
  const hOverR = dist / radius;
  const horizonZ = 1 / (1 + hOverR);
  const diskRadius = radius * Math.sqrt(hOverR / (2 + hOverR));
  const centerMy = mercatorY(clampedLat0);
  return { lng0, phi0, sinph0, cosph0, radius, dist, hOverR, horizonZ, diskRadius, world, centerMy, weight };
}

function globeForwardVP(p: GlobeParams, lam: number, phi: number): [number, number, number, number] {
  const sinphi = Math.sin(phi), cosphi = Math.cos(phi);
  const sinlam = Math.sin(lam), coslam = Math.cos(lam);
  const sDphi = Math.sin(0.5 * (phi - p.phi0));
  const sLam = Math.sin(0.5 * lam);
  const oneMinusZ = 2 * (sDphi * sDphi + cosphi * p.cosph0 * sLam * sLam);
  const z = 1 - oneMinusZ;
  const gx = p.radius * cosphi * sinlam;
  const gy = p.radius * (sinphi * p.cosph0 - cosphi * p.sinph0 * coslam);
  const gw = p.dist + p.radius * oneMinusZ;
  return [gx, gy, gw, z];
}

function globeForward(p: GlobeParams, lng: number, lat: number): [number, number] | null {
  const dLon = Math.abs(lng - p.lng0) <= 180 ? lng - p.lng0 : wrapDeltaDeg(lng - p.lng0);
  const lam = dLon * DEG;
  const phi = Math.max(-90, Math.min(90, lat)) * DEG;
  const [gx, gy, gw, z] = globeForwardVP(p, lam, phi);
  if (p.weight >= 0.9999) {
    if (z < p.horizonZ - 1e-12) return null;
    const s = p.dist / gw;
    return [gx * s, gy * s];
  }
  if (p.weight > 0.2 && z < p.horizonZ - 1e-12) return null;
  const my = mercatorY(clampGlobeLat(lat));
  const fx = (lam / (2 * Math.PI)) * p.world;
  const fy = -(my - p.centerMy) * p.world;
  const g = p.weight;
  const w = p.dist * (1 - g) + gw * g;
  if (!(w > 1e-12)) return null;
  const s = p.dist / w;
  return [(fx * (1 - g) + gx * g) * s, (fy * (1 - g) + gy * g) * s];
}

function globeInverseVP(p: GlobeParams, x: number, y: number): [number, number] | null {
  const a = x / p.dist, b = y / p.dist;
  const r2 = a * a + b * b;
  const p2m1 = p.hOverR * (2 + p.hOverR);
  const disc = 1 - r2 * p2m1;
  if (disc < 0) return null;
  const pp = 1 + p.hOverR;
  const s = p2m1 / (pp + Math.sqrt(disc));
  const xp = a * s, yp = b * s, zp = pp - s;
  const sinPhi = Math.max(-1, Math.min(1, yp * p.cosph0 + zp * p.sinph0));
  const zEq = zp * p.cosph0 - yp * p.sinph0;
  const lam = Math.atan2(xp, zEq);
  const phi = Math.asin(sinPhi);
  const lng = wrapDeltaDeg(p.lng0 + lam * RAD);
  const lat = phi * RAD;
  return Number.isFinite(lng) && Number.isFinite(lat) ? [lng, lat] : null;
}

function globeInverse(p: GlobeParams, x: number, y: number): [number, number] | null {
  if (p.weight >= 0.9999) return globeInverseVP(p, x, y);
  let cur = globeInverseVP(p, x, y);
  if (!cur) {
    const my = p.centerMy - y / p.world;
    if (my < 0 || my > 1) return null;
    cur = [wrapDeltaDeg(p.lng0 + (x / p.world) * 360), mercatorLat(my)];
  }
  let [lng, lat] = cur;
  const eps = 1e-5;
  for (let iter = 0; iter < 8; iter++) {
    const f = globeForward(p, lng, lat);
    if (!f) return null;
    const rx = f[0] - x, ry = f[1] - y;
    if (rx * rx + ry * ry < 1e-14) return [wrapDeltaDeg(lng), lat];
    const fl = globeForward(p, lng + eps, lat);
    const dLat = lat + eps <= 90 ? eps : -eps;
    const fp = globeForward(p, lng, lat + dLat);
    if (!fl || !fp) return null;
    const j00 = (fl[0] - f[0]) / eps, j10 = (fl[1] - f[1]) / eps;
    const j01 = (fp[0] - f[0]) / dLat, j11 = (fp[1] - f[1]) / dLat;
    const det = j00 * j11 - j01 * j10;
    if (Math.abs(det) < 1e-24) return null;
    lng -= (j11 * rx - j01 * ry) / det;
    lat = Math.max(-90, Math.min(90, lat - (-j10 * rx + j00 * ry) / det));
  }
  const f = globeForward(p, lng, lat);
  if (!f) return null;
  const rx = f[0] - x, ry = f[1] - y;
  return rx * rx + ry * ry < 1e-6 ? [wrapDeltaDeg(lng), lat] : null;
}

// Initial closed-form estimate of center [lng, lat] placing (anchorLng, anchorLat) at (tx, ty).
function estimateGlobeCenter(
  anchorLng: number,
  anchorLat: number,
  tx: number,
  ty: number,
  startLng: number,
  startLat: number,
  zoom: number,
  height: number,
  weight: number,
): [number, number] {
  const ref = makeGlobeParams(startLng, startLat, zoom, height, weight);
  const a = tx / ref.dist, b = ty / ref.dist;
  const r2 = a * a + b * b;
  const p2m1 = ref.hOverR * (2 + ref.hOverR);
  const disc = 1 - r2 * p2m1;
  if (disc >= 0) {
    const pp = 1 + ref.hOverR;
    const s = p2m1 / (pp + Math.sqrt(disc));
    const ux = a * s, uy = b * s, uz = pp - s;
    const r = Math.hypot(uy, uz);
    if (r > 1e-12) {
      const alpha = Math.atan2(uy, uz);
      const ratio = Math.max(-1, Math.min(1, Math.sin(anchorLat * DEG) / r));
      const a1 = Math.asin(ratio);
      const c1 = wrapPi(a1 - alpha);
      const c2 = wrapPi(Math.PI - a1 - alpha);
      const phi0 = Math.abs(c1 - ref.phi0) <= Math.abs(c2 - ref.phi0) ? c1 : c2;
      const clampedPhi0 = clampGlobeLat(phi0 * RAD) * DEG;
      const dLam = Math.atan2(ux, uz * Math.cos(clampedPhi0) - uy * Math.sin(clampedPhi0));
      return [anchorLng - dLam * RAD, clampedPhi0 * RAD];
    }
  }
  const my = Math.max(0, Math.min(1, mercatorY(clampGlobeLat(anchorLat)) + ty / ref.world));
  return [anchorLng - (tx / ref.world) * 360, clampGlobeLat(mercatorLat(my))];
}

// Solve globeForward(center, anchor) == (tx, ty) accounting for latitude-dependent planetScale and transition blend.
function solveGlobeCenter(
  anchorLng: number,
  anchorLat: number,
  tx: number,
  ty: number,
  startLng: number,
  startLat: number,
  zoom: number,
  height: number,
  weight: number,
): [number, number] {
  let [lng, lat] = estimateGlobeCenter(anchorLng, anchorLat, tx, ty, startLng, startLat, zoom, height, weight);
  const eps = 1e-5;
  for (let iter = 0; iter < 10; iter++) {
    const p = makeGlobeParams(lng, lat, zoom, height, weight);
    const f = globeForward(p, anchorLng, anchorLat);
    if (!f) break;
    const rx = f[0] - tx, ry = f[1] - ty;
    if (rx * rx + ry * ry < 1e-12) break;
    const fl = globeForward(makeGlobeParams(lng + eps, lat, zoom, height, weight), anchorLng, anchorLat);
    const dLat = lat + eps <= MAX_LAT ? eps : -eps;
    const fp = globeForward(makeGlobeParams(lng, lat + dLat, zoom, height, weight), anchorLng, anchorLat);
    if (!fl || !fp) break;
    const j00 = (fl[0] - f[0]) / eps, j10 = (fl[1] - f[1]) / eps;
    const j01 = (fp[0] - f[0]) / dLat, j11 = (fp[1] - f[1]) / dLat;
    const det = j00 * j11 - j01 * j10;
    if (Math.abs(det) < 1e-24) break;
    let stepLng = -(j11 * rx - j01 * ry) / det;
    let stepLat = -(-j10 * rx + j00 * ry) / det;
    // If hitting a polar cap clamp, keep horizontal drag responsive along the cap.
    const nextLat = clampGlobeLat(lat + stepLat);
    if ((lat === MAX_LAT && stepLat > 0) || (lat === -MAX_LAT && stepLat < 0)) {
      const denom = j00 * j00 + j10 * j10;
      stepLng = denom > 1e-24 ? -(j00 * rx + j10 * ry) / denom : 0;
      stepLat = 0;
    } else {
      stepLat = nextLat - lat;
    }
    const maxStep = 30;
    const mag = Math.hypot(stepLng, stepLat);
    if (mag > maxStep) {
      stepLng *= maxStep / mag;
      stepLat *= maxStep / mag;
    }
    lng += stepLng;
    lat = clampGlobeLat(lat + stepLat);
  }
  return [startLng + wrapDeltaDeg(lng - startLng), lat];
}

export function constrainY(y: number, height: number, world: number) {
  const edge = Math.min(0.5, height / (2 * world));
  return Math.max(edge, Math.min(1 - edge, y));
}

// Rotate a screen displacement back into world axes before changing zoom.
function worldOffset(x: number, y: number, bearing: number, world: number): Point {
  const angle = bearing * DEG;
  const c = Math.cos(angle), s = Math.sin(angle);
  return [(x * c - y * s) / world, (x * s + y * c) / world];
}

// The core clamps at a slightly higher latitude, which shows for poles at high zooms.
function coreMercatorY(lat: number): number {
  const phi = Math.max(-85.051129, Math.min(85.051129, lat)) * DEG;
  return (1 - Math.log(Math.tan(Math.PI / 4 + phi / 2)) / Math.PI) / 2;
}

const finite = ([x, y]: [number, number]): [number, number] | null => Number.isFinite(x) && Number.isFinite(y) ? [x, y] : null;

// Style cameras have no explicit output CRS.
export const noCrs = () => null;

/** Match Warp::turned in output pixels. The symmetric margin cancels when cropped. */
export function projectedCamera(box: CoreBox, math: Pick<ProjectionMath, 'forward' | 'inverse'>): ScreenCamera {
  const { width, height, bearing, pixelRatio, projjson, bbox: [west, south, east, north] } = box;
  const sx = screenScale(width, pixelRatio), sy = screenScale(height, pixelRatio);
  const dx = (east - west) / width, dy = (north - south) / height;
  const cx = width / 2, cy = height / 2;
  function crsToScreen([x, y]: Point) {
    if (!Number.isFinite(x) || !Number.isFinite(y)) return null;
    const [u, v] = rotateScreen((x - west) / dx - cx, (north - y) / dy - cy, -bearing, sx, sy);
    return finite([cx + u, cy + v]);
  }
  function screenToCrs(x: number, y: number) {
    if (!Number.isFinite(x) || !Number.isFinite(y)) return null;
    const [u, v] = rotateScreen(x - cx, y - cy, bearing, sx, sy);
    return finite([west + (cx + u) * dx, north - (cy + v) * dy]);
  }
  return {
    state: box, coordinates: math,
    crsToScreen,
    screenToCrs: ([x, y]) => screenToCrs(x, y),
    project(lng, lat) {
      if (!Number.isFinite(lng) || !(lat >= -90 && lat <= 90)) return null;
      return crsToScreen(math.forward(projjson, lng, lat));
    },
    unproject(x, y) {
      const xy = screenToCrs(x, y);
      return xy && math.inverse(projjson, ...xy);
    },
  };
}

/** Navigation uses the grid of the displayed frame, including in a worker proxy.
 * An application can propose several camera changes before the next frame arrives. */
export interface ProjectedPlane {
  unit(zoom: number): number;
  forward(point: Point): [number, number] | null;
  inverse(x: number, y: number): [number, number] | null;
}

const planes = new WeakMap<object, ProjectedPlane>();

export function rememberPlane(map: { readonly view: ReadonlyView }, camera?: ScreenCamera) {
  if (!camera?.coordinates || !('projjson' in camera.state)) return;
  const { coordinates, state: { projjson, bbox, width } } = camera;
  const zoom = map.view.zoom;
  const unit = (bbox[2] - bbox[0]) / width;
  planes.set(map, {
    unit: level => unit * 2 ** (zoom - level),
    forward: point => finite(coordinates.forward(projjson, ...point)),
    inverse(x, y) {
      const center = coordinates.inverse(projjson, x, y);
      if (!center || Math.abs(center[1]) > 90) return null;
      return finite(center);
    },
  });
}

export function displayedPlane(map: object | undefined) {
  return map && planes.get(map);
}

/** On a projected grid subtract the two screen offsets in CRS units, with north up.
 * An invalid center leaves the last accepted proposal in force. */
export function transformProjectedView(plane: ProjectedPlane, view: ReadonlyView, change: MercatorTransform): View | undefined {
  const { width, height, zoom, pixelRatio, bearing } = coreView(view, false);
  const { from, to = from, bearing: angle = bearing } = change;
  const level = change.zoom === undefined ? zoom : clampZoom(change.zoom);
  const next: View = { ...view, center: [...view.center], zoom: level };
  if (angle !== bearing) next.bearing = angle;
  if (!from && !to) return next;
  const sx = screenScale(width, pixelRatio), sy = screenScale(height, pixelRatio);
  const offset = (point: Point | undefined, degrees: number, z: number) => {
    if (!point) return [0, 0];
    const [u, v] = rotateScreen(point[0] - width / 2, point[1] - height / 2, degrees, sx, sy);
    const unit = plane.unit(z);
    return [u * unit, -v * unit];
  };
  const [x0, y0] = offset(from, bearing, zoom);
  const [x1, y1] = offset(to, angle, level);
  if (x0 === x1 && y0 === y1) return next;
  const origin = plane.forward(view.center);
  if (!origin) return undefined;
  const center = plane.inverse(origin[0] + (x0 - x1), origin[1] + (y0 - y1));
  if (!center) return undefined;
  next.center = center;
  return next;
}

// ScreenCamera::project in crates/core/src/screen.rs, for hosts whose renderer lives in a worker.
export function projectPoint(camera: StyleCameraState, [lng, lat]: Point): [number, number] | null {
  if (!Number.isFinite(lng) || !(lat >= -90 && lat <= 90)) return null;
  const { zoom, bearing, width, height, pixelRatio, weight } = camera;
  const sx = screenScale(width, pixelRatio), sy = screenScale(height, pixelRatio);
  if (weight > 0) {
    const point = globeForward(makeGlobeParams(camera.lng, camera.lat, zoom, height, weight), lng, lat);
    if (!point) return null;
    const [dx, dy] = rotateScreen(point[0], -point[1], -bearing, sx, sy);
    return finite([width / 2 + dx, height / 2 + dy]);
  }
  const world = worldSize(zoom);
  const [cx, cy] = flatCenter(camera, world);
  const [px, py] = weight < 0 ? [(lng + 90) / 180, (90 - lat) / 180] : [(lng + 180) / 360, coreMercatorY(lat)];
  const [x, y] = rotateScreen((px - cx) * world, (py - cy) * world, -bearing, 1, 1);
  return finite([(x + width / 2) * pixelRatio / sx, (y + height / 2) * pixelRatio / sy]);
}

// ScreenCamera::unproject.
export function unprojectPoint(camera: StyleCameraState, [x, y]: Point): [number, number] | null {
  if (!Number.isFinite(x) || !Number.isFinite(y)) return null;
  const { zoom, bearing, width, height, pixelRatio, weight } = camera;
  const sx = screenScale(width, pixelRatio), sy = screenScale(height, pixelRatio);
  if (weight > 0) {
    const [dx, dy] = rotateScreen(x - width / 2, y - height / 2, bearing, sx, sy);
    return globeInverse(makeGlobeParams(camera.lng, camera.lat, zoom, height, weight), dx, -dy);
  }
  const world = worldSize(zoom);
  const [cx, cy] = flatCenter(camera, world);
  const [ox, oy] = worldOffset(x * sx / pixelRatio - width / 2, y * sy / pixelRatio - height / 2, bearing, world);
  const u = cx + ox, v = cy + oy;
  return finite(weight < 0 ? [u * 180 - 90, 90 - v * 180] : [u * 360 - 180, mercatorLat(v)]);
}

function flatCenter({ lng, lat, height, weight }: StyleCameraState, world: number): Point {
  return weight < 0 ? [(lng + 90) / 180, (90 - lat) / 180] : [(lng + 180) / 360, constrainY(mercatorY(lat), height, world)];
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

/**
 * Propose a pan, zoom and/or rotation of a globe or vertical-perspective view (`pitch = 0`).
 * Pass the same starting view and `from` for every sample of a drag. When `from` lies on the
 * sphere, that geographic anchor follows `to` through drags, pinches, cursor zooms, and the
 * zoom 11–12 Mercator transition; drags outside the globe disk fall back to smooth angular
 * rotation. The caller decides whether to submit the result. No renderer is required.
 */
export function transformGlobeView(view: ReadonlyView, change: GlobeTransform): View {
  const { lng, lat, zoom, bearing, width, height, pixelRatio } = coreView(view, false);
  const { from, to = from, zoom: target = zoom, bearing: angle = bearing, projection = 'globe' } = change;
  if (projection !== 'globe' && projection !== 'vertical-perspective') {
    throw new TypeError(`Unsupported globe projection "${String(projection)}"`);
  }
  if (!Number.isFinite(target) || !Number.isFinite(angle)) throw new RangeError('Expected finite zoom and bearing');
  const startZoom = clampZoom(zoom);
  const nextZoom = clampZoom(target);
  const g0 = globeWeight(startZoom, projection);
  const g1 = globeWeight(nextZoom, projection);
  // Pure flat Mercator on both ends: match transformMercatorView exactly.
  if (g0 === 0 && g1 === 0) return transformMercatorView(view, change);

  const sx = screenScale(width, pixelRatio), sy = screenScale(height, pixelRatio);
  const toGlobeXY = (point: Point | undefined, degrees: number): [number, number] => {
    if (point === undefined) return [0, 0];
    const [x, y] = point;
    if (!Number.isFinite(x) || !Number.isFinite(y)) throw new RangeError('Expected a finite CSS point');
    const [rx, ry] = rotateScreen(x - width / 2, y - height / 2, degrees, sx, sy);
    return [rx, -ry];
  };
  const [fx, fy] = toGlobeXY(from, bearing);
  const [tx, ty] = toGlobeXY(to, angle);
  const next: View = { ...view, center: [lng, lat], zoom: nextZoom };
  if (angle !== bearing) next.bearing = angle;
  // Exact no-ops and center-anchored zoom/rotation keep the center unchanged.
  if (fx === tx && fy === ty && ((fx === 0 && fy === 0) || (startZoom === nextZoom && angle === bearing))) {
    return next;
  }

  // Unproject `from` under the starting projection (globe or flat Mercator).
  let anchor: [number, number] | null;
  const startParams = g0 > 0 ? makeGlobeParams(lng, lat, startZoom, height, g0) : undefined;
  if (startParams) {
    anchor = globeInverse(startParams, fx, fy);
  } else {
    const msx = scale(width, pixelRatio), msy = scale(height, pixelRatio);
    const [ox, oy] = from
      ? worldOffset(from[0] * msx - width / 2, from[1] * msy - height / 2, bearing, worldSize(startZoom))
      : [0, 0];
    const startY = constrainY(mercatorY(lat), height, worldSize(startZoom));
    const ay = startY + oy;
    anchor = ay >= 0 && ay <= 1 ? [lng + 360 * ox, mercatorLat(ay)] : null;
  }

  // If `from` starts in outer space outside the globe disk, spin smoothly by screen displacement.
  if (!anchor) {
    const refWorld = worldSize(nextZoom);
    const clampedLat = clampGlobeLat(lat);
    const dx = tx - fx, dy = ty - fy;
    const nextLng = lng - (dx / refWorld) * 360;
    const nextLat = clampGlobeLat(clampedLat - (dy / refWorld) * 360 * Math.cos(clampedLat * DEG));
    next.center = [nextLng, nextLat];
    if (!next.center.every(Number.isFinite)) throw new RangeError('Camera movement exceeds the coordinate range');
    return next;
  }

  // Target is pure flat Mercator (crossing out of globe zoom 11–12 transition): place anchor at `to`.
  if (g1 === 0) {
    const msx = scale(width, pixelRatio), msy = scale(height, pixelRatio);
    const afterWorld = worldSize(nextZoom);
    const [ox, oy] = to
      ? worldOffset(to[0] * msx - width / 2, to[1] * msy - height / 2, angle, afterWorld)
      : [0, 0];
    const endY = constrainY(mercatorY(clampGlobeLat(anchor[1])) - oy, height, afterWorld);
    next.center = [lng + wrapDeltaDeg(anchor[0] - 360 * ox - lng), mercatorLat(endY)];
    if (!next.center.every(Number.isFinite)) throw new RangeError('Camera movement exceeds the coordinate range');
    return next;
  }

  // If dragging past the pure-globe horizon limb, clamp onto the limb and continue rotating smoothly.
  const targetRef = makeGlobeParams(lng, lat, nextZoom, height, g1);
  const maxR = 0.985 * targetRef.diskRadius;
  const distTo = Math.hypot(tx, ty);
  let solveX = tx, solveY = ty;
  let excessX = 0, excessY = 0;
  if (g1 >= 0.9999 && distTo > maxR && maxR > 0) {
    const k = maxR / distTo;
    solveX = tx * k;
    solveY = ty * k;
    excessX = tx - solveX;
    excessY = ty - solveY;
  }

  let [nextLng, nextLat] = solveGlobeCenter(anchor[0], anchor[1], solveX, solveY, lng, lat, nextZoom, height, g1);
  if (excessX !== 0 || excessY !== 0) {
    const afterWorld = worldSize(nextZoom);
    nextLng -= (excessX / afterWorld) * 360;
    nextLat = clampGlobeLat(nextLat - (excessY / afterWorld) * 360 * Math.cos(nextLat * DEG));
  }
  next.center = [nextLng, nextLat];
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
