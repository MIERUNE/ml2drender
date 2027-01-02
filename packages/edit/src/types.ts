import type { CrsScreenTransform } from '@ml2d/render';

/** Output CRS coordinate `[easting, northing]` (x right, y up at bearing 0). */
export type CrsPoint = readonly [x: number, y: number];

/** CSS pixel coordinate `[x, y]` from the top left of the displayed map. */
export type ScreenPoint = readonly [x: number, y: number];

/** Minimal presented-frame contract needed by `@ml2d/edit` (satisfied by `PresentedMap` and `WorkerPresentedMap`). */
export type PresentedCrsFrame = Pick<CrsScreenTransform, 'crsToScreen' | 'screenToCrs'>;

/** Application-owned feature geometry in the output CRS. */
export interface EditableFeature {
  readonly id: string;
  /** `true` for a polygon ring (last vertex connects back to vertex 0), `false` for an open polyline. */
  readonly closed: boolean;
  /** Open list of CRS coordinates (do not repeat vertex 0 at the end for closed rings). */
  readonly coords: readonly CrsPoint[];
}

export interface VertexRef {
  readonly featureId: string;
  readonly vertexIndex: number;
}

export interface VertexMove {
  readonly featureId: string;
  readonly vertexIndex: number;
  readonly to: CrsPoint;
}

export interface VertexCandidate {
  readonly featureId: string;
  readonly vertexIndex: number;
  readonly xy: CrsPoint;
  readonly distancePx: number;
}

export interface EdgeCandidate {
  readonly featureId: string;
  readonly edgeIndex: number;
  /** Parameter along the edge in `[0, 1]`. */
  readonly t: number;
  readonly xy: CrsPoint;
  readonly distancePx: number;
}

export interface CandidateQueryOptions {
  /** Search radius in CSS pixels. */
  readonly radiusPx: number;
  /** Maximum number of candidates to return, ordered by distance. Default: 8. */
  readonly limit?: number;
  /** Vertex references (`"featureId:vertexIndex"`) to omit from vertex results. */
  readonly excludeVertices?: ReadonlySet<string>;
  /** Edge references (`"featureId:edgeIndex"`) to omit from edge results. */
  readonly excludeEdges?: ReadonlySet<string>;
  /** Feature IDs to omit from results. */
  readonly excludeFeatures?: ReadonlySet<string>;
  /** Optional predicate to filter candidate features (e.g. visible or snappable layers). */
  readonly filterFeature?: (featureId: string) => boolean;
}

export type SnapChoice =
  | { readonly kind: 'vertex'; readonly candidate: VertexCandidate; readonly xy: CrsPoint }
  | { readonly kind: 'midpoint'; readonly candidate: EdgeCandidate; readonly xy: CrsPoint }
  | { readonly kind: 'edge'; readonly candidate: EdgeCandidate; readonly xy: CrsPoint };

export interface SnapPolicy {
  /** Vertex snap radius in CSS pixels. Default: 10. */
  readonly vertexRadiusPx?: number;
  /** Edge snap radius in CSS pixels. Default: 8. Set `0` to disable edge snapping. */
  readonly edgeRadiusPx?: number;
  /** Snap to the midpoint of a matched edge when within this CSS px radius. Default: 0 (off). */
  readonly midpointRadiusPx?: number;
  /** Prefer a vertex inside `vertexRadiusPx` over a closer edge. Default: true. */
  readonly vertexPriority?: boolean;
  /** Optional anchor CRS point to constrain pointer motion orthogonally (horizontal/vertical in CRS axes). */
  readonly orthogonalAnchor?: CrsPoint;
  readonly excludeVertices?: ReadonlySet<string>;
  readonly excludeEdges?: ReadonlySet<string>;
  readonly excludeFeatures?: ReadonlySet<string>;
  readonly filterFeature?: (featureId: string) => boolean;
}

export interface ActiveVertexDrag {
  readonly baseRevision: number;
  readonly grabbed: readonly VertexRef[];
  readonly originalXy: CrsPoint;
  readonly currentXy: CrsPoint;
  readonly snap?: SnapChoice;
}

export interface DragCommit {
  readonly baseRevision: number;
  readonly moves: readonly VertexMove[];
}

export interface GuideSegment {
  readonly from: ScreenPoint;
  readonly to: ScreenPoint;
}

export interface DragGuides {
  readonly handle: ScreenPoint | null;
  readonly origin: ScreenPoint | null;
  readonly snapPoint: ScreenPoint | null;
  readonly snapKind?: SnapChoice['kind'];
  /** Rubber-band segments from adjacent untouched vertices to the active handle. */
  readonly rubberBands: readonly GuideSegment[];
}
