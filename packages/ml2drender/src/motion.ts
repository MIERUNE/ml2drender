import { mercatorLat, mercatorY, type ReadonlyView, type View } from './api.ts';
import {
  clampGlobeLat, clampZoom, constrainY, globeWeight, transformGlobeView, transformMercatorView, transformProjectedView, worldSize,
  type GlobeProjection, type ProjectedPlane,
} from './camera.ts';

/** Target camera fields. Omitted fields retain their visible starting values. */
export interface MercatorMotionOptions {
  /** Longitude and latitude in degrees. An explicit CRS follows its projected grid. */
  center?: readonly [lng: number, lat: number];
  /** Target zoom, clamped to -2 through 22. */
  zoom?: number;
  /** Target bearing in degrees, reached along the shorter arc. */
  bearing?: number;
  /** Override the duration in milliseconds. Zero jumps to the target. */
  durationMs?: number;
}

/** A proposal for the application to accept, constrain or discard. */
export interface MercatorSample {
  readonly view: View;
  /** The last sample. No further frames are needed for this command. */
  readonly done: boolean;
  /** Recheck after asynchronous work, before committing a delayed proposal. */
  isCurrent(): boolean;
}

/** One animation on the caller's clock. */
export interface MercatorAnimation {
  readonly durationMs: number;
  /** Return undefined after cancellation, replacement, completion or for an older timestamp. */
  sample(nowMs: number): MercatorSample | undefined;
  /** Cancel only this command. Safe to call from a previous effect's cleanup. */
  cancel(): void;
}

/** One owner for interruptible flat Web Mercator animations. */
export interface MercatorMotion {
  /** Ease to a target over 500 ms by default. */
  easeTo(start: ReadonlyView, target: MercatorMotionOptions, nowMs: number): MercatorAnimation;
  /** Fly to a target, varying zoom and duration with distance. */
  flyTo(start: ReadonlyView, target: MercatorMotionOptions, nowMs: number): MercatorAnimation;
  /** Continue a released drag. Velocity is pointer movement in CSS pixels per second, right and down positive. */
  panInertia(start: ReadonlyView, velocity: readonly [vx: number, vy: number], nowMs: number): MercatorAnimation;
  /** Invalidate the current command and any pending samples, e.g. on resize or an external view change. */
  cancel(): void;
}

/** Start each command from the host's accepted view. Starting a new one
 * interrupts the previous one. No timers, renderer or session are required. */
export function createMercatorMotion(): MercatorMotion {
  return createCameraMotion(() => 'mercator');
}

/**
 * Interruptible animations (`easeTo`, `flyTo`, `panInertia`) for globe and vertical-perspective
 * views (`pitch = 0`). Unlike {@link createMercatorMotion}, low-zoom globe centers are not squashed
 * toward the equator and pan inertia glides around the sphere from the viewport center.
 */
export function createGlobeMotion(projection: GlobeProjection = 'globe'): MercatorMotion {
  if (projection !== 'globe' && projection !== 'vertical-perspective') {
    throw new TypeError(`Unsupported globe projection "${String(projection)}"`);
  }
  return createCameraMotion(() => projection);
}

