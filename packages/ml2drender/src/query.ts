import type { FilterSpecification } from '@maplibre/maplibre-gl-style-spec';
import type { FeatureIndex } from './api.ts';
import { localName, name } from './overlays.ts';
import type { MapFrame, PresentedMap } from './session.ts';

type Point = readonly [x: number, y: number];
/** A point or two opposite corners, in CSS pixels from the top left. */
export type QueryGeometry = Point | readonly [Point, Point];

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
  layer: { id: string; type: 'circle' };
  source: string;
  sourceLayer?: string;
  /** Missing on anonymous features. Large MVT integers are exact decimal strings. */
  id?: number | string;
  properties: Record<string, unknown>;
}

/** The displayed frame and its hits in topmost-first order. */
export interface FeatureQueryResult {
  revision: number;
  sequence: number;
  features: RenderedFeature[];
}

type Hit = Omit<RenderedFeature, 'key' | 'layer' | 'scope'> & { layer: string; occurrence: number[] };

function resolve(hit: Hit, composed: boolean): RenderedFeature {
  const { layer, source, occurrence, ...fields } = hit;
  const [scope, id] = composed ? localName(layer) : ['', layer];
  const local = composed ? localName(source)[1] : source;
  const key = JSON.stringify([scope, id, local, hit.sourceLayer, ...occurrence]);
  return { key, ...(scope && { scope }), layer: { id, type: 'circle' }, source: local, ...fields };
}

function bounds(geometry: QueryGeometry | undefined, width: number, height: number) {
  if (geometry === undefined) return [0, 0, width, height];
  const point = (p: unknown): p is Point => Array.isArray(p) && p.length === 2 && Number.isFinite(p[0]) && Number.isFinite(p[1]);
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

// Dropping a frame without presenting it must also release a shared Wasm instance's index.
const abandoned = new FinalizationRegistry<FeatureIndex>(index => index.dispose());

/** A held snapshot keeps its camera, but cannot retain a retired index or a live session. */
export class FrameQuery {
  #index?: FeatureIndex;
  readonly query: PresentedMap['queryRenderedFeatures'];

  constructor(index: FeatureIndex, { revision, sequence }: MapFrame, width: number, height: number, composed: boolean) {
    this.#index = index;
    abandoned.register(this, index, this);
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
    abandoned.unregister(this);
    this.#index?.dispose();
    this.#index = undefined;
  }
}
