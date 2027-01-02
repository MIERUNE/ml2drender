import type { FilterSpecification } from '@maplibre/maplibre-gl-style-spec';
import type { CoreView, FeatureIndex } from './api.ts';
import { localName, name } from './overlays.ts';
import type { vertexSearch } from './nearest-vertices.ts';
import type { DisplayFrame, PresentedMap } from './session.ts';

/** CSS pixels from the top left of the displayed map. */
export type QueryPoint = readonly [x: number, y: number];
/** A point or two opposite corners, in CSS pixels from the top left. */
export type QueryGeometry = QueryPoint | readonly [QueryPoint, QueryPoint];

/** Base source ID or a scoped overlay source. */
export type SourceTarget = string | { readonly scope: string; readonly id: string };

/** GeoJSON geometry returned by rendered, source, and cluster queries. */
export type FeatureGeometry =
  | { type: 'Point'; coordinates: [number, number] }
  | { type: 'MultiPoint'; coordinates: [number, number][] }
  | { type: 'LineString'; coordinates: [number, number][] }
  | { type: 'MultiLineString'; coordinates: [number, number][][] }
  | { type: 'Polygon'; coordinates: [number, number][][] }
  | { type: 'MultiPolygon'; coordinates: [number, number][][][] };

export interface FeatureQueryOptions {
  /** Strings select base layers. Use a scope and local ID for an overlay. */
  layers?: readonly (string | { scope: string; id: string })[];
  /** MapLibre filter evaluated against the captured feature. */
  filter?: FilterSpecification;
}

export interface SourceQueryOptions {
  /** Vector tile source layer to query. Required for vector sources; ignored for GeoJSON sources. */
  sourceLayer?: string;
  /** MapLibre filter evaluated against each loaded tile feature. */
  filter?: FilterSpecification;
}

export interface RenderedFeature {
  /** Opaque string, unique within one result. One feature can appear once per style layer and piece.
   * Use it only to tell the features of one result apart. Its contents are private, and it can change with the view
   * or the data. Never use it as a feature-state ID. */
  key: string;
  /** Omitted for the base style. Layer and source IDs are local to this scope. */
  scope?: string;
  layer: { id: string; type: 'circle' | 'fill' | 'line' | 'symbol' };
  source: string;
  sourceLayer?: string;
  /** Missing on anonymous features. Large MVT integers are exact decimal strings. */
  id?: number | string;
  /** Original east/north coordinates for projected batches. Tiled features use tile-quantized geometry. */
  geometry?: FeatureGeometry;
  properties: Record<string, unknown>;
}

/** The displayed frame and its hits in topmost-first order. */
export interface FeatureQueryResult {
  revision: number;
  sequence: number;
  features: RenderedFeature[];
}

export interface SourceFeature {
  /** Opaque string, unique within one result. One feature can appear once per piece.
   * Use it only to tell the features of one result apart. Its contents are private, and it can change with the view
   * or the data. Never use it as a feature-state ID. */
  key: string;
  /** Omitted for the base style. Source ID is local to this scope. */
  scope?: string;
  source: string;
  sourceLayer?: string;
  /** Missing on anonymous features. Large MVT integers are exact decimal strings. */
  id?: number | string;
  /** Tile-quantized source geometry. */
  geometry?: FeatureGeometry;
  properties: Record<string, unknown>;
}

/** The displayed frame and its matching loaded source features. */
export interface SourceQueryResult {
  revision: number;
  sequence: number;
  features: SourceFeature[];
}

/** A sub-cluster or original leaf point returned by cluster inspection. */
export interface ClusterFeature {
  /** Omitted for the base style. Source ID is local to this scope. */
  scope?: string;
  source: string;
  /** Cluster ID for sub-clusters, or the point's feature ID when present or generated. */
  id?: number | string;
  geometry: { type: 'Point'; coordinates: [number, number] };
  properties: Record<string, unknown>;
}

export interface ClusterLeavesOptions {
  /** Maximum number of leaf features to return (default 10; pass `Infinity` for all remaining leaves). */
  limit?: number;
  /** Number of leaf features to skip before returning results (default 0). */
  offset?: number;
}

type Hit = Omit<RenderedFeature, 'key' | 'layer' | 'scope'> & {
  layer: string;
  layerType?: RenderedFeature['layer']['type'];
  occurrence: number[];
};