/** Resolve the projection at the start of each command. */
export function createCameraMotion(getProjection: () => 'mercator' | GlobeProjection | ProjectedPlane): MercatorMotion {
  let active: symbol | undefined;
  function begin(startMs: number, durationMs: number, at: (t: number) => View | undefined): MercatorAnimation {
    if (!Number.isFinite(startMs) || !Number.isFinite(durationMs) || durationMs < 0) {
      throw new RangeError('Expected a finite start time and finite non-negative durationMs');
    }
    const id = Symbol();
    active = id;
    let latest = -Infinity;
    let done = false;
    return {
      durationMs,
      sample(nowMs) {
        if (active !== id || done) return undefined;
        if (!Number.isFinite(nowMs)) throw new RangeError('Expected a finite nowMs');
        if (nowMs < latest) return undefined;
        const end = durationMs === 0 || nowMs >= startMs + durationMs;
        const view = at(end ? 1 : Math.max(0, (nowMs - startMs) / durationMs));
        if (!view) {
          active = undefined;
          return undefined;
        }
        latest = nowMs;
        done = end;
        return { view, done, isCurrent: () => active === id && latest === nowMs };
      },
      cancel() { if (active === id) active = undefined; },
    };
  }

  function moveProjected(plane: ProjectedPlane, view: ReadonlyView, target: MercatorMotionOptions, now: number, fly: boolean) {
    const start: View = { ...view, center: [...view.center] };
    const { zoom, bearing = 0, width, height } = start;
    const { zoom: z = zoom, bearing: angle = bearing } = target;
    const center: View['center'] = [...(target.center ?? start.center)];
    if (![...center, z, angle].every(Number.isFinite)) throw new RangeError('Expected finite camera targets');
    const a = plane.forward(start.center), b = plane.forward(center);
    if (!a || !b) throw new RangeError('Center is outside the CRS');
    const endZoom = target.zoom === undefined ? zoom : clampZoom(z);
    const turn = shortest(angle - bearing);
    const dx = b[0] - a[0], dy = b[1] - a[1];
    const distance = Math.hypot(dx, dy) / plane.unit(zoom);
    const arc = fly ? flight(zoom, endZoom, distance, width, height) : undefined;
    return begin(now, target.durationMs ?? arc?.durationMs ?? 500, t => {
      const k = ease(t, false);
      const sample = arc?.at(k);
      const level = sample?.level ?? zoom + k * (endZoom - zoom);
      // Interpolate by scale so a double-click anchor stays still throughout the zoom.
      const fraction = sample?.fraction ?? (endZoom === zoom ? k
        : Math.expm1((zoom - level) * Math.LN2) / Math.expm1((zoom - endZoom) * Math.LN2));
      const point = t === 1 ? center : t === 0 || !distance ? start.center
        : plane.inverse(a[0] + fraction * dx, a[1] + fraction * dy);
      if (!point) return undefined;
      const next: View = { ...start, center: [...point], zoom: t === 1 ? endZoom : level };
      if (turn) next.bearing = bearing + turn * k;
      return next;
    });
  }

  function move(view: ReadonlyView, target: MercatorMotionOptions, now: number, fly: boolean) {
    const proj = getProjection();
    if (typeof proj === 'object') return moveProjected(proj, view, target, now, fly);
    const start = proj === 'mercator' ? transformMercatorView(view, {}) : transformGlobeView(view, { projection: proj });
    const { center: [lng, lat], zoom, bearing = 0, width, height } = start;
    const constrain = (rawLat: number, z: number) => {
      if (proj !== 'mercator' && globeWeight(z, proj) > 0) return clampGlobeLat(rawLat);
      const rawY = mercatorY(rawLat);
      const y = constrainY(rawY, height, worldSize(z));
      return y === rawY ? rawLat : mercatorLat(y);
    };
    const visibleLat = constrain(lat, zoom);
    const { center: [endLng, endLat] = [lng, visibleLat], zoom: z = zoom, bearing: angle = bearing } = target;
    if (![endLng, endLat, z, angle].every(Number.isFinite)) throw new RangeError('Expected finite camera targets');
    const endZoom = clampZoom(z);
    const delta = shortest(endLng - lng), turn = shortest(angle - bearing);
    const finalLng = delta === endLng - lng ? endLng : lng + delta;
    const finalLat = constrain(endLat, endZoom);
    const y = mercatorY(visibleLat);
    const endY = mercatorY(finalLat);
    const distance = Math.hypot(delta / 360, endY - y) * worldSize(zoom);
    const arc = fly ? flight(zoom, endZoom, distance, width, height) : undefined;
    const speed = 2 ** Math.max(-1, Math.min(1, endZoom - zoom));
    const latDelta = finalLat - visibleLat;
    return begin(now, target.durationMs ?? arc?.durationMs ?? 500, t => {
      if (t === 0) return { ...start, center: [lng, lat] };
      // Preserve exact endpoints so a final declaration compares equal.
      if (t === 1) {
        const result: View = { ...start, center: [finalLng, finalLat], zoom: endZoom };
        if (turn) result.bearing = turn === angle - bearing ? angle : bearing + turn;
        return result;
      }
      const k = ease(t, false);
      const { fraction, level } = arc?.at(k) ??
        { fraction: k * speed ** (1 - k), level: zoom + k * (endZoom - zoom) };
      let latitude: number;
      if (proj !== 'mercator' && globeWeight(level, proj) > 0) {
        latitude = clampGlobeLat(visibleLat + latDelta * fraction);
      } else {
        const nextY = constrainY(y + (endY - y) * fraction, height, worldSize(level));
        latitude = nextY === y ? visibleLat : mercatorLat(nextY);
      }
      const result: View = { ...start, center: [lng + delta * fraction, latitude], zoom: level };
      if (turn) result.bearing = bearing + k * turn;
      return result;
    });
  }

  return {
    easeTo: (view, target, now) => move(view, target, now, false),
    flyTo: (view, target, now) => move(view, target, now, true),
    panInertia(view, [vx, vy], now) {
      const proj = getProjection();
      const start = typeof proj === 'object' ? { ...view, center: [...view.center] as [number, number] }
        : proj === 'mercator' ? transformMercatorView(view, {}) : transformGlobeView(view, { projection: proj });
      const velocity = Math.hypot(vx, vy);
      if (!Number.isFinite(velocity)) throw new RangeError('Expected a finite pan velocity');
      // GL JS drag pan defaults. A constant deceleration determines the
      // stopping time and distance, then the pointer eases over that distance.
      const speed = Math.min(velocity * 0.3, 1400);
      const seconds = speed / (2500 * 0.3);
      const distance = speed * seconds / 2;
      const cx = start.width / 2, cy = start.height / 2;
      return begin(now, seconds * 1000, t => {
        const s = velocity ? distance * ease(t, true) / velocity : 0;
        const pan = { from: [cx, cy], to: [cx + vx * s, cy + vy * s] } as const;
        if (typeof proj === 'object') return transformProjectedView(proj, start, pan);
        return proj === 'mercator'
          ? transformMercatorView(start, { from: [0, 0], to: [vx * s, vy * s] })
          : transformGlobeView(start, { ...pan, projection: proj });
      });
    },
    cancel() { active = undefined; },
  };
}

