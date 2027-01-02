export {
  ChunkedSpatialIndex,
  edgeKey,
  pointToSegmentScreen,
  screenBoxToCrsBbox,
  vertexKey,
  type SpatialIndexOptions,
} from './spatial-index.ts';
export { constrainOrthogonal, resolveSnap, type ResolvedPointer } from './snap.ts';
export { VertexDragController, type BeginDragOptions } from './drag.ts';
export {
  computeDragGuides,
  renderGuidesToCanvas2d,
  type Canvas2dLike,
  type GuideRenderOptions,
} from './guides.ts';
export type {
  ActiveVertexDrag,
  CandidateQueryOptions,
  CrsPoint,
  DragCommit,
  DragGuides,
  EdgeCandidate,
  EditableFeature,
  GuideSegment,
  PresentedCrsFrame,
  ScreenPoint,
  SnapChoice,
  SnapPolicy,
  VertexCandidate,
  VertexMove,
  VertexRef,
} from './types.ts';
