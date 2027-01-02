import type { Canvas2dLike, GuideRenderOptions } from './guides.ts';
import type { ChunkedSpatialIndex } from './spatial-index.ts';
import { resolveSnap } from './snap.ts';
import type {
  CrsPoint,
  GuideSegment,
  PresentedCrsFrame,
  ScreenPoint,
  SnapChoice,
  SnapPolicy,
} from './types.ts';

export type DrawMode = 'polyline' | 'polygon';

export interface ActiveDrawState {
  readonly mode: DrawMode;
  readonly vertices: readonly CrsPoint[];
  readonly cursorXy?: CrsPoint;
  readonly snap?: SnapChoice;
  /** True when drawing a polygon (>= 3 vertices) and the pointer snaps to vertex 0 to close it. */
  readonly closingStart: boolean;
}

export interface DrawnGeometry {
  readonly closed: boolean;
  readonly coords: readonly CrsPoint[];
}

export interface DrawPointerOptions extends SnapPolicy {
  /** Radius in CSS pixels to snap back to vertex 0 when closing a polygon. Default: 12. */
  readonly closeRadiusPx?: number;
  /** Constrain free pointer motion orthogonally against the previous placed vertex. Default: false. */
  readonly orthogonal?: boolean;
}

export type AddPointResult =
  | { readonly status: 'continued'; readonly state: ActiveDrawState }
  | { readonly status: 'finished'; readonly geometry: DrawnGeometry };

export interface DrawGuides {
  readonly vertices: readonly ScreenPoint[];
  readonly cursor: ScreenPoint | null;
  readonly snapPoint: ScreenPoint | null;
  readonly closingStart: boolean;
  /** Segments already placed. */
  readonly placedSegments: readonly GuideSegment[];
  /** Live rubber-band segments from the last placed vertex to cursor (and cursor to start for polygons). */
  readonly previewSegments: readonly GuideSegment[];
}

/**
 * Interactive polyline / polygon drawing state machine (ADR 0010).
 *
 * Uses `ChunkedSpatialIndex` and `PresentedMap.crsToScreen` / `screenToCrs` for snapping,
 * orthogonal constraints, and mid-draw panning without owning application storage.
 */
export class GeometryDrawController {
  readonly #index: ChunkedSpatialIndex;
  #state: ActiveDrawState | undefined;

  constructor(index: ChunkedSpatialIndex) {
    this.#index = index;
  }

  get active(): ActiveDrawState | undefined {
    return this.#state;
  }

  /** Start a new drawing session in `'polyline'` or `'polygon'` mode. */
  begin(mode: DrawMode): ActiveDrawState {
    this.#state = { mode, vertices: [], closingStart: false };
    return this.#state;
  }

  /** Update live cursor preview and snap state against the currently presented frame. */
  pointerMove(
    frame: PresentedCrsFrame,
    point: ScreenPoint,
    options: DrawPointerOptions = {},
  ): ActiveDrawState {
    if (!this.#state) throw new Error('No active drawing');
    const resolved = this.#resolveDrawPoint(frame, point, options);
    this.#state = {
      ...this.#state,
      cursorXy: resolved?.xy,
      snap: resolved?.snap,
      closingStart: resolved?.closingStart ?? false,
    };
    return this.#state;
  }

