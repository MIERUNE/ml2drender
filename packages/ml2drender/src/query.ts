import type { FilterSpecification } from '@maplibre/maplibre-gl-style-spec';
import type { CoreView, FeatureIndex } from './api.ts';
import { localName, name } from './overlays.ts';
import type { DisplayFrame, PresentedMap } from './session.ts';

/** CSS pixels from the top left of the displayed map. */
export type QueryPoint = readonly [x: number, y: number];
/** A point or two opposite corners, in CSS pixels from the top left. */
export type QueryGeometry = QueryPoint | readonly [QueryPoint, QueryPoint];

export interface FeatureQueryOptions {
  /** Strings select base layers. Use a scope and local ID for an overlay. */
  layers?: readonly (string | { scope: string; id: string })[];
  /** MapLibre filter evaluated against the captured tile feature. */
  filter?: FilterSpecification;
}

export interface RenderedFeature {
  /** Occurrence in a source tile and style layer. Never use this as a feature-state ID. */
  key: string;
  /** Omitted for the base style. Layer and source IDs are local to this scope. */
  scope?: string;
  layer: { id: string; type: 'circle' | 'fill' | 'line' | 'symbol' };
  source: string;
  sourceLayer?: string;
  /** Missing on anonymous features. Large MVT integers are exact decimal strings. */
  id?: number | string;
  /** Tile-quantized source geometry, before paint translation or corner rounding. */
  geometry?:
    | { type: 'Point'; coordinates: [number, number] }
    | { type: 'MultiPoint'; coordinates: [number, number][] }
    | { type: 'LineString'; coordinates: [number, number][] }
    | { type: 'MultiLineString'; coordinates: [number, number][][] }
    | { type: 'Polygon'; coordinates: [number, number][][] }
    | { type: 'MultiPolygon'; coordinates: [number, number][][][] };
  properties: Record<string, unknown>;
}

/** The displayed frame and its hits in topmost-first order. */
export interface FeatureQueryResult {
  revision: number;
  sequence: number;
  features: RenderedFeature[];
}

type Hit = Omit<RenderedFeature, 'key' | 'layer' | 'scope'> & {
  layer: string;
  layerType?: RenderedFeature['layer']['type'];
  occurrence: number[];
};

function resolve(hit: Hit, composed: boolean): RenderedFeature {
  // Older Wasm modules only return circles and omit the layer type.
  const { layer, layerType = 'circle', source, occurrence, ...fields } = hit;
  const [scope, id] = composed ? localName(layer) : ['', layer];
  const local = composed ? localName(source)[1] : source;
  const key = JSON.stringify([scope, id, local, hit.sourceLayer, ...occurrence]);
  return { key, ...(scope && { scope }), layer: { id, type: layerType }, source: local, ...fields };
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

  constructor(index: FeatureIndex, { revision, sequence }: DisplayFrame, { width, height }: CoreView, composed: boolean, pending: Pending) {
    this.#index = index;
    pending.set(sequence, new WeakRef(this));
    abandoned ??= new FinalizationRegistry(({ index, sequence, pending }) => {
      pending.delete(sequence);
      index.dispose();
    });
    abandoned.register(this, { index, sequence, pending }, this);
    this.query = (geometry, options = {}) => {
      const layers = options.layers?.flatMap(layer => {
        if (typeof layer === 'string') return [composed ? name('', layer) : layer];
        if (!layer?.scope || typeof layer.scope !== 'string' || typeof layer.id !== 'string') {
          throw new TypeError('Expected a base layer ID or a scoped layer');
        }
        return composed ? [name(layer.scope, layer.id)] : [];
      });
      const request = JSON.stringify({ bounds: bounds(geometry, width, height), layers, filter: options.filter });
      if (!this.#index) throw new Error('Displayed feature index expired');
      const hits: Hit[] = JSON.parse(this.#index.query(request));
      return { revision, sequence, features: hits.map(hit => resolve(hit, composed)) };
    };
  }

  dispose() {
    abandoned?.unregister(this);
    this.#index?.dispose();
    this.#index = undefined;
  }
}
