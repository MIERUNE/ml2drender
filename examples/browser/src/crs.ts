import { importScriptInWorkers } from 'maplibre-gl';
import projectionHandlerUrl from './gl-projection-handler.ts?worker&url';
import type { Marks } from './guide.ts';
import type { Crs } from './projections.ts';
import presetList from './projjson-presets.json';

export interface Camera extends Turn { zoom: number; lat: number; lng: number }
/** How the camera is turned, in degrees. Only Web Mercator and the globe can be. */
export interface Turn { bearing?: number; pitch?: number; roll?: number }
interface Box { west_longitude: number; south_latitude: number; east_longitude: number; north_latitude: number }
/** A projection with its parameters set for a region. */
export interface CrsPreset {
  key: string;
  /** What the parameters are for. */
  name: string;
  /** The parameters, such as the central meridian. */
  detail: string;
  projjson: object;
}
export interface Projection {
  name: string;
  /** What it keeps true. */
  property: string;
  group: string;
  presets: CrsPreset[];
}

/** By group, with the name of each parameter set by its key. The first one is the default. */
const catalog: Record<string, [name: string, property: string, sets: Record<string, string>][]> = {
  'Cylindrical': [
    ['Mercator', 'Conformal', { '': 'Web Mercator', 'EPSG:3395': 'World Mercator', 'EPSG:3832': 'Pacific (PDC)' }],
    ['Equirectangular', 'Equidistant', { 'EPSG:4326': 'World' }],
    ['Miller', 'Compromise', { 'ESRI:54003': 'World' }],
    ['Cylindrical Equal Area', 'Equal-area', { 'gall-peters': 'Gall\u2013Peters', 'EPSG:6933': 'EASE-Grid 2.0', 'ESRI:54034': 'Lambert' }],
    ['Transverse Mercator', 'Conformal', { 'EPSG:6677': 'Japan Plane Rect. IX', 'EPSG:32654': 'UTM 54N', 'EPSG:25832': 'Europe, UTM 32N', 'EPSG:27700': 'British National Grid', 'EPSG:2193': 'New Zealand' }],
    ['Oblique Mercator', 'Conformal', { 'EPSG:2056': 'Switzerland LV95', 'EPSG:3375': 'Peninsular Malaysia' }],
  ],
  'World maps': [
    ['Equal Earth', 'Equal-area', { 'EPSG:8857': 'Greenwich', 'EPSG:8859': 'Asia-Pacific', 'EPSG:8858': 'Americas' }],
    ['Winkel Tripel', 'Compromise', { 'ESRI:54042': 'World' }],
    ['Natural Earth', 'Compromise', { 'ESRI:54077': 'World' }],
    ['Eckert IV', 'Equal-area', { 'ESRI:54012': 'World' }],
    ['Hammer', 'Equal-area', { hammer: 'World' }],
    ['Mollweide', 'Equal-area', { 'ESRI:54009': 'World' }],
    ['Robinson', 'Compromise', { 'ESRI:54030': 'World' }],
    ['Sinusoidal', 'Equal-area', { 'ESRI:54008': 'World', modis: 'MODIS' }],
  ],
  'Azimuthal': [
    ['Stereographic', 'Conformal', { 'EPSG:3995': 'Arctic', 'EPSG:3413': 'Arctic, NSIDC', 'EPSG:3031': 'Antarctic', 'EPSG:32661': 'UPS North', 'EPSG:5042': 'UPS South', 'EPSG:28992': 'Netherlands RD New' }],
    ['Lambert Azimuthal', 'Equal-area', { 'EPSG:3035': 'Europe', 'EPSG:9311': 'US National Atlas', 'EPSG:6931': 'Arctic, EASE-Grid 2.0', 'EPSG:6932': 'Antarctic, EASE-Grid 2.0' }],
    ['Azimuthal Equidistant', 'Equidistant', { 'ESRI:102016': 'North Pole', 'ESRI:54032': 'World' }],
    ['Gnomonic', 'Straight great circles', { 'gnomonic-pacific': 'North Pacific', 'gnomonic-atlantic': 'North Atlantic', 'gnomonic-arctic': 'Arctic' }],
    ['Vertical Perspective', 'Perspective', { 'perspective-japan': 'Japan', 'perspective-europe': 'Europe' }],
    ['Orthographic', 'Perspective', { 'ortho-asia': 'Asia-Pacific', 'ortho-europe': 'Europe and Africa', 'ortho-americas': 'Americas' }],
    ['Geostationary', 'Perspective', { himawari: 'Himawari', 'goes-west': 'GOES-West', 'goes-east': 'GOES-East', meteosat: 'Meteosat', 'meteosat-iodc': 'Meteosat, Indian Ocean' }],
  ],
  'Conic': [
    ['Lambert Conformal Conic', 'Conformal', { 'EPSG:3034': 'Europe', 'lcc-japan': 'Japan', 'EPSG:2154': 'France, Lambert-93', 'EPSG:2263': 'New York, Long Island', 'EPSG:3978': 'Canada', 'ESRI:102009': 'North America', 'EPSG:7755': 'India', 'ESRI:102012': 'Asia' }],
    ['Albers', 'Equal-area', { 'EPSG:5070': 'Conterminous US', 'EPSG:3338': 'Alaska', 'EPSG:9473': 'Australia', 'ESRI:102008': 'North America', 'ESRI:102033': 'South America', 'ESRI:102022': 'Africa', 'ESRI:102025': 'Northern Asia', 'ESRI:102028': 'Southern Asia' }],
    ['Equidistant Conic', 'Equidistant', { 'ESRI:102031': 'Europe' }],
    ['Krovak', 'Conformal', { 'EPSG:5514': 'Czechia and Slovakia' }],
    ['Polyconic', 'Compromise', { 'EPSG:5880': 'Brazil' }],
  ],
};