type RawSourceHit = Omit<SourceFeature, 'key' | 'scope'> & {
  occurrence: number[];
};

type RawClusterHit = Omit<ClusterFeature, 'scope'>;

function resolve(hit: Hit, composed: boolean): RenderedFeature {
  // Older Wasm modules only return circles and omit the layer type.
  const { layer, layerType = 'circle', source, occurrence, ...fields } = hit;
  const [scope, id] = composed ? localName(layer) : ['', layer];
  const local = composed ? localName(source)[1] : source;
  const key = JSON.stringify([scope, id, local, hit.sourceLayer, ...occurrence]);
  return { key, ...(scope && { scope }), layer: { id, type: layerType }, source: local, ...fields };
}

function resolveSourceHit(hit: RawSourceHit, composed: boolean): SourceFeature {
  const { source, occurrence, ...fields } = hit;
  const [scope, local] = composed ? localName(source) : ['', source];
  const key = JSON.stringify([scope, local, hit.sourceLayer, ...occurrence]);
  return { key, ...(scope && { scope }), source: local, ...fields };
}

function resolveClusterHit(hit: RawClusterHit, composed: boolean): ClusterFeature {
  const { source, ...fields } = hit;
  const [scope, local] = composed ? localName(source) : ['', source];
  return { ...(scope && { scope }), source: local, ...fields };
}

function resolveSourceTarget(target: SourceTarget, composed: boolean) {
  if (typeof target === 'string') {
    if (!target) throw new TypeError('Expected a base source ID or a scoped source');
    return { scope: '', id: target, internal: composed ? name('', target) : target };
  }
  if (!target || typeof target !== 'object' || !target.scope || typeof target.scope !== 'string' || !target.id || typeof target.id !== 'string') {
    throw new TypeError('Expected a base source ID or a scoped source');
  }
  return { scope: target.scope, id: target.id, internal: composed ? name(target.scope, target.id) : null };
}

function checkClusterId(clusterId: unknown): number {
  if (typeof clusterId !== 'number' || !Number.isSafeInteger(clusterId)) {
    throw new TypeError('clusterId must be a safe integer');
  }
  return clusterId;
}

function checkLeavesOptions(options?: ClusterLeavesOptions): { limit: number | null; offset: number } {
  const rawLimit = options?.limit;
  let limit: number | null;
  if (rawLimit === undefined) {
    limit = 10;
  } else if (rawLimit === Infinity) {
    limit = null;
  } else if (typeof rawLimit === 'number' && Number.isSafeInteger(rawLimit) && rawLimit >= 0) {
    limit = rawLimit;
  } else {
    throw new RangeError('limit must be a non-negative integer or Infinity');
  }
  const rawOffset = options?.offset;
  let offset: number;
  if (rawOffset === undefined) {
    offset = 0;
  } else if (typeof rawOffset === 'number' && Number.isSafeInteger(rawOffset) && rawOffset >= 0) {
    offset = rawOffset;
  } else {
    throw new RangeError('offset must be a non-negative integer');
  }
  return { limit, offset };
}

function bounds(geometry: QueryGeometry | undefined, width: number, height: number) {
  if (geometry === undefined) return [0, 0, width, height];
  const point = (p: unknown): p is QueryPoint =>
    Array.isArray(p) && p.length === 2 && Number.isFinite(p[0]) && Number.isFinite(p[1]);
  if (point(geometry)) return [...geometry, ...geometry];
  if (!Array.isArray(geometry) || geometry.length !== 2 || !point(geometry[0]) || !point(geometry[1])) {
    throw new TypeError('Expected a finite point or two opposite corners');
  }
  const [[x, y], [a, b]] = geometry;
  return [Math.min(x, a), Math.min(y, b), Math.max(x, a), Math.max(y, b)];
}

export function disabled(): never {
  throw new Error('Enable queryable when creating the map session');
}

// The host can discard a frame without presenting it. Keep only weak references
// for explicit retirement, with a fallback for abandoned frames on shared Wasm.
type Pending = Map<number, WeakRef<FrameQuery>>;
let abandoned: FinalizationRegistry<{ index: FeatureIndex; sequence: number; pending: Pending }> | undefined;

