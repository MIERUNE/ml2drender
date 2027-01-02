import type { ChunkedSpatialIndex } from './spatial-index.ts';
import type { CrsPoint, PresentedCrsFrame, ScreenPoint, SnapChoice, SnapPolicy } from './types.ts';

export interface ResolvedPointer {
  /** Final CRS coordinate after snapping / constraints. */
  readonly xy: CrsPoint;
  /** Matched snap candidate, if any. */
  readonly snap?: SnapChoice;
}

/** Constrain `xy` to the horizontal or vertical CRS axis passing through `anchor`. */
export function constrainOrthogonal(xy: CrsPoint, anchor: CrsPoint): CrsPoint {
  const dx = Math.abs(xy[0] - anchor[0]);
  const dy = Math.abs(xy[1] - anchor[1]);
  return dx >= dy ? [xy[0], anchor[1]] : [anchor[0], xy[1]];
}

/**
 * Resolve a screen pointer to a CRS coordinate using editor-owned snapping rules.
 *
 * - Vertex hits keep the exact `f64` CRS coordinates of the matched source vertex.
 * - Optional midpoint snapping checks the midpoint of the closest matched edge.
 * - When nothing snaps, falls back to `frame.screenToCrs(point)` (optionally orthogonalized).
 */
export function resolveSnap(
  index: ChunkedSpatialIndex,
  frame: PresentedCrsFrame,
  point: ScreenPoint,
  policy: SnapPolicy = {},
): ResolvedPointer | null {
  const vertexRadiusPx = policy.vertexRadiusPx ?? 10;
  const edgeRadiusPx = policy.edgeRadiusPx ?? 8;
  const midpointRadiusPx = policy.midpointRadiusPx ?? 0;
  const vertexPriority = policy.vertexPriority ?? true;

  const baseQuery = {
    excludeVertices: policy.excludeVertices,
    excludeEdges: policy.excludeEdges,
    excludeFeatures: policy.excludeFeatures,
    filterFeature: policy.filterFeature,
  };

  const bestVertex = vertexRadiusPx > 0
    ? index.nearestVertices(frame, point, { ...baseQuery, radiusPx: vertexRadiusPx, limit: 1 })[0]
    : undefined;

  if (bestVertex && vertexPriority) {
    return {
      xy: bestVertex.xy,
      snap: { kind: 'vertex', candidate: bestVertex, xy: bestVertex.xy },
    };
  }

  const bestEdge = edgeRadiusPx > 0
    ? index.nearestEdges(frame, point, { ...baseQuery, radiusPx: edgeRadiusPx, limit: 1 })[0]
    : undefined;

  if (bestVertex && (!bestEdge || bestVertex.distancePx <= bestEdge.distancePx)) {
    return {
      xy: bestVertex.xy,
      snap: { kind: 'vertex', candidate: bestVertex, xy: bestVertex.xy },
    };
  }

  if (bestEdge) {
    if (midpointRadiusPx > 0) {
      const endpoints = index.getEdgeEndpoints(bestEdge.featureId, bestEdge.edgeIndex);
      if (endpoints) {
        const mid: CrsPoint = [
          (endpoints[0][0] + endpoints[1][0]) * 0.5,
          (endpoints[0][1] + endpoints[1][1]) * 0.5,
        ];
        const midScreen = frame.crsToScreen(mid);
        if (midScreen && Math.hypot(midScreen[0] - point[0], midScreen[1] - point[1]) <= midpointRadiusPx) {
          return {
            xy: mid,
            snap: { kind: 'midpoint', candidate: { ...bestEdge, t: 0.5, xy: mid }, xy: mid },
          };
        }
      }
    }
    return {
      xy: bestEdge.xy,
      snap: { kind: 'edge', candidate: bestEdge, xy: bestEdge.xy },
    };
  }

  const raw = frame.screenToCrs(point);
  if (!raw) return null;
  const xy = policy.orthogonalAnchor ? constrainOrthogonal(raw, policy.orthogonalAnchor) : raw;
  return { xy };
}
