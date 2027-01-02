import type { ChunkedSpatialIndex } from './spatial-index.ts';
import type { CrsPoint, PresentedCrsFrame, ScreenPoint } from './types.ts';

export interface FeatureGeometryUpdate {
  readonly featureId: string;
  readonly coords: readonly CrsPoint[];
}

export interface TopologyEditCommit {
  readonly baseRevision: number;
  readonly updates: readonly FeatureGeometryUpdate[];
}

export interface InsertVertexOptions {
  readonly baseRevision: number;
  /** Edge search radius in CSS pixels. Default: 8. */
  readonly edgeRadiusPx?: number;
  /** Also split coinciding shared edges in adjacent features (same endpoints in either direction). Default: true. */
  readonly shareEdges?: boolean;
  /** Snap the inserted point to the exact edge midpoint when within this CSS px radius. Default: 0 (off). */
  readonly midpointRadiusPx?: number;
  readonly filterFeature?: (featureId: string) => boolean;
}

export type InsertVertexResult =
  | {
      readonly status: 'ok';
      readonly insertedXy: CrsPoint;
      readonly snappedMidpoint: boolean;
      readonly commit: TopologyEditCommit;
    }
  | { readonly status: 'no-hit' };

export interface RemoveVertexOptions {
  readonly baseRevision: number;
  /** Vertex hit radius in CSS pixels. Default: 10. */
  readonly hitRadiusPx?: number;
  /** Remove coinciding shared corners together across adjacent features. Default: true. */
  readonly shareCorners?: boolean;
  readonly filterFeature?: (featureId: string) => boolean;
}

export type RemoveVertexResult =
  | { readonly status: 'ok'; readonly removedXy: CrsPoint; readonly commit: TopologyEditCommit }
  | { readonly status: 'no-hit' }
  | { readonly status: 'rejected'; readonly reason: 'min-vertices'; readonly featureId: string };

function samePoint(a: CrsPoint, b: CrsPoint): boolean {
  return Object.is(a[0], b[0]) && Object.is(a[1], b[1]);
}

function sameUndirectedEdge(a0: CrsPoint, a1: CrsPoint, b0: CrsPoint, b1: CrsPoint): boolean {
  return (samePoint(a0, b0) && samePoint(a1, b1)) || (samePoint(a0, b1) && samePoint(a1, b0));
}

/**
 * Insert a vertex along the nearest edge within `edgeRadiusPx`.
 *
 * When `shareEdges` is enabled, every coinciding edge (same two `f64` endpoints in either
 * orientation) across adjacent features is split at the exact same `insertedXy`, returning
 * one atomic `TopologyEditCommit` without altering untouched vertices.
 */
