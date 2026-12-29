import proj4 from 'proj4';

/** proj4js's datum type that skips datum shifts. */
const PJD_NODATUM = 5;

/** What GL JS's `addProjection` takes: `forward([lng, lat])` is `[x, y]` in CRS units, `inverse` the reverse. */
export interface Converter {
  forward(position: number[]): number[];
  inverse(position: number[]): number[];
}

/**
 * proj4js's converter for a PROJJSON CRS, for GL JS on the main thread and in its workers. ml2drender draws with
 * its own formulas; on the presets the two agree to micrometres, except where proj4js's formulas differ from PROJ's
 * (Robinson by ~1.6 m, EPSG:2056's Hotine by ~7 cm). It lacks some world maps: see `spherical`.
 * Positions without an answer are NaN (proj4js throws for some).
 * Like ml2drender, it reads a bound or compound CRS as its horizontal CRS and shifts no datum.
 */
export function converter(projjson: any): Converter {
  let crs = projjson;
  while (crs?.type === 'BoundCRS' || crs?.type === 'CompoundCRS') crs = crs.type === 'BoundCRS' ? crs.source_crs : crs.components?.[0];
  const own = spherical(crs);
  if (own) return own;
  const proj = proj4.Proj(projString(crs) ?? crs);
  // proj4js knows some datums (Amersfoort, CH1903…) and would shift them ~100 m from WGS84; ml2drender does not.
  proj.datum = { ...proj.datum, datum_type: PJD_NODATUM };
  const { forward, inverse } = proj4(proj4.WGS84, proj);
  const safe = (convert: (position: number[]) => number[]) => (position: number[]) => {
    try {
      return convert(position);
    } catch {
      return [NaN, NaN];
    }
  };
  return { forward: safe(forward), inverse: safe(inverse) };
}

const RAD = Math.PI / 180;

/** The radius of the sphere with the area of a PROJJSON ellipsoid. */
function authalicRadius({ radius, semi_major_axis: a = radius, semi_minor_axis: b, inverse_flattening: rf }: any): number {
  const f = rf ? 1 / rf : b ? 1 - b / a : 0;
  const e = Math.sqrt(f * (2 - f));
  return e ? a * Math.sqrt((1 + (1 - e * e) / e * Math.atanh(e)) / 2) : a;
}

type Unit = (a: number, b: number) => [number, number];
const NOWHERE: [number, number] = [NaN, NaN];

/** `unit` back to longitude and latitude, by Newton's method with the slopes from small steps. */
const solve = (unit: Unit): Unit => (x, y) => {
  let [l, p] = [x, Math.min(Math.max(y, -1.5), 1.5)];
  for (let i = 0; i < 40; i++) {
    const [u, v] = unit(l, p);
    const h = 1e-6;
    const [ul, vl] = unit(l + h, p).map((w, k) => (w - unit(l - h, p)[k]) / (2 * h));
    const [up, vp] = unit(l, p + h).map((w, k) => (w - unit(l, p - h)[k]) / (2 * h));
    const det = ul * vp - up * vl;
    const [dl, dp] = [((x - u) * vp - (y - v) * up) / det, ((y - v) * ul - (x - u) * vl) / det];
    l += dl;
    p = Math.min(Math.max(p + dp, -Math.PI / 2), Math.PI / 2);
    if (Math.abs(dl) + Math.abs(dp) < 1e-13) break;
  }
  const [u, v] = unit(l, p);
  return Math.hypot(u - x, v - y) < 1e-9 ? [l, p] : NOWHERE;
};

/** A hemisphere of an equal-area azimuthal map, drawn twice as wide with all longitudes in it. */
const hammer: [Unit, Unit] = [
  (l, p) => {
    const k = Math.sqrt(2 / (1 + Math.cos(p) * Math.cos(l / 2)));
    return [2 * k * Math.cos(p) * Math.sin(l / 2), k * Math.sin(p)];
  },
  (x, y) => {
    const r = Math.hypot(x / 2, y);
    const d = 2 * Math.asin(r / 2);
    if (!(d <= Math.PI / 2 + 1e-9)) return NOWHERE;
    const k = r ? Math.sin(d) / r : 1;
    // Rounding puts the outline on either side.
    return [2 * Math.atan2(x / 2 * k, Math.max(Math.cos(d), 0)), Math.asin(Math.min(Math.max(y * k, -1), 1))];
  },
];