/** The parameters that shape a projection: its center and standard parallels. */
function parameters(conversion: any): string[] {
  const value = (pattern: RegExp) => conversion?.parameters.find(({ name }: { name: string }) => pattern.test(name))?.value as number | undefined;
  const degrees = (v: number, positive: string, negative: string) => `${Math.abs(+v.toFixed(1))}°${v > 0 ? positive : v < 0 ? negative : ''}`;
  const parallels = [value(/1st standard parallel/), value(/2nd standard parallel/)].filter(v => v !== undefined);
  const lat = value(/^Latitude of (natural origin|topocentric origin|standard parallel|projection centre)/);
  const lng = value(/^Longitude of/);
  return [
    ...(parallels.length ? [parallels.map(v => degrees(v, 'N', 'S')).join('–')] : lat ? [degrees(lat, 'N', 'S')] : []),
    ...(lng === undefined ? [] : [degrees(lng, 'E', 'W')]),
  ];
}

// Those without a key have a label that ends with the code. EPSG:7415 adds a height to EPSG:28992 and looks the same, so it is not listed.
const definitions = new Map((presetList as { key?: string; label: string; projjson: object }[]).map(({ key, label, projjson }) => [key ?? /\((\w+:\d+)\)$/.exec(label)![1], projjson as { conversion?: object }]));

export const projections: Projection[] = Object.entries(catalog).flatMap(([group, entries]) =>
  entries.map(([name, property, sets]) => ({
    name, property, group,
    presets: Object.entries(sets).map(([key, set]): CrsPreset => {
      // The map draws Web Mercator itself.
      const projjson = key ? definitions.get(key)! : {};
      return { key, name: set, detail: key ? parameters((projjson as { conversion?: object }).conversion).join(' · ') : '', projjson };
    }),
  })));
/** The key of Web Mercator, which needs no CRS, is empty. */
export const crsPresets: CrsPreset[] = projections.flatMap(projection => projection.presets);
export const projectionOf = (key: string) => projections.find(projection => projection.presets.some(preset => preset.key === key))!;

export interface Center { lat: number; lng: number }
const LAT = /^Latitude of (natural origin|topocentric origin|false origin|projection centre)$/;
const LNG = /^Longitude of (natural origin|topocentric origin|false origin|projection centre|origin)$/;
const PARALLEL = /^Latitude of (1st|2nd) standard parallel$/;
const conversionOf = (key: string) => (definitions.get(key) as any)?.conversion;
const methodOf = (key: string): string => conversionOf(key)?.method.name ?? '';
const isConic = (key: string) => /^(Lambert Conic Conformal \(2SP\)|Albers Equal Area|Equidistant Conic)$/.test(methodOf(key));