/** A held snapshot keeps its camera, but cannot retain a retired index or a live session. */
export class FrameQuery {
  #index?: FeatureIndex;
  readonly query: PresentedMap['queryRenderedFeatures'];
  readonly querySource: PresentedMap['querySourceFeatures'];
  readonly clusterExpansionZoom: PresentedMap['getClusterExpansionZoom'];
  readonly clusterChildren: PresentedMap['getClusterChildren'];
  readonly clusterLeaves: PresentedMap['getClusterLeaves'];
  readonly nearest: PresentedMap['nearestVertices'];
  #search?: ReturnType<typeof vertexSearch>;

  constructor(index: FeatureIndex, { revision, sequence }: DisplayFrame, { width, height }: CoreView, composed: boolean, pending: Pending,
    search: (hits: Parameters<typeof vertexSearch>[4]) => ReturnType<typeof vertexSearch>) {
    this.#index = index;
    pending.set(sequence, new WeakRef(this));
    abandoned ??= new FinalizationRegistry(({ index, sequence, pending }) => {
      pending.delete(sequence);
      index.dispose();
    });
    abandoned.register(this, { index, sequence, pending }, this);
    const liveIndex = () => {
      if (!this.#index) throw new Error('Displayed feature index expired');
      return this.#index;
    };
    this.query = (geometry, options = {}) => {
      const layers = options.layers?.flatMap(layer => {
        if (typeof layer === 'string') return [composed ? name('', layer) : layer];
        if (!layer?.scope || typeof layer.scope !== 'string' || typeof layer.id !== 'string') {
          throw new TypeError('Expected a base layer ID or a scoped layer');
        }
        return composed ? [name(layer.scope, layer.id)] : [];
      });
      const request = JSON.stringify({ bounds: bounds(geometry, width, height), layers, filter: options.filter });
      const hits: Hit[] = JSON.parse(liveIndex().query(request));
      return { revision, sequence, features: hits.map(hit => resolve(hit, composed)) };
    };
    this.#search = search((bounds, layers) => JSON.parse(liveIndex().query(JSON.stringify({ bounds, layers }))) as Hit[]);
    this.nearest = (point, options) => {
      liveIndex();
      return this.#search!(point, options);
    };
    this.querySource = (source, options = {}) => {
      const target = resolveSourceTarget(source, composed);
      if (options.sourceLayer !== undefined && typeof options.sourceLayer !== 'string') {
        throw new TypeError('sourceLayer must be a string');
      }
      const idx = liveIndex();
      if (target.internal === null && options.filter === undefined) {
        return { revision, sequence, features: [] };
      }
      const request = JSON.stringify({
        op: 'source',
        source: target.internal ?? '\0',
        sourceLayer: options.sourceLayer,
        filter: options.filter,
      });
      const hits: RawSourceHit[] = JSON.parse(idx.query(request));
      return { revision, sequence, features: hits.map(hit => resolveSourceHit(hit, composed)) };
    };
    const clusterRequest = (op: 'clusterExpansionZoom' | 'clusterChildren' | 'clusterLeaves', source: SourceTarget, clusterId: number, extra?: Record<string, unknown>) => {
      const target = resolveSourceTarget(source, composed);
      const id = checkClusterId(clusterId);
      const idx = liveIndex();
      if (target.internal === null) {
        throw new Error(`Source "${target.id}" in scope "${target.scope}" is not a clustered GeoJSON source`);
      }
      return idx.query(JSON.stringify({ op, source: target.internal, clusterId: id, ...extra }));
    };
    this.clusterExpansionZoom = (source, clusterId) =>
      JSON.parse(clusterRequest('clusterExpansionZoom', source, clusterId)) as number;
    this.clusterChildren = (source, clusterId) => {
      const hits: RawClusterHit[] = JSON.parse(clusterRequest('clusterChildren', source, clusterId));
      return hits.map(hit => resolveClusterHit(hit, composed));
    };
    this.clusterLeaves = (source, clusterId, options) => {
      const { limit, offset } = checkLeavesOptions(options);
      const hits: RawClusterHit[] = JSON.parse(clusterRequest('clusterLeaves', source, clusterId, { limit, offset }));
      return hits.map(hit => resolveClusterHit(hit, composed));
    };
  }

  dispose() {
    abandoned?.unregister(this);
    this.#index?.dispose();
    this.#index = undefined;
    // A held snapshot must not retain the features.
    this.#search = undefined;
  }
}