const ECKERT = 2 / Math.sqrt(Math.PI * (4 + Math.PI));
/** The area between the equator and an auxiliary latitude. */
const eckertArea = (t: number) => t + Math.sin(t) * (Math.cos(t) + 2);
const eckert4: [Unit, Unit] = [
  (l, p) => {
    let t = p;
    // The slope is 0 at a pole.
    for (let i = 0; i < 30 && Math.abs(p) < Math.PI / 2; i++) {
      const step = (eckertArea(t) - eckertArea(Math.PI / 2) * Math.sin(p)) / (2 * Math.cos(t) * (1 + Math.cos(t)));
      t -= step;
      if (Math.abs(step) < 1e-14) break;
    }
    return [ECKERT * l * (1 + Math.cos(t)), ECKERT * Math.PI * Math.sin(t)];
  },
  (x, y) => {
    // NaN past the poles.
    const t = Math.asin(y / (ECKERT * Math.PI));
    return [x / (ECKERT * (1 + Math.cos(t))), Math.asin(Math.min(Math.max(eckertArea(t) / eckertArea(Math.PI / 2), -1), 1))];
  },
];

/** The plane that touches the sphere at `lat0`, seen from its center or from `height` (in radii) above that point. */
function perspective(lat0: number, height?: number): [Unit, Unit] {
  const [sin0, cos0] = [Math.sin(lat0), Math.cos(lat0)];
  return [
    (l, p) => {
      // 1 at the center, 0 a quarter of the way around.
      const up = sin0 * Math.sin(p) + cos0 * Math.cos(p) * Math.cos(l);
      // Behind the horizon. The gnomonic one is infinitely far away.
      if (height === undefined ? up < 1e-9 : up < 1 / (1 + height)) return NOWHERE;
      const k = height === undefined ? 1 / up : height / (height + 1 - up);
      return [k * Math.cos(p) * Math.sin(l), k * (cos0 * Math.sin(p) - sin0 * Math.cos(p) * Math.cos(l))];
    },
    (x, y) => {
      const r = Math.hypot(x, y);
      if (!r) return [0, lat0];
      const d = height === undefined ? Math.atan(r) : 2 * Math.atan(r / (1 + Math.sqrt(1 - (1 + 2 / height) * r * r)));
      const [east, north] = [x / r * Math.sin(d), y / r * Math.sin(d)];
      const along = cos0 * Math.cos(d) - sin0 * north;
      return [Math.atan2(east, along), Math.atan2(sin0 * Math.cos(d) + cos0 * north, Math.hypot(east, along))];
    },
  ];
}

/**
 * Maps of a sphere that proj4js lacks, whose sphere it takes differently or where it does not tell what is behind the
 * horizon, with PROJ's formulas like ml2drender's.
 * ponytail: plain metres and degrees, no false origin.
 */
