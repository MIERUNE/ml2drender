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

/**
 * World maps that proj4js lacks, or whose sphere it takes differently, with PROJ's formulas like ml2drender's.
 * ponytail: plain metres and degrees, no false origin.
 */
function spherical(projjson: any): Converter | undefined {
  const method: string = projjson.conversion?.method?.name ?? '';
  if (!['Natural Earth', 'Winkel Tripel', 'Miller Cylindrical'].includes(method)) return undefined;
  const value = (name: string) => projjson.conversion.parameters?.find((p: any) => p.name === name)?.value ?? 0;
  const ellipsoid = (projjson.base_crs.datum ?? projjson.base_crs.datum_ensemble).ellipsoid;
  const a: number = ellipsoid.radius ?? ellipsoid.semi_major_axis;
  const lng0: number = value('Longitude of natural origin');
  // Longitude and latitude in radians to the plane of a unit sphere.
  let radius = a;
  let unit: (l: number, p: number) => [number, number];
  if (method === 'Natural Earth') {
    unit = (l, p) => {
      const q = p * p;
      return [
        l * (0.8707 + q * (-0.131979 + q * (-0.013791 + q ** 3 * (0.003971 - 0.001529 * q)))),
        p * (1.007226 + q * (0.015085 + q * q * (-0.044475 + 0.028874 * q - 0.005916 * q * q))),
      ];
    };
  } else if (method === 'Winkel Tripel') {
    const cos1 = Math.cos(value('Latitude of 1st standard parallel') * RAD);
    unit = (l, p) => {
      const d = Math.acos(Math.cos(p) * Math.cos(l / 2));
      const k = d ? d / Math.sin(d) : 1;
      return [k * Math.cos(p) * Math.sin(l / 2) + l * cos1 / 2, (k * Math.sin(p) + p) / 2];
    };
  } else {
    // The sphere with the area of the ellipsoid.
    const f = ellipsoid.inverse_flattening ? 1 / ellipsoid.inverse_flattening : 0;
    const e = Math.sqrt(f * (2 - f));
    if (e) radius = a * Math.sqrt((1 + (1 - e * e) / e * Math.atanh(e)) / 2);
    unit = (l, p) => [l, 1.25 * Math.log(Math.tan(Math.PI / 4 + 0.4 * p))];
  }
  return {
    forward([lng, lat]) {
      const l = ((lng - lng0 + 180) % 360 + 360) % 360 - 180;
      // Keep the east edge apart from the west one.
      return unit((l === -180 && lng > lng0 ? 180 : l) * RAD, lat * RAD).map(v => v * radius);
    },
    inverse([x, y]) {
      const [tx, ty] = [x / radius, y / radius];
      // Newton's method, with the slopes from small steps.
      let [l, p] = [tx, Math.min(Math.max(ty, -1.5), 1.5)];
      for (let i = 0; i < 40; i++) {
        const [u, v] = unit(l, p);
        const h = 1e-6;
        const [ul, vl] = unit(l + h, p).map((w, k) => (w - unit(l - h, p)[k]) / (2 * h));
        const [up, vp] = unit(l, p + h).map((w, k) => (w - unit(l, p - h)[k]) / (2 * h));
        const det = ul * vp - up * vl;
        const [dl, dp] = [((tx - u) * vp - (ty - v) * up) / det, ((ty - v) * ul - (tx - u) * vl) / det];
        l += dl;
        p = Math.min(Math.max(p + dp, -Math.PI / 2), Math.PI / 2);
        if (Math.abs(dl) + Math.abs(dp) < 1e-13) break;
      }
      const [u, v] = unit(l, p);
      if (!(Math.hypot(u - tx, v - ty) < 1e-9 && Math.abs(l) <= Math.PI + 1e-9)) return [NaN, NaN];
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
    : method === 'Orthographic' ? `ortho +lat_0=${value('Latitude of natural origin')}`
    : undefined;
  if (!projection) return undefined;
  const { radius, semi_major_axis: a = radius, semi_minor_axis: b = a, inverse_flattening: rf } = (projjson.base_crs.datum ?? projjson.base_crs.datum_ensemble).ellipsoid;
  return `+proj=${projection} +lon_0=${value('Longitude of natural origin')} +a=${a} ${rf ? `+rf=${rf}` : `+b=${b}`} +x_0=0 +y_0=0 +to_meter=${projjson.coordinate_system?.axis?.[0]?.unit?.conversion_factor ?? 1}`;
}
