// Projected feature batches in the output CRS (east, north), drawn directly on CPU and WebGPU
// without tile clipping or geographic round-trips.
import type { ProjectionMath, StyleSpecification } from './api.ts';
import { localName, name } from './overlays.ts';
import type { QueryPoint, RenderedFeature } from './query.ts';

type Source = Extract<StyleSpecification['sources'][string], { type: 'geojson' }>;
type Collection = Extract<Source['data'], { type: 'FeatureCollection' }>;
type Id = number | string;
type XY = readonly [x: number, y: number];
type Path = readonly XY[];

/** GeoJSON layout, with coordinates in the output CRS (east, north). */
export interface ProjectedFeature {
  type: 'Feature';
  id: number | string;
  properties: Record<string, unknown> | null;
  geometry:
    | { type: 'LineString'; coordinates: readonly (readonly [x: number, y: number])[] }
    | { type: 'Polygon' | 'MultiLineString'; coordinates: readonly (readonly (readonly [x: number, y: number])[])[] }
    | { type: 'MultiPolygon'; coordinates: readonly (readonly (readonly (readonly [x: number, y: number])[])[])[] };
}

/** Full ordered snapshot of one source. Change revision when editing its features.
 * Supply baseRevision in a session to reject an edit against a different version. */
export interface ProjectedBatch {
  revision: number;
  baseRevision?: number;
  features: readonly ProjectedFeature[];
}

export interface VertexQueryOptions {
  /** Search radius in CSS pixels. Defaults to 8. */
  radius?: number;
  /** Base style batch sources. Defaults to all batches. */
  sources?: readonly string[];
  /** Omit features with these IDs. */
  exclude?: readonly (number | string)[];
}

export interface VertexCandidate {
  source: string;
  id: number | string;
  revision: number;
  /** Zero-based line or ring index, counting across parts in geometry order. */
  path: number;
  /** Zero-based position within the path. A ring's closing copy is omitted. */
  vertex: number;
  /** Original coordinates in the source CRS. */
  xy: [number, number];
  /** Distance from the query in CSS pixels. */
  distance: number;
}

export type BatchMap = Readonly<Record<string, ProjectedBatch>>;

interface Rows {
  batch: ProjectedBatch;
  byId: Map<string, number>;
  data?: Collection;
}

export interface PreparedBatches {
  input: BatchMap;
  declared: StyleSpecification;
  projjson: string;
  style: StyleSpecification;
  sources: Map<string, Rows>;
  direct?: Map<string, ProjectedBatch>;
  layers: string[];
}

// Legacy Wasm modules without `renderer_batch` cannot draw batches on the CPU.
// Build the geographic copy only then, when a GPU refusal falls back to software rendering.
export class BatchFallback extends Error {}

function paths({ type, coordinates }: ProjectedFeature['geometry']): readonly Path[] {
  switch (type) {
    case 'LineString': return [coordinates];
    case 'MultiLineString':
    case 'Polygon': return coordinates;
    case 'MultiPolygon':
      if (!Array.isArray(coordinates) || coordinates.some(polygon => !Array.isArray(polygon) || !polygon.length)) {
        throw new TypeError('Missing exterior ring');
      }
      return coordinates.flat();
    default: throw new TypeError('Expected a batch of lines or polygons');
  }
}

function validateGeometry(geometry: ProjectedFeature['geometry']) {
  if (!geometry || typeof geometry !== 'object') throw new TypeError('Expected a batch of lines or polygons');
  const ring = geometry.type === 'Polygon' || geometry.type === 'MultiPolygon';
  const lines = paths(geometry);
  if (!Array.isArray(lines) || !lines.length) throw new TypeError('Empty batch geometry');
  for (const points of lines) {
    if (!Array.isArray(points) || points.length < (ring ? 4 : 2)) throw new TypeError('Invalid batch path');
    for (const p of points) {
      if (!Array.isArray(p) || p.length !== 2 || !p.every(Number.isFinite)) throw new TypeError('Expected [east, north]');
    }
    const last = points[points.length - 1];
    if (ring && (last[0] !== points[0][0] || last[1] !== points[0][1])) throw new TypeError('Unclosed batch ring');
  }
}

function geography(feature: ProjectedFeature, math: ProjectionMath, crs: string): Collection['features'][number] {
  const { type, coordinates } = feature.geometry;
  const path = (points: Path) => points.map(([x, y]) => {
    const ll = math.inverse(crs, x, y);
    if (!ll || !ll.every(Number.isFinite) || Math.abs(ll[1]) > 90) throw new RangeError('Vertex outside the CRS');
    return ll;
  });
  if (type === 'LineString') return { ...feature, geometry: { type, coordinates: path(coordinates) } };
  if (type === 'MultiPolygon') return { ...feature, geometry: { type, coordinates: coordinates.map(p => p.map(path)) } };
  return { ...feature, geometry: { type, coordinates: coordinates.map(path) } };
}

