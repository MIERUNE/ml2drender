import { edgeKey, vertexKey, type ChunkedSpatialIndex } from './spatial-index.ts';
import { resolveSnap } from './snap.ts';
import type {
  ActiveVertexDrag,
  DragCommit,
  PresentedCrsFrame,
  ScreenPoint,
  SnapPolicy,
  VertexMove,
  VertexRef,
} from './types.ts';

export interface BeginDragOptions {
  /** Application store revision at drag start (returned verbatim on commit for stale-revision checks). */
  readonly baseRevision: number;
  /** Grab radius in CSS pixels. Default: 10. */
  readonly hitRadiusPx?: number;
  /** Grab all vertices sharing the exact same CRS corner across features. Default: true. */
  readonly shareCorners?: boolean;
  /** Optional feature filter (e.g. from `presented.queryRenderedFeatures` hit IDs or editable layer IDs). */
  readonly filterFeature?: (featureId: string) => boolean;
}

/**
 * Single-drag / single-undo-step vertex drag controller (ADR 0010).
 *
 * Owns only the transient edit in progress. Never mutates application storage or history;
 * emits `VertexMove[]` previews during drag and a single `DragCommit` on commit.
 */
export class VertexDragController {
  readonly #index: ChunkedSpatialIndex;
  #active: ActiveVertexDrag | undefined;
  #excludedVertices = new Set<string>();
  #excludedEdges = new Set<string>();

  constructor(index: ChunkedSpatialIndex) {
    this.#index = index;
  }

  get active(): ActiveVertexDrag | undefined {
    return this.#active;
  }

  /** Grab the nearest vertex within `hitRadiusPx` (plus any coinciding shared corners). */
  begin(
    frame: PresentedCrsFrame,
    point: ScreenPoint,
    options: BeginDragOptions,
  ): ActiveVertexDrag | undefined {
    const hitRadiusPx = options.hitRadiusPx ?? 10;
    const shareCorners = options.shareCorners ?? true;
    const hit = this.#index.nearestVertices(frame, point, {
      radiusPx: hitRadiusPx,
      limit: 1,
      filterFeature: options.filterFeature,
    })[0];
    if (!hit) return undefined;

    const grabbed: VertexRef[] = shareCorners
      ? this.#index.findSharedVertices(hit.xy)
      : [{ featureId: hit.featureId, vertexIndex: hit.vertexIndex }];

    this.#excludedVertices = new Set<string>();
    this.#excludedEdges = new Set<string>();
    for (const ref of grabbed) {
      this.#excludedVertices.add(vertexKey(ref.featureId, ref.vertexIndex));
      const f = this.#index.getFeature(ref.featureId);
      if (!f || f.coords.length < 2) continue;
      const n = f.closed ? f.coords.length : f.coords.length - 1;
      if (ref.vertexIndex < n) {
        this.#excludedEdges.add(edgeKey(ref.featureId, ref.vertexIndex));
      }
      const prevEdge = ref.vertexIndex > 0 ? ref.vertexIndex - 1 : (f.closed ? n - 1 : -1);
      if (prevEdge >= 0) {
        this.#excludedEdges.add(edgeKey(ref.featureId, prevEdge));
      }
    }

    this.#active = {
      baseRevision: options.baseRevision,
      grabbed,
      originalXy: hit.xy,
      currentXy: hit.xy,
    };
    return this.#active;
  }

  /**
   * Move the active drag using the currently presented frame's screen <-> CRS transform.
   * Works seamlessly after mid-drag pans because every call reads `frame`.
   */
  move(
    frame: PresentedCrsFrame,
    point: ScreenPoint,
    policy: SnapPolicy = {},
  ): { readonly state: ActiveVertexDrag; readonly moves: readonly VertexMove[] } {
    if (!this.#active) throw new Error('No active drag');
    const excludeVertices = policy.excludeVertices
      ? new Set([...this.#excludedVertices, ...policy.excludeVertices])
      : this.#excludedVertices;
    const excludeEdges = policy.excludeEdges
      ? new Set([...this.#excludedEdges, ...policy.excludeEdges])
      : this.#excludedEdges;

    const resolved = resolveSnap(this.#index, frame, point, {
      ...policy,
      excludeVertices,
      excludeEdges,
    });
    if (!resolved) throw new RangeError('Pointer fell outside the CRS domain');

    this.#active = {
      ...this.#active,
      currentXy: resolved.xy,
      snap: resolved.snap,
    };
    const moves: VertexMove[] = this.#active.grabbed.map(ref => ({
      featureId: ref.featureId,
      vertexIndex: ref.vertexIndex,
      to: resolved.xy,
    }));
    return { state: this.#active, moves };
  }

  /** Cancel the active drag and return moves that restore original coordinates. */
  cancel(): readonly VertexMove[] {
    if (!this.#active) return [];
    const { grabbed, originalXy } = this.#active;
    this.#active = undefined;
    this.#excludedVertices.clear();
    this.#excludedEdges.clear();
    return grabbed.map(ref => ({
      featureId: ref.featureId,
      vertexIndex: ref.vertexIndex,
      to: originalXy,
    }));
  }

  /** Finish the drag and return one atomic commit payload for the application store. */
  commit(): DragCommit {
    if (!this.#active) throw new Error('No active drag');
    const { baseRevision, grabbed, currentXy } = this.#active;
    this.#active = undefined;
    this.#excludedVertices.clear();
    this.#excludedEdges.clear();
    return {
      baseRevision,
      moves: grabbed.map(ref => ({
        featureId: ref.featureId,
        vertexIndex: ref.vertexIndex,
        to: currentXy,
      })),
    };
  }
}
