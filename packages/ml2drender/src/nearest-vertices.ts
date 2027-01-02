import { findFeature } from './feature-set.ts';
import { localName, name } from './overlays.ts';
import { indexedCollections } from './snapshot.ts';
import type { CrsScreenTransform, StyleSpecification } from './api.ts';
import type { ProjectedBatch, ProjectedBatches } from './projected-batches.ts';
import type { QueryPoint } from './query.ts';

type Id = number | string;
type Position = readonly number[];
type Path = readonly Position[];
type Feature = Extract<ProjectedBatch['data'], { type: 'FeatureCollection' }>['features'][number];

/** @experimental */
export interface VertexQueryOptions {
  /** Search radius in CSS pixels. Defaults to 8. */
  radius?: number;
  /** Base source IDs in `projectedBatches`. Defaults to all of them. */
  sources?: readonly string[];
  /** Leave out features with these IDs, such as the one being dragged. */
  exclude?: readonly Id[];
}

/** A vertex of a projected feature near a point on the screen.
 * @experimental */
export interface VertexCandidate {
  source: string;
  id: Id;
  /** The point, line or ring that holds the vertex, counted from 0 through all parts of the feature. */
  path: number;
  /** Position in the path, from 0. Always 0 for a point. The closing position of a ring is not listed. */
  vertex: number;
  /** The coordinates as submitted, east and north in CRS units. */
  xy: [east: number, north: number];
  /** Distance from the point in CSS pixels. */
  distance: number;
}

function pathsOf({ type, coordinates }: { type: string; coordinates?: unknown }): readonly Path[] {
  switch (type) {
    case 'Point': return [[coordinates as Position]];
    case 'MultiPoint': return (coordinates as Position[]).map(position => [position]);
    case 'LineString': return [coordinates as Path];
    case 'MultiLineString': case 'Polygon': return coordinates as Path[];
    case 'MultiPolygon': return (coordinates as Path[][]).flat();
    default: return [];
  }
}

function lookup(data: ProjectedBatch['data']): (id: Id) => Feature | undefined {
  const set = indexedCollections.get(data);
  if (set) return id => findFeature(set, id) as Feature | undefined;
  const byId = new Map<string, Feature>(data.features.map((f: Feature) => [String(f.id), f]));
  return id => byId.get(String(id));
}

const compare = (a: string, b: string) => a < b ? -1 : a > b ? 1 : 0;

type Hits = (bounds: number[], layers: string[]) => { source: string; id?: Id }[];

/** Search the batches of one frame. `style` is the one drawn, with overlays. The frame's hit index finds the features, which applies layer
 * visibility and filters. Distances use the submitted vertices, never clipped or rounded ones. */
export function vertexSearch(batches: ProjectedBatches | undefined, style: StyleSpecification, composed: boolean,
  toScreen: CrsScreenTransform['crsToScreen'], hits: Hits) {
  const features = new Map<string, ReturnType<typeof lookup>>();
  return (point: QueryPoint, options: VertexQueryOptions = {}): VertexCandidate[] => {
    const { radius = 8, sources, exclude } = options;
    if (!Array.isArray(point) || point.length !== 2 || !point.every(Number.isFinite)) throw new TypeError('Expected a finite point');
    if (!Number.isFinite(radius) || radius < 0) throw new RangeError('Expected a non-negative radius');
    const wanted = sources ?? Object.keys(batches ?? {});
    for (const id of wanted) {
      if (!batches || !Object.hasOwn(batches, id)) throw new Error(`Source ${id} has no projected batch in this frame`);
    }
    if (!batches || !wanted.length) return [];
    // Overlay layers can draw a source of the base style too.
    const drawn = new Set(composed ? wanted.map(id => name('', id)) : wanted);
    const layers = style.layers.flatMap(layer => 'source' in layer && drawn.has(layer.source) ? [layer.id] : []);
    if (!layers.length) return [];
    const [x, y] = point;
    const skip = new Set(exclude?.map(String));
    const seen = new Set<string>();
    const result: VertexCandidate[] = [];
    // Leave room for rounding in the index.
    const pad = radius + 1;
    for (const hit of hits([x - pad, y - pad, x + pad, y + pad], layers)) {
      if (hit.id === undefined || skip.has(String(hit.id))) continue;
      const source = composed ? localName(hit.source)[1] : hit.source;
      const key = JSON.stringify([source, String(hit.id)]);
      if (seen.has(key)) continue;
      seen.add(key);
      let find = features.get(source);
      if (!find) features.set(source, find = lookup(batches[source].data));
      const feature = find(hit.id);
      if (!feature?.geometry) continue;
      const id = feature.id ?? hit.id;
      const ring = feature.geometry.type === 'Polygon' || feature.geometry.type === 'MultiPolygon';
      pathsOf(feature.geometry).forEach((positions, path) => {
        for (let vertex = 0; vertex < positions.length - Number(ring); ++vertex) {
          const [east, north] = positions[vertex];
          const p = toScreen([east, north]);
          if (!p) continue;
          const distance = Math.hypot(x - p[0], y - p[1]);
          if (distance <= radius) result.push({ source, id, path, vertex, xy: [east, north], distance });
        }
      });
    }
    // Equal inputs give equal answers, also where features share a corner.
    return result.sort((a, b) => a.distance - b.distance || compare(a.source, b.source)
      || compare(String(a.id), String(b.id)) || a.path - b.path || a.vertex - b.vertex);
  };
}