function shortest(degrees: number) {
  if (!Number.isFinite(degrees)) throw new RangeError('Camera movement exceeds the coordinate range');
  const d = degrees % 360;
  return d > 180 ? d - 360 : d < -180 ? d + 360 : d;
}

// Invert the x coordinate of the CSS cubic Bézier. Camera moves use
// "ease", released pans use (0, 0, 0.3, 1).
function ease(t: number, pan: boolean) {
  if (t <= 0 || t >= 1) return t;
  const x1 = pan ? 0 : 0.25, x2 = pan ? 0.3 : 0.25;
  const a = 1 + 3 * (x1 - x2), b = 3 * (x2 - 2 * x1), c = 3 * x1;
  let u = t, low = 0, high = 1;
  for (let i = 0; i < 24; i++) {
    const error = ((a * u + b) * u + c) * u - t;
    if (Math.abs(error) < 1e-6) break;
    if (error < 0) low = u;
    else high = u;
    const next = u - error / ((3 * a * u + 2 * b) * u + c);
    u = next > low && next < high ? next : (low + high) / 2;
  }
  return u * u * (3 - 2 * u) + (pan ? 0 : 0.3 * u * (1 - u) ** 2);
}

// Van Wijk & Nuij's smooth zoom and pan, with distances in initial
// screen spans. asinh and the sinh difference identity avoid subtracting
// nearly equal quantities on long flights or almost stationary zooms.
function flight(start: number, end: number, pixels: number, width: number, height: number) {
  const span = Math.max(width, height);
  const distance = pixels / span;
  const minZoom = Math.min(start, end, clampZoom(Math.log2(height / 512)));
  const rho = Math.min(1.42, Math.sqrt(2 * 2 ** (start - minZoom) / distance));
  const rate = 1.2; // GL JS default speed, in curve units per second.
  if (pixels < 2e-6) {
    if (start === end) return undefined;
    return {
      durationMs: 1000 * Math.LN2 * Math.abs(end - start) / (rho * rate),
      at: (k: number) => ({ fraction: k, level: start + k * (end - start) }),
    };
  }
  const d = rho * rho * distance;
  const w = 2 ** (start - end);
  const r0 = -Math.asinh((w * w - 1 + d * d) / (2 * d));
  const r1 = -Math.asinh((w * w - 1 - d * d) / (2 * d * w));
  return {
    durationMs: 1000 * (r1 - r0) / (rho * rate),
    at(k: number) {
      const s = k * (r1 - r0);
      const scale = Math.cosh(r0 + s);
      const level = clampZoom(start + Math.log2(scale / Math.cosh(r0)));
      return { fraction: Math.sinh(s) / (d * scale), level };
    },
  };
}