const isPolar = (key: string) => methodOf(key).startsWith('Polar Stereographic');
const isGeographic = (key: string) => (definitions.get(key) as any)?.type === 'GeographicCRS';

/**
 * The parameters that can follow a drag: the center, or only the meridian in the middle where another latitude would
 * just slide the same map. Mercator has neither: around another meridian it is the same map, moved. Nor has Krovak,
 * which is made for one country and folds over itself further out.
 */
export function adjustable(key: string): 'center' | 'meridian' | undefined {
  if (!key || /^(Mercator|Krovak)/.test(methodOf(key))) return undefined;
  if (isConic(key) || /Stereographic|^(Orthographic|Gnomonic|Vertical Perspective|Azimuthal Equidistant|Lambert Azimuthal Equal Area( \(Spherical\))?|Hotine Oblique Mercator \(variant B\))$/.test(methodOf(key))) return 'center';
  return 'meridian';
}

/** Whether the projection is made around one point, and not along lines like a cone or a cylinder. */
export const turnsAround = (key: string) => adjustable(key) === 'center' && !isConic(key);

const valuesOf = (key: string, name: RegExp): number[] =>
  conversionOf(key).parameters.filter((p: any) => name.test(p.name)).map((p: any) => p.value);

/** 1 for a polar projection of the north, -1 of the south. */
const poleOf = (key: string) => Math.sign((valuesOf(key, LAT)[0] ?? valuesOf(key, /^Latitude of standard parallel$/)[0]));

/** The center in the parameters of a preset. For a conic projection its latitude is halfway between the standard parallels. */
export function centerOf(key: string): Center {
  if (isGeographic(key)) return { lat: 0, lng: 0 };
  const parallels = valuesOf(key, PARALLEL);
  const lat = adjustable(key) !== 'center' ? 0 : isConic(key) ? (parallels[0] + parallels[1]) / 2 : isPolar(key) ? 90 * poleOf(key) : valuesOf(key, LAT)[0] ?? 0;
  return { lat, lng: valuesOf(key, LNG)[0] ?? 0 };
}

/** How far north or south the center can go. The standard parallels stay off the poles. */
export function maxLatitude(key: string): number {
  if (/Hotine/.test(methodOf(key))) return 80;
  if (!isConic(key)) return 90;
  const [a, b] = valuesOf(key, PARALLEL);
  return 85 - Math.abs(a - b) / 2;
}

/** Longitude and latitude as a projection, which has a central meridian. One unit is a degree. */
const plateCarree = (geographic: any) => ({
  type: 'ProjectedCRS', name: 'Equirectangular',
  base_crs: { type: 'GeographicCRS', name: 'Sphere', datum: { type: 'GeodeticReferenceFrame', name: 'Sphere', ellipsoid: { name: 'Sphere', radius: 6378137 } }, coordinate_system: geographic.coordinate_system },
  conversion: {
    name: 'Equirectangular', method: { name: 'Equidistant Cylindrical (Spherical)', id: { authority: 'EPSG', code: 1029 } },
    parameters: [
      { name: 'Latitude of 1st standard parallel', value: 0, unit: 'degree', id: { authority: 'EPSG', code: 8823 } },
      { name: 'Longitude of natural origin', value: 0, unit: 'degree', id: { authority: 'EPSG', code: 8802 } },
      { name: 'False easting', value: 0, unit: 'metre', id: { authority: 'EPSG', code: 8806 } },
      { name: 'False northing', value: 0, unit: 'metre', id: { authority: 'EPSG', code: 8807 } },
    ],
  },
  coordinate_system: {
    subtype: 'Cartesian',
    axis: [['Easting', 'E', 'east'], ['Northing', 'N', 'north']].map(([name, abbreviation, direction]) =>
      ({ name, abbreviation, direction, unit: { type: 'LinearUnit', name: 'degree of the equator', conversion_factor: Math.PI * 6378137 / 180 } })),
  },
});