function validateBatch(batch: ProjectedBatch, math: ProjectionMath | undefined, crs: string | undefined, before?: Rows): Rows {
  if (before?.batch === batch && !!math === !!before.data) return before;
  if (!batch || typeof batch !== 'object' || Array.isArray(batch)
    || !Number.isSafeInteger(batch.revision) || batch.revision < 0 || !Array.isArray(batch.features)) {
    throw new TypeError('Expected a batch revision and features');
  }
  if (before?.batch !== batch && batch.baseRevision !== undefined && batch.baseRevision !== before?.batch.revision) {
    throw new Error('Stale batch revision');
  }
  if (batch.revision === before?.batch.revision && batch.features !== before.batch.features) {
    throw new Error('Changed batch needs a new revision');
  }
  const byId = new Map<string, number>();
  const data: Collection | undefined = math ? { type: 'FeatureCollection', features: [] } : undefined;
  batch.features.forEach((f: ProjectedFeature, i) => {
    if (!f || typeof f !== 'object' || f.type !== 'Feature'
      || (typeof f.id !== 'string' && !Number.isSafeInteger(f.id))
      || (f.properties !== null && (typeof f.properties !== 'object' || Array.isArray(f.properties)))) {
      throw new TypeError('Expected a feature with a string or safe integer ID');
    }
    const key = String(f.id);
    if (byId.has(key)) throw new Error('Duplicate batch feature ID');
    byId.set(key, i);
    const old = before?.byId.get(key);
    const unchanged = before && old !== undefined && before.batch.features[old] === f;
    if (!unchanged) validateGeometry(f.geometry);
    if (math && data && crs !== undefined) {
      data.features.push(unchanged && before.data ? before.data.features[old] : geography(f, math, crs));
    }
  });
  return { batch, byId, data };
}

/** Validate projected batches for a stateless `MapRenderer.projected(crs)` draw. */
export function prepareDirectBatches(input: BatchMap | undefined): Map<string, ProjectedBatch> | undefined {
  if (input === undefined) return undefined;
  if (!input || typeof input !== 'object' || Array.isArray(input)) {
    throw new TypeError('batches must be an object');
  }
  const entries = Object.entries(input);
  if (!entries.length) return undefined;
  const direct = new Map<string, ProjectedBatch>();
  for (const [id, batch] of entries) {
    if (!id) throw new TypeError('Expected a non-empty source ID for batch');
    validateBatch(batch, undefined, undefined);
    direct.set(id, batch);
  }
  return direct;
}

export function prepareBatches(
  input: BatchMap,
  declared: StyleSpecification,
  composed: boolean,
  math: ProjectionMath,
  projjson: string,
  direct: boolean,
  previous?: PreparedBatches,
): PreparedBatches {
  const prior = previous?.projjson === projjson ? previous : undefined;
  if (prior?.input === input && prior.declared === declared && !!prior.direct === direct) return prior;
  const sources = new Map<string, Rows>();
  const directMap = direct ? new Map<string, ProjectedBatch>() : undefined;
  const style = direct ? declared : { ...declared, sources: { ...declared.sources } };
  for (const [id, batch] of Object.entries(input)) {
    const internal = composed ? name('', id) : id;
    const source = style.sources[internal];
    if (!id || source?.type !== 'geojson' || source.cluster || source.promoteId || source.generateId || source.filter
      || !source.data || typeof source.data !== 'object' || source.data.type !== 'FeatureCollection' || source.data.features.length) {
      throw new TypeError('Expected an empty GeoJSON source for batch ' + id);
    }
    const set = validateBatch(batch, direct ? undefined : math, projjson, prior?.sources.get(id));
    sources.set(id, set);
    directMap?.set(internal, batch);
    if (set.data) style.sources[internal] = { ...source, data: set.data };
  }
  const layers = declared.layers.flatMap(layer => {
    if (!('source' in layer)) return [];
    const [scope, source] = composed ? localName(layer.source) : ['', layer.source];
    return !scope && sources.has(source) ? [layer.id] : [];
  });
  return { input, declared, projjson, style, sources, direct: directMap, layers };
}

const compare = (a: string, b: string) => a < b ? -1 : a > b ? 1 : 0;

export function vertices(
  batches: PreparedBatches | undefined,
  project: (xy: XY) => XY | null,
  hit: (a: XY, b: XY) => Pick<RenderedFeature, 'source' | 'id'>[],
  point: QueryPoint,
  options: VertexQueryOptions = {},
): VertexCandidate[] {
  const { radius = 8, sources, exclude } = options;
  if (!Array.isArray(point) || point.length !== 2 || !point.every(Number.isFinite)
    || !Number.isFinite(radius) || radius < 0) throw new RangeError('Expected a finite point and non-negative radius');
  if (!batches || sources?.some(s => !batches.sources.has(s))) throw new Error('Vertex queries require projected batches');
  const [x, y] = point;
  // The frame's hit index narrows the search and applies layer visibility and filters.
  // Test distance against the original vertices, never clipped tile fragments.
  const pad = radius + 1;
  const result: VertexCandidate[] = [];
  const seen = new Map<string, Set<Id>>();
  for (const { source, id } of hit([x - pad, y - pad], [x + pad, y + pad])) {
    if (id === undefined || (sources && !sources.includes(source))) continue;
    const rows = batches.sources.get(source);
    const i = rows?.byId.get(String(id));
    if (!rows || i === undefined) continue;
    const feature = rows.batch.features[i];
    if (exclude?.includes(feature.id)) continue;
    let ids = seen.get(source);
    if (!ids) seen.set(source, ids = new Set());
    if (ids.has(feature.id)) continue;
    ids.add(feature.id);
    const { type } = feature.geometry;
    const ring = type === 'Polygon' || type === 'MultiPolygon';
    paths(feature.geometry).forEach((line, path) => {
      for (let vertex = 0; vertex < line.length - Number(ring); vertex++) {
        const xy = line[vertex];
        const p = project(xy);
        if (!p) continue;
        const distance = Math.hypot(x - p[0], y - p[1]);
        if (distance <= radius) {
          result.push({ source, id: feature.id, revision: rows.batch.revision, path, vertex, xy: [...xy], distance });
        }
      }
    });
  }
  return result.sort((a, b) => a.distance - b.distance || compare(a.source, b.source)
    || compare(String(a.id), String(b.id)) || a.path - b.path || a.vertex - b.vertex);
}
