import type { ChunkedSpatialIndex } from './spatial-index.ts';
import type { ActiveVertexDrag, DragGuides, GuideSegment, PresentedCrsFrame } from './types.ts';

/**
 * Compute screen-space guide geometry (handle, origin, snap ring, rubber-band segments)
 * directly from the currently presented frame's `crsToScreen`.
 *
 * Call this in the same step that presents a new frame (and on pointer moves) so transient
 * handles and rubber bands stay aligned with the map during pans without waiting for a map redraw.
 */
export function computeDragGuides(
  index: ChunkedSpatialIndex,
  frame: PresentedCrsFrame,
  drag: ActiveVertexDrag,
): DragGuides {
  const handle = frame.crsToScreen(drag.currentXy);
  const origin = frame.crsToScreen(drag.originalXy);
  const snapPoint = drag.snap ? frame.crsToScreen(drag.snap.xy) : null;
  const rubberBands: GuideSegment[] = [];

  if (handle) {
    for (const ref of drag.grabbed) {
      const f = index.getFeature(ref.featureId);
      if (!f || f.coords.length < 2) continue;
      const len = f.coords.length;
      const prevIdx = ref.vertexIndex > 0 ? ref.vertexIndex - 1 : (f.closed ? len - 1 : -1);
      const nextIdx = ref.vertexIndex + 1 < len ? ref.vertexIndex + 1 : (f.closed ? 0 : -1);
      for (const adj of [prevIdx, nextIdx]) {
        if (adj < 0 || adj === ref.vertexIndex) continue;
        const adjScreen = frame.crsToScreen(f.coords[adj]);
        if (adjScreen) {
          rubberBands.push({ from: adjScreen, to: handle });
        }
      }
    }
  }

  return {
    handle,
    origin,
    snapPoint,
    snapKind: drag.snap?.kind,
    rubberBands,
  };
}

/** Minimal 2D canvas subset needed by `renderGuidesToCanvas2d`. */
export interface Canvas2dLike {
  save(): void;
  restore(): void;
  beginPath(): void;
  moveTo(x: number, y: number): void;
  lineTo(x: number, y: number): void;
  arc(x: number, y: number, radius: number, startAngle: number, endAngle: number): void;
  stroke(): void;
  fill(): void;
  setLineDash(segments: number[]): void;
  strokeStyle: string;
  fillStyle: string;
  lineWidth: number;
}

export interface GuideRenderOptions {
  readonly rubberBandColor?: string;
  readonly handleColor?: string;
  readonly snapColor?: string;
  readonly handleRadius?: number;
}

/** Draw transient drag guides onto an overlay 2D canvas in CSS pixel coordinates. */
export function renderGuidesToCanvas2d(
  ctx: Canvas2dLike,
  guides: DragGuides,
  options: GuideRenderOptions = {},
): void {
  const rubberBandColor = options.rubberBandColor ?? '#2563eb';
  const handleColor = options.handleColor ?? '#2563eb';
  const snapColor = options.snapColor ?? '#16a34a';
  const handleRadius = options.handleRadius ?? 6;

  ctx.save();
  try {
    if (guides.rubberBands.length > 0) {
      ctx.strokeStyle = rubberBandColor;
      ctx.lineWidth = 1.5;
      ctx.setLineDash([4, 4]);
      ctx.beginPath();
      for (const seg of guides.rubberBands) {
        ctx.moveTo(seg.from[0], seg.from[1]);
        ctx.lineTo(seg.to[0], seg.to[1]);
      }
      ctx.stroke();
      ctx.setLineDash([]);
    }

    if (guides.snapPoint) {
      ctx.strokeStyle = snapColor;
      ctx.lineWidth = 2;
      ctx.beginPath();
      ctx.arc(guides.snapPoint[0], guides.snapPoint[1], handleRadius + 4, 0, Math.PI * 2);
      ctx.stroke();
    }

    if (guides.handle) {
      ctx.fillStyle = guides.snapPoint ? snapColor : handleColor;
      ctx.strokeStyle = '#ffffff';
      ctx.lineWidth = 2;
      ctx.beginPath();
      ctx.arc(guides.handle[0], guides.handle[1], handleRadius, 0, Math.PI * 2);
      ctx.fill();
      ctx.stroke();
    }
  } finally {
    ctx.restore();
  }
}