/** A polar stereographic projection as the oblique one, whose center can leave the pole. */
function obliqueStereographic(key: string, definition: any) {
  const [parallel] = valuesOf(key, /^Latitude of standard parallel$/);
  // The scale at the pole that makes the standard parallel true, on a sphere.
  const scale = valuesOf(key, /^Scale factor/)[0] ?? (1 + Math.sin(Math.abs(parallel) * Math.PI / 180)) / 2;
  const [x, y] = [/^(False easting|Easting at false origin)$/, /^(False northing|Northing at false origin)$/].map(name => valuesOf(key, name)[0] ?? 0);
  return {
    ...definition,
    conversion: {
      name: 'Oblique stereographic', method: { name: 'Oblique Stereographic', id: { authority: 'EPSG', code: 9809 } },
      parameters: [
        { name: 'Latitude of natural origin', value: 0, unit: 'degree', id: { authority: 'EPSG', code: 8801 } },
        { name: 'Longitude of natural origin', value: 0, unit: 'degree', id: { authority: 'EPSG', code: 8802 } },
        { name: 'Scale factor at natural origin', value: scale, unit: 'unity', id: { authority: 'EPSG', code: 8805 } },
        { name: 'False easting', value: x, unit: 'metre', id: { authority: 'EPSG', code: 8806 } },
        { name: 'False northing', value: y, unit: 'metre', id: { authority: 'EPSG', code: 8807 } },
      ],
    },
  };
}

/** Whether `marksOf` covers the preset. */
export const hasMarks = (key: string) => !!key && !methodOf(key).startsWith('Krovak');

/** What the parameters of the preset `key` refer to. `definition` is that preset, or it around another `center`. */
export function marksOf(key: string, definition: any, center: Center): Marks {
  const method = methodOf(key);
  const value = (name: RegExp): number => definition.conversion.parameters.find((p: any) => name.test(p.name)).value;
  if (isConic(key)) return { center, meridian: true, parallels: [value(/1st standard parallel/), value(/2nd standard parallel/)] };
  // Its parameters give the latitude too, also where only the meridian can be changed.
  if (/Hotine/.test(method)) return { center: { lat: value(LAT), lng: value(LNG) }, point: true, bearing: value(/^Angle from Rectified/) };
  if (/Stereographic/.test(method)) {
    const [parallel] = valuesOf(key, /^Latitude of standard parallel$/);
    const [scale] = valuesOf(key, /^Scale factor/);
    // The scale grows from the center on, and is true this far from it (on a sphere).
    const radius = parallel === undefined ? Math.acos(Math.min(2 * scale - 1, 1)) * 180 / Math.PI : 90 - Math.abs(parallel);
    return { center, point: true, radius };
  }
  if (adjustable(key) === 'center') return { center, point: true, distances: method === 'Azimuthal Equidistant' };
  // The satellite is above the equator.
  if (/^Geostationary/.test(method)) return { center, point: true, meridian: true };
  const [parallel] = method === 'Lambert Cylindrical Equal Area' ? valuesOf(key, PARALLEL) : isGeographic(key) || /^(Mercator|Miller)/.test(method) ? [0] : [];
  return { center, meridian: true, parallels: parallel === undefined ? [] : parallel ? [parallel, -parallel] : [0] };
}