export function insertVertexOnEdge(
  index: ChunkedSpatialIndex,
  frame: PresentedCrsFrame,
  point: ScreenPoint,
  options: InsertVertexOptions,
): InsertVertexResult {
  const edgeRadiusPx = options.edgeRadiusPx ?? 8;
  const shareEdges = options.shareEdges ?? true;
  const midpointRadiusPx = options.midpointRadiusPx ?? 0;

  const hit = index.nearestEdges(frame, point, {
    radiusPx: edgeRadiusPx,
    limit: 1,
    filterFeature: options.filterFeature,
  })[0];
  if (!hit) return { status: 'no-hit' };

  const endpoints = index.getEdgeEndpoints(hit.featureId, hit.edgeIndex);
  if (!endpoints) return { status: 'no-hit' };

  let insertedXy: CrsPoint = hit.xy;
  let snappedMidpoint = false;
  if (midpointRadiusPx > 0) {
    const mid: CrsPoint = [
      (endpoints[0][0] + endpoints[1][0]) * 0.5,
      (endpoints[0][1] + endpoints[1][1]) * 0.5,
    ];
    const midScreen = frame.crsToScreen(mid);
    if (midScreen && Math.hypot(midScreen[0] - point[0], midScreen[1] - point[1]) <= midpointRadiusPx) {
      insertedXy = mid;
      snappedMidpoint = true;
    }
  }

  // Collect all coinciding edges (same endpoints in either direction).
  const targetEdges: { featureId: string; edgeIndex: number }[] = [
    { featureId: hit.featureId, edgeIndex: hit.edgeIndex },
  ];
  if (shareEdges) {
    const candidates = new Set<string>();
    for (const ref of index.findSharedVertices(endpoints[0], options.filterFeature)) {
      candidates.add(ref.featureId);
    }
    for (const fid of candidates) {
      const f = index.getFeature(fid);
      if (!f || f.coords.length < 2) continue;
      const n = f.closed ? f.coords.length : f.coords.length - 1;
      for (let e = 0; e < n; e++) {
        if (fid === hit.featureId && e === hit.edgeIndex) continue;
        const a = f.coords[e];
        const b = f.coords[(e + 1) % f.coords.length];
        if (sameUndirectedEdge(endpoints[0], endpoints[1], a, b)) {
          targetEdges.push({ featureId: fid, edgeIndex: e });
        }
      }
    }
  }

  // Group insertions per feature in descending edgeIndex order so indices remain valid.
  const byFeature = new Map<string, number[]>();
  for (const { featureId, edgeIndex } of targetEdges) {
    let list = byFeature.get(featureId);
    if (!list) {
      list = [];
      byFeature.set(featureId, list);
    }
    list.push(edgeIndex);
  }

  const updates: FeatureGeometryUpdate[] = [];
  for (const [featureId, edges] of byFeature) {
    const f = index.getFeature(featureId);
    if (!f) continue;
    const nextCoords: CrsPoint[] = f.coords.slice();
    edges.sort((a, b) => b - a);
    for (const e of edges) {
      nextCoords.splice(e + 1, 0, [insertedXy[0], insertedXy[1]]);
    }
    updates.push({ featureId, coords: nextCoords });
  }
  updates.sort((a, b) => (a.featureId < b.featureId ? -1 : a.featureId > b.featureId ? 1 : 0));

  return {
    status: 'ok',
    insertedXy,
    snappedMidpoint,
    commit: { baseRevision: options.baseRevision, updates },
  };
}

/**
 * Remove the nearest vertex within `hitRadiusPx` (plus any coinciding shared corners).
 *
 * Atomically rejects the removal if any affected feature would drop below its minimum
 * valid vertex count (3 for closed polygons, 2 for open polylines).
 */
export function removeVertex(
  index: ChunkedSpatialIndex,
  frame: PresentedCrsFrame,
  point: ScreenPoint,
  options: RemoveVertexOptions,
): RemoveVertexResult {
  const hitRadiusPx = options.hitRadiusPx ?? 10;
  const shareCorners = options.shareCorners ?? true;

  const hit = index.nearestVertices(frame, point, {
    radiusPx: hitRadiusPx,
    limit: 1,
    filterFeature: options.filterFeature,
  })[0];
  if (!hit) return { status: 'no-hit' };

  const targets = shareCorners
    ? index.findSharedVertices(hit.xy, options.filterFeature)
    : [{ featureId: hit.featureId, vertexIndex: hit.vertexIndex }];

  const byFeature = new Map<string, number[]>();
  for (const ref of targets) {
    let list = byFeature.get(ref.featureId);
    if (!list) {
      list = [];
      byFeature.set(ref.featureId, list);
    }
    list.push(ref.vertexIndex);
  }

  // Validate minimum vertex counts across every affected feature before emitting updates.
  const updates: FeatureGeometryUpdate[] = [];
  for (const [featureId, indices] of byFeature) {
    const f = index.getFeature(featureId);
    if (!f) continue;
    const unique = [...new Set(indices)].sort((a, b) => b - a);
    const minCount = f.closed ? 3 : 2;
    if (f.coords.length - unique.length < minCount) {
      return { status: 'rejected', reason: 'min-vertices', featureId };
    }
    const nextCoords: CrsPoint[] = f.coords.slice();
    for (const idx of unique) {
      nextCoords.splice(idx, 1);
    }
    updates.push({ featureId, coords: nextCoords });
  }
  updates.sort((a, b) => (a.featureId < b.featureId ? -1 : a.featureId > b.featureId ? 1 : 0));

  return {
    status: 'ok',
    removedXy: hit.xy,
    commit: { baseRevision: options.baseRevision, updates },
  };
}