  /**
   * Place the next vertex (or close and finish when clicking the starting vertex of a polygon
   * with at least 3 vertices). Duplicate consecutive coordinates are ignored.
   */
  addPoint(
    frame: PresentedCrsFrame,
    point: ScreenPoint,
    options: DrawPointerOptions = {},
  ): AddPointResult {
    if (!this.#state) throw new Error('No active drawing');
    const resolved = this.#resolveDrawPoint(frame, point, options);
    if (!resolved) throw new RangeError('Pointer fell outside the CRS domain');

    if (resolved.closingStart) {
      const finished = this.finish();
      if (finished) return { status: 'finished', geometry: finished };
    }

    const prev = this.#state.vertices.at(-1);
    if (prev && Object.is(prev[0], resolved.xy[0]) && Object.is(prev[1], resolved.xy[1])) {
      return { status: 'continued', state: this.#state };
    }

    const nextVertices = [...this.#state.vertices, [resolved.xy[0], resolved.xy[1]] as const];
    this.#state = {
      ...this.#state,
      vertices: nextVertices,
      cursorXy: resolved.xy,
      snap: resolved.snap,
      closingStart: false,
    };
    return { status: 'continued', state: this.#state };
  }

  /** Remove the most recently placed vertex (e.g. Backspace). */
  undoLastVertex(): ActiveDrawState | undefined {
    if (!this.#state || this.#state.vertices.length === 0) return this.#state;
    this.#state = {
      ...this.#state,
      vertices: this.#state.vertices.slice(0, -1),
      closingStart: false,
    };
    return this.#state;
  }

  /** Finish and clear the active drawing if it has enough vertices (3 for polygon, 2 for polyline). */
  finish(): DrawnGeometry | undefined {
    if (!this.#state) return undefined;
    const minCount = this.#state.mode === 'polygon' ? 3 : 2;
    if (this.#state.vertices.length < minCount) return undefined;
    const result: DrawnGeometry = {
      closed: this.#state.mode === 'polygon',
      coords: this.#state.vertices,
    };
    this.#state = undefined;
    return result;
  }

  /** Cancel and discard the active drawing. */
  cancel(): void {
    this.#state = undefined;
  }

  #resolveDrawPoint(
    frame: PresentedCrsFrame,
    point: ScreenPoint,
    options: DrawPointerOptions,
  ): { xy: CrsPoint; snap?: SnapChoice; closingStart: boolean } | null {
    const state = this.#state!;
    const closeRadiusPx = options.closeRadiusPx ?? 12;
    if (state.mode === 'polygon' && state.vertices.length >= 3 && closeRadiusPx > 0) {
      const startXy = state.vertices[0];
      const startPx = frame.crsToScreen(startXy);
      if (startPx && Math.hypot(startPx[0] - point[0], startPx[1] - point[1]) <= closeRadiusPx) {
        return { xy: startXy, closingStart: true };
      }
    }

    const lastVertex = state.vertices.at(-1);
    const orthogonalAnchor = options.orthogonalAnchor ?? (options.orthogonal ? lastVertex : undefined);
    const resolved = resolveSnap(this.#index, frame, point, {
      ...options,
      orthogonalAnchor,
    });
    if (!resolved) return null;
    return { xy: resolved.xy, snap: resolved.snap, closingStart: false };
  }
}

/**
 * Compute screen-space drawing guides directly from the currently presented frame's `crsToScreen`.
 * Call on pointer moves and whenever a new frame is presented so guides stay aligned during pans.
 */
export function computeDrawGuides(
  frame: PresentedCrsFrame,
  state: ActiveDrawState,
): DrawGuides {
  const vertices: ScreenPoint[] = [];
  for (const xy of state.vertices) {
    const sp = frame.crsToScreen(xy);
    if (sp) vertices.push(sp);
  }
  const cursor = state.cursorXy ? frame.crsToScreen(state.cursorXy) : null;
  const snapPoint = state.closingStart
    ? (vertices[0] ?? null)
    : (state.snap ? frame.crsToScreen(state.snap.xy) : null);

  const placedSegments: GuideSegment[] = [];
  for (let i = 1; i < vertices.length; i++) {
    placedSegments.push({ from: vertices[i - 1], to: vertices[i] });
  }

  const previewSegments: GuideSegment[] = [];
  if (cursor && vertices.length > 0) {
    previewSegments.push({ from: vertices[vertices.length - 1], to: cursor });
    if (state.mode === 'polygon' && vertices.length >= 2 && !state.closingStart) {
      previewSegments.push({ from: cursor, to: vertices[0] });
    }
  }

  return {
    vertices,
    cursor,
    snapPoint,
    closingStart: state.closingStart,
    placedSegments,
    previewSegments,
  };
}

/** Draw transient polyline/polygon construction guides onto an overlay 2D canvas. */
export function renderDrawGuidesToCanvas2d(
  ctx: Canvas2dLike,
  guides: DrawGuides,
  options: GuideRenderOptions = {},
): void {
  const lineColor = options.rubberBandColor ?? '#2563eb';
  const handleColor = options.handleColor ?? '#2563eb';
  const snapColor = options.snapColor ?? '#16a34a';
  const handleRadius = options.handleRadius ?? 5;

  ctx.save();
  try {
    if (guides.placedSegments.length > 0) {
      ctx.strokeStyle = lineColor;
      ctx.lineWidth = 2;
      ctx.setLineDash([]);
      ctx.beginPath();
      for (const seg of guides.placedSegments) {
        ctx.moveTo(seg.from[0], seg.from[1]);
        ctx.lineTo(seg.to[0], seg.to[1]);
      }
      ctx.stroke();
    }

    if (guides.previewSegments.length > 0) {
      ctx.strokeStyle = lineColor;
      ctx.lineWidth = 1.5;
      ctx.setLineDash([4, 4]);
      ctx.beginPath();
      for (const seg of guides.previewSegments) {
        ctx.moveTo(seg.from[0], seg.from[1]);
        ctx.lineTo(seg.to[0], seg.to[1]);
      }
      ctx.stroke();
      ctx.setLineDash([]);
    }

    for (let i = 0; i < guides.vertices.length; i++) {
      const v = guides.vertices[i];
      ctx.fillStyle = i === 0 && guides.closingStart ? snapColor : '#ffffff';
      ctx.strokeStyle = handleColor;
      ctx.lineWidth = 2;
      ctx.beginPath();
      ctx.arc(v[0], v[1], handleRadius, 0, Math.PI * 2);
      ctx.fill();
      ctx.stroke();
    }

    if (guides.snapPoint) {
      ctx.strokeStyle = snapColor;
      ctx.lineWidth = 2;
      ctx.beginPath();
      ctx.arc(guides.snapPoint[0], guides.snapPoint[1], handleRadius + 4, 0, Math.PI * 2);
      ctx.stroke();
    }
  } finally {
    ctx.restore();
  }
}