/** `base`, made from the preset `key`, around another center. Needs `addVariant` before GL JS can use it. */
export async function recenter(key: string, base: Crs, center: Center, register = false): Promise<Crs> {
  const { variant, addVariant } = await tools!;
  // The area of use and the code belong to the original parameters.
  let { bbox, id, ...definition } = structuredClone(definitions.get(key)!) as any;
  // A cone between parallels as far north as south would be a cylinder, which these formulas do not cover.
  const lat = isConic(key) && Math.abs(center.lat) < 0.5 ? (center.lat < 0 ? -0.5 : 0.5) : center.lat;
  const shift = lat - centerOf(key).lat;
  if (isGeographic(key)) definition = plateCarree(definition);
  if (isPolar(key)) definition = obliqueStereographic(key, definition);
  for (const parameter of definition.conversion.parameters) {
    if (LNG.test(parameter.name)) parameter.value = center.lng;
    // Exactly 90 degrees is NaN in proj4js for a third of the centers.
    if (/^(Azimuth at|Angle from)/.test(parameter.name) && parameter.value === 90) parameter.value = 89.9999;
    if (isConic(key)) {
      // The whole cone moves: the origin and both standard parallels.
      if (PARALLEL.test(parameter.name)) parameter.value += shift;
      if (LAT.test(parameter.name)) parameter.value = Math.min(Math.max(parameter.value + shift, -89), 89);
    } else if (LAT.test(parameter.name) && adjustable(key) === 'center') parameter.value = isPolar(key) ? Math.min(Math.max(lat, -89.99), 89.99) : lat;
  }
  const crs = variant(base, definition);
  // ponytail: earlier ones stay registered. They are small.
  if (register) addVariant(crs);
  return crs;
}

/** The parameter set of `projection` made for the area around `camera`, or its default. */
export const presetFor = (projection: Projection, camera: Camera): CrsPreset =>
  projection.presets.find(({ key, projjson }) => {
    const { bbox } = projjson as { bbox?: Box };
    return !key || bbox && inBox(bbox, camera);
  }) ?? projection.presets[0];

let tools: Promise<typeof import('./projections.ts')> | undefined;
const registered = new Map<string, Promise<Crs>>();

/** Registers a preset with GL JS, on this thread and in its workers. */
export function loadCrs(key: string): Promise<Crs> {
  let crs = registered.get(key);
  if (!crs) {
    const preset = crsPresets.find(p => p.key === key)!;
    // The .mjs fragment makes GL JS import the worker script as an ES module.
    tools ??= Promise.all([import('./projections.ts'), importScriptInWorkers(`${projectionHandlerUrl}#.mjs`)]).then(([module]) => module);
    tools.catch(() => { tools = undefined; });
    crs = tools.then(module => module.addProjJson(JSON.stringify(preset.projjson), true));
    registered.set(key, crs);
    crs.catch(() => registered.delete(key));
  }
  return crs;
}

function inBox(box: Box, { lat, lng }: Camera): boolean {
  const width = (box.east_longitude - box.west_longitude + 360) % 360 || 360;
  return lat >= box.south_latitude && lat <= box.north_latitude && (lng - box.west_longitude + 720) % 360 <= width;
}

export function covers(crs: Crs, camera: Camera): boolean {
  const box = (crs.definition as { bbox?: Box }).bbox;
  return (!box || inBox(box, camera)) && crs.converter.forward([camera.lng, camera.lat]).every(Number.isFinite);
}

/** The whole area of a CRS in a map of `size` pixels. The grid is 512 pixels wide at zoom 0. */
function whole({ converter, origin, extent, area }: Crs, size: number): Camera {
  const [lng, lat] = converter.inverse([origin[0] + extent / 2, origin[1] - extent / 2]);
  return { lng, lat, zoom: Math.max(0, Math.log2(size / 512 * extent / area)) };
}

/** Keeps `camera` where `crs` can show it, or shows all of the CRS. */
export const within = (crs: Crs, camera: Camera, size: number) => {
  const all = whole(crs, size);
  return covers(crs, camera) && camera.zoom >= all.zoom ? camera : all;
};

/** The same place and scale in another projection. Zoom levels of two CRSs differ. Undefined is Web Mercator or a globe. */
export async function convertCamera(camera: Camera, from: Crs | undefined, to: Crs | undefined, size: number): Promise<Camera> {
  if (from === to) return camera;
  const { zoomOffset } = await tools!;
  const offset = (crs: Crs | undefined) => {
    const value = crs ? zoomOffset(crs, camera) : 0;
    return Number.isFinite(value) ? value : 0;
  };
  const zoom = camera.zoom - offset(from) + offset(to);
  if (to) return within(to, { zoom, lat: camera.lat, lng: camera.lng }, size);
  // Without `to` the map can turn, so a turn stays.
  return { ...camera, lat: Math.min(Math.max(camera.lat, -85), 85), zoom: Math.min(Math.max(zoom, 0), 22) };
}