function spherical(projjson: any): Converter | undefined {
  const method: string = projjson.conversion?.method?.name ?? '';
  const value = (name: string) => projjson.conversion?.parameters?.find((p: any) => p.name === name)?.value ?? 0;
  const ellipsoid = (projjson.base_crs?.datum ?? projjson.base_crs?.datum_ensemble)?.ellipsoid;
  const a: number = ellipsoid?.radius ?? ellipsoid?.semi_major_axis;
  let lng0: number = value('Longitude of natural origin');
  // Longitude and latitude in radians to the plane of a unit sphere, and back.
  let radius = a;
  let unit: Unit;
  let back: Unit | undefined;
  switch (method) {
    case 'Natural Earth':
      unit = (l, p) => {
        const q = p * p;
        return [
          l * (0.8707 + q * (-0.131979 + q * (-0.013791 + q ** 3 * (0.003971 - 0.001529 * q)))),
          p * (1.007226 + q * (0.015085 + q * q * (-0.044475 + 0.028874 * q - 0.005916 * q * q))),
        ];
      };
      break;
    case 'Winkel Tripel': {
      const cos1 = Math.cos(value('Latitude of 1st standard parallel') * RAD);
      unit = (l, p) => {
        const d = Math.acos(Math.cos(p) * Math.cos(l / 2));
        const k = d ? d / Math.sin(d) : 1;
        return [k * Math.cos(p) * Math.sin(l / 2) + l * cos1 / 2, (k * Math.sin(p) + p) / 2];
      };
      break;
    }
    case 'Miller Cylindrical': {
      radius = authalicRadius(ellipsoid);
      unit = (l, p) => [l, 1.25 * Math.log(Math.tan(Math.PI / 4 + 0.4 * p))];
      break;
    }
    case 'Hammer':
      [unit, back] = hammer;
      break;
    case 'Eckert IV':
      [unit, back] = eckert4;
      break;
    case 'Gnomonic':
      // On an ellipsoid ml2drender follows geodesics.
      if (!ellipsoid.radius) return undefined;
      [unit, back] = perspective(value('Latitude of natural origin') * RAD);
      break;
    case 'Vertical Perspective':
      lng0 = value('Longitude of topocentric origin');
      [unit, back] = perspective(value('Latitude of topocentric origin') * RAD, value('Viewpoint height') / a);
      break;
    default:
      return undefined;
  }
  back ??= solve(unit);
  return {
    forward([lng, lat]) {
      const l = ((lng - lng0 + 180) % 360 + 360) % 360 - 180;
      // Keep the east edge apart from the west one.
      return unit((l === -180 && lng > lng0 ? 180 : l) * RAD, lat * RAD).map(v => v * radius);
    },
    inverse([x, y]) {
      const [l, p] = back(x / radius, y / radius);
      if (!(Math.abs(l) <= Math.PI + 1e-9)) return [NaN, NaN];
      return [((l / RAD + lng0 + 180) % 360 + 360) % 360 - 180, p / RAD];
    },
  };
}

/**
 * The PROJ string of methods that proj4js does not read from PROJJSON.
 * ponytail: plain degrees, no false origin.
 */
function projString(projjson: any): string | undefined {
  const method: string = projjson.conversion?.method?.name ?? '';
  const value = (name: string) => projjson.conversion.parameters?.find((p: any) => p.name === name)?.value ?? 0;
  const sweep = /^Geostationary Satellite \(Sweep ([XY])\)$/.exec(method)?.[1];
  const projection = sweep ? `geos +sweep=${sweep.toLowerCase()} +h=${value('Satellite Height')}`
    : method === 'Lambert Cylindrical Equal Area' ? `cea +lat_ts=${value('Latitude of 1st standard parallel')}`
    : method === 'Equidistant Cylindrical (Spherical)' ? `eqc +lat_ts=${value('Latitude of 1st standard parallel')}`
    : method === 'Lambert Azimuthal Equal Area (Spherical)' ? `laea +lat_0=${value('Latitude of natural origin')}`
    : method === 'Orthographic' ? `ortho +lat_0=${value('Latitude of natural origin')}`
    : undefined;
  if (!projection) return undefined;
  const { ellipsoid } = projjson.base_crs.datum ?? projjson.base_crs.datum_ensemble;
  const { radius, semi_major_axis: a = radius, semi_minor_axis: b = a, inverse_flattening: rf } =
    projection.startsWith('laea') ? { radius: authalicRadius(ellipsoid) } as any : ellipsoid;
  return `+proj=${projection} +lon_0=${value('Longitude of natural origin')} +a=${a} ${rf ? `+rf=${rf}` : `+b=${b}`} +x_0=0 +y_0=0 +to_meter=${projjson.coordinate_system?.axis?.[0]?.unit?.conversion_factor ?? 1}`;
}
