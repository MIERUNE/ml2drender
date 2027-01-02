import type {
  CandidateQueryOptions,
  CrsPoint,
  EdgeCandidate,
  EditableFeature,
  PresentedCrsFrame,
  ScreenPoint,
  VertexCandidate,
  VertexRef,
} from './types.ts';

const CHUNK_EDGES = 32;
const MAX_CELLS_PER_CHUNK = 16;
const DIST_EPS = 1e-9;

interface StoredFeature {
  readonly id: string;
  readonly closed: boolean;
  coords: [number, number][];
  removed: boolean;
  chunkIndices: number[];
}

interface ChunkMeta {
  readonly featureIndex: number;
  /** First edge index in the feature (or 0 for a single-point feature). */
  readonly edgeStart: number;
  /** Exclusive end edge index (0 for a single-point feature). */
  readonly edgeEnd: number;
  readonly isPoint: boolean;
  removed: boolean;
  /** Stored cell range [cx0, cy0, cx1, cy1] or null when placed in overflow. */
  cellRange: [number, number, number, number] | null;
}

export interface SpatialIndexOptions {
  /** Hash grid cell size in CRS units (e.g. metres). Default: 40. */
  readonly cellSize?: number;
}

export function vertexKey(featureId: string, vertexIndex: number): string {
  return `${featureId}:${vertexIndex}`;
}

export function edgeKey(featureId: string, edgeIndex: number): string {
  return `${featureId}:${edgeIndex}`;
}

function edgeCountOf(closed: boolean, coordCount: number): number {
  if (coordCount < 2) return 0;
  return closed ? coordCount : coordCount - 1;
}

function compareVertices(a: VertexCandidate, b: VertexCandidate): number {
  const dd = a.distancePx - b.distancePx;
  if (Math.abs(dd) > DIST_EPS) return dd;
  if (a.featureId !== b.featureId) return a.featureId < b.featureId ? -1 : 1;
  return a.vertexIndex - b.vertexIndex;
}

function compareEdges(a: EdgeCandidate, b: EdgeCandidate): number {
  const dd = a.distancePx - b.distancePx;
  if (Math.abs(dd) > DIST_EPS) return dd;
  if (a.featureId !== b.featureId) return a.featureId < b.featureId ? -1 : 1;
  return a.edgeIndex - b.edgeIndex;
}

/** Exact closest point on a screen-space segment, returning `t` in `[0, 1]` and CSS px distance. */
export function pointToSegmentScreen(
  px: number,
  py: number,
  ax: number,
  ay: number,
  bx: number,
  by: number,
): { t: number; dist: number } {
  const dx = bx - ax;
  const dy = by - ay;
  const len2 = dx * dx + dy * dy;
  let t = 0;
  if (len2 > 0) {
    t = ((px - ax) * dx + (py - ay) * dy) / len2;
    if (t < 0) t = 0;
    else if (t > 1) t = 1;
  }
  const cx = ax + t * dx;
  const cy = ay + t * dy;
  return { t, dist: Math.hypot(px - cx, py - cy) };
}

/** Convert `[point ± radiusPx]` to a conservative CRS bbox (safe under any bearing and fractional pixelRatio). */
export function screenBoxToCrsBbox(
  frame: PresentedCrsFrame,
  point: ScreenPoint,
  radiusPx: number,
): [minX: number, minY: number, maxX: number, maxY: number] | null {
  if (!(radiusPx >= 0) || !Number.isFinite(radiusPx)) return null;
  const pad = radiusPx + 1e-6;
  const corners: ScreenPoint[] = [
    [point[0] - pad, point[1] - pad],
    [point[0] + pad, point[1] - pad],
    [point[0] + pad, point[1] + pad],
    [point[0] - pad, point[1] + pad],
  ];
  let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
  for (const c of corners) {
    const xy = frame.screenToCrs(c);
    if (!xy) return null;
    if (xy[0] < minX) minX = xy[0];
    if (xy[1] < minY) minY = xy[1];
    if (xy[0] > maxX) maxX = xy[0];
    if (xy[1] > maxY) maxY = xy[1];
  }
  return [minX, minY, maxX, maxY];
}

/**
 * Editor-side chunked spatial index over application-owned CRS coordinates.
 *
 * Splits each feature into contiguous 32-edge chunks stored in a flat `Float64Array`
 * bbox array with a spatial hash grid and overflow set for long segments. Supports:
 * - Fast vertex and edge candidate queries via `PresentedMap.crsToScreen` / `screenToCrs`
 * - O(cell) shared-vertex discovery (`findSharedVertices`)
 * - O(chunk) incremental single-vertex updates without rebuilding the index
 */
export class ChunkedSpatialIndex {
  readonly #cellSize: number;
  readonly #features: StoredFeature[] = [];
  readonly #byId = new Map<string, number>();
  readonly #chunks: ChunkMeta[] = [];
  #bboxes = new Float64Array(0);
  #seen = new Uint32Array(0);
  readonly #cells = new Map<string, number[]>();
  readonly #overflow = new Set<number>();
  #stamp = 1;

  constructor(features: readonly EditableFeature[] = [], options: SpatialIndexOptions = {}) {
    const cellSize = options.cellSize ?? 40;
    if (!(cellSize > 0) || !Number.isFinite(cellSize)) {
      throw new RangeError('cellSize must be a positive finite number');
    }
    this.#cellSize = cellSize;
    for (const f of features) {
      this.upsertFeature(f);
    }
  }

  get chunkCount(): number {
    return this.#chunks.length;
  }

  get overflowCount(): number {
    return this.#overflow.size;
  }

  /** Read a feature's current CRS geometry by ID. */
  getFeature(featureId: string): EditableFeature | undefined {
    const fi = this.#byId.get(featureId);
    if (fi === undefined) return undefined;
    const f = this.#features[fi];
    if (f.removed) return undefined;
    return { id: f.id, closed: f.closed, coords: f.coords };
  }

  /** Insert or replace a feature by ID. */
  upsertFeature(feature: EditableFeature): void {
    if (this.#byId.has(feature.id)) {
      this.removeFeature(feature.id);
    }
    const fi = this.#features.length;
    const coords = feature.coords.map(p => [p[0], p[1]] as [number, number]);
    const stored: StoredFeature = {
      id: feature.id,
      closed: feature.closed,
      coords,
      removed: false,
      chunkIndices: [],
    };
    this.#features.push(stored);
    this.#byId.set(feature.id, fi);

    const n = edgeCountOf(feature.closed, coords.length);
    if (coords.length === 1) {
      const ci = this.#allocateChunk({
        featureIndex: fi,
        edgeStart: 0,
        edgeEnd: 0,
        isPoint: true,
        removed: false,
        cellRange: null,
      });
      stored.chunkIndices.push(ci);
      this.#recomputeAndPlaceChunk(ci);
      return;
    }

    for (let start = 0; start < n; start += CHUNK_EDGES) {
      const ci = this.#allocateChunk({
        featureIndex: fi,
        edgeStart: start,
        edgeEnd: Math.min(n, start + CHUNK_EDGES),
        isPoint: false,
        removed: false,
        cellRange: null,
      });
      stored.chunkIndices.push(ci);
      this.#recomputeAndPlaceChunk(ci);
    }
  }

  /** Remove a feature by ID. */
  removeFeature(featureId: string): boolean {
    const fi = this.#byId.get(featureId);
    if (fi === undefined) return false;
    const stored = this.#features[fi];
    stored.removed = true;
    this.#byId.delete(featureId);
    for (const ci of stored.chunkIndices) {
      const meta = this.#chunks[ci];
      this.#removeChunkPlacement(ci, meta);
      meta.removed = true;
    }
    stored.chunkIndices = [];
    return true;
  }

  /** Incrementally move a single vertex and update only the 1–2 affected chunks. */
  updateVertex(featureId: string, vertexIndex: number, next: CrsPoint): void {
    const fi = this.#byId.get(featureId);
    if (fi === undefined) throw new RangeError(`Unknown feature ${featureId}`);
    const f = this.#features[fi];
    if (vertexIndex < 0 || vertexIndex >= f.coords.length) {
      throw new RangeError(`Vertex index ${vertexIndex} out of bounds for ${featureId}`);
    }
    f.coords[vertexIndex] = [next[0], next[1]];

    if (f.coords.length === 1) {
      if (f.chunkIndices.length > 0) this.#recomputeAndPlaceChunk(f.chunkIndices[0]);
      return;
    }

    const n = edgeCountOf(f.closed, f.coords.length);
    const affected = new Set<number>();
    if (vertexIndex < n) {
      affected.add(f.chunkIndices[Math.floor(vertexIndex / CHUNK_EDGES)]);
    }
    const prevEdge = vertexIndex > 0 ? vertexIndex - 1 : (f.closed ? n - 1 : -1);
    if (prevEdge >= 0) {
      affected.add(f.chunkIndices[Math.floor(prevEdge / CHUNK_EDGES)]);
    }
    for (const ci of affected) {
      this.#recomputeAndPlaceChunk(ci);
    }
  }

  /** Return every vertex across all indexed features whose CRS coordinates are bit-identical to `xy`. */
  findSharedVertices(xy: CrsPoint, filterFeature?: (featureId: string) => boolean): VertexRef[] {
    const chunks = this.#candidateChunks([xy[0], xy[1], xy[0], xy[1]]);
    const out: VertexRef[] = [];
    const seen = new Set<string>();
    for (const ci of chunks) {
      const meta = this.#chunks[ci];
      const f = this.#features[meta.featureIndex];
      if (f.removed || (filterFeature && !filterFeature(f.id))) continue;
      if (meta.isPoint) {
        const p = f.coords[0];
        if (Object.is(p[0], xy[0]) && Object.is(p[1], xy[1])) {
          const k = vertexKey(f.id, 0);
          if (!seen.has(k)) {
            seen.add(k);
            out.push({ featureId: f.id, vertexIndex: 0 });
          }
        }
        continue;
      }
      const len = f.coords.length;
      for (let e = meta.edgeStart; e <= meta.edgeEnd; e++) {
        if (e === meta.edgeEnd && f.closed && meta.edgeEnd === len) continue;
        const vi = e % len;
        const p = f.coords[vi];
        if (Object.is(p[0], xy[0]) && Object.is(p[1], xy[1])) {
          const k = vertexKey(f.id, vi);
          if (!seen.has(k)) {
            seen.add(k);
            out.push({ featureId: f.id, vertexIndex: vi });
          }
        }
      }
    }
    out.sort((a, b) => (a.featureId !== b.featureId ? (a.featureId < b.featureId ? -1 : 1) : a.vertexIndex - b.vertexIndex));
    return out;
  }

  /** Return the nearest vertices within `options.radiusPx` CSS pixels of `point`. */
  nearestVertices(
    frame: PresentedCrsFrame,
    point: ScreenPoint,
    options: CandidateQueryOptions,
  ): VertexCandidate[] {
    const limit = options.limit ?? 8;
    if (limit <= 0) return [];
    const box = screenBoxToCrsBbox(frame, point, options.radiusPx);
    if (!box) return [];

    const chunks = this.#candidateChunks(box);
    const out: VertexCandidate[] = [];
    const seenVert = new Set<string>();
    const [minX, minY, maxX, maxY] = box;

    for (let c = 0; c < chunks.length; c++) {
      const meta = this.#chunks[chunks[c]];
      const f = this.#features[meta.featureIndex];
      if (f.removed) continue;
      if (options.excludeFeatures?.has(f.id)) continue;
      if (options.filterFeature && !options.filterFeature(f.id)) continue;

      if (meta.isPoint) {
        if (options.excludeVertices?.has(vertexKey(f.id, 0))) continue;
        const xy = f.coords[0];
        if (xy[0] < minX || xy[0] > maxX || xy[1] < minY || xy[1] > maxY) continue;
        const sp = frame.crsToScreen(xy);
        if (!sp) continue;
        const d = Math.hypot(sp[0] - point[0], sp[1] - point[1]);
        if (d <= options.radiusPx) {
          out.push({ featureId: f.id, vertexIndex: 0, xy: [xy[0], xy[1]], distancePx: d });
        }
        continue;
      }

      const coords = f.coords;
      const len = coords.length;
      for (let e = meta.edgeStart; e <= meta.edgeEnd; e++) {
        if (e === meta.edgeEnd && f.closed && meta.edgeEnd === len) continue;
        const vi = e % len;
        if (e === meta.edgeStart || e === meta.edgeEnd) {
          const vk = `${meta.featureIndex}:${vi}`;
          if (seenVert.has(vk)) continue;
          seenVert.add(vk);
        }
        if (options.excludeVertices?.has(vertexKey(f.id, vi))) continue;
        const xy = coords[vi];
        if (xy[0] < minX || xy[0] > maxX || xy[1] < minY || xy[1] > maxY) continue;
        const sp = frame.crsToScreen(xy);
        if (!sp) continue;
        const d = Math.hypot(sp[0] - point[0], sp[1] - point[1]);
        if (d <= options.radiusPx) {
          out.push({ featureId: f.id, vertexIndex: vi, xy: [xy[0], xy[1]], distancePx: d });
        }
      }
    }

    out.sort(compareVertices);
    return out.length > limit ? out.slice(0, limit) : out;
  }

  /** Return the nearest edges within `options.radiusPx` CSS pixels of `point`. */
  nearestEdges(
    frame: PresentedCrsFrame,
    point: ScreenPoint,
    options: CandidateQueryOptions,
  ): EdgeCandidate[] {
    const limit = options.limit ?? 8;
    if (limit <= 0) return [];
    const box = screenBoxToCrsBbox(frame, point, options.radiusPx);
    if (!box) return [];

    const chunks = this.#candidateChunks(box);
    const out: EdgeCandidate[] = [];
    const [minX, minY, maxX, maxY] = box;

    for (let c = 0; c < chunks.length; c++) {
      const meta = this.#chunks[chunks[c]];
      if (meta.isPoint) continue;
      const f = this.#features[meta.featureIndex];
      if (f.removed) continue;
      if (options.excludeFeatures?.has(f.id)) continue;
      if (options.filterFeature && !options.filterFeature(f.id)) continue;

      const coords = f.coords;
      const len = coords.length;
      for (let e = meta.edgeStart; e < meta.edgeEnd; e++) {
        if (options.excludeEdges?.has(edgeKey(f.id, e))) continue;
        const a = coords[e];
        const b = coords[(e + 1) % len];
        if (Math.max(a[0], b[0]) < minX || Math.min(a[0], b[0]) > maxX || Math.max(a[1], b[1]) < minY || Math.min(a[1], b[1]) > maxY) {
          continue;
        }
        const sa = frame.crsToScreen(a);
        const sb = frame.crsToScreen(b);
        if (!sa || !sb) continue;
        const { t, dist } = pointToSegmentScreen(point[0], point[1], sa[0], sa[1], sb[0], sb[1]);
        if (dist <= options.radiusPx) {
          out.push({
            featureId: f.id,
            edgeIndex: e,
            t,
            xy: [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])],
            distancePx: dist,
          });
        }
      }
    }

    out.sort(compareEdges);
    return out.length > limit ? out.slice(0, limit) : out;
  }

  /** Return edge endpoints in CRS coordinates for a given feature and edge index. */
  getEdgeEndpoints(featureId: string, edgeIndex: number): readonly [CrsPoint, CrsPoint] | undefined {
    const fi = this.#byId.get(featureId);
    if (fi === undefined) return undefined;
    const f = this.#features[fi];
    if (f.removed) return undefined;
    const n = edgeCountOf(f.closed, f.coords.length);
    if (edgeIndex < 0 || edgeIndex >= n) return undefined;
    const a = f.coords[edgeIndex];
    const b = f.coords[(edgeIndex + 1) % f.coords.length];
    return [[a[0], a[1]], [b[0], b[1]]];
  }

  #allocateChunk(meta: ChunkMeta): number {
    const ci = this.#chunks.length;
    this.#chunks.push(meta);
    if (this.#chunks.length * 4 > this.#bboxes.length) {
      const nextCap = Math.max(64, this.#chunks.length * 2);
      const nextBboxes = new Float64Array(nextCap * 4);
      nextBboxes.set(this.#bboxes);
      this.#bboxes = nextBboxes;
      const nextSeen = new Uint32Array(nextCap);
      nextSeen.set(this.#seen);
      this.#seen = nextSeen;
    }
    return ci;
  }

  #removeChunkPlacement(ci: number, meta: ChunkMeta): void {
    const prev = meta.cellRange;
    if (prev) {
      for (let cy = prev[1]; cy <= prev[3]; cy++) {
        for (let cx = prev[0]; cx <= prev[2]; cx++) {
          const key = `${cx},${cy}`;
          const bucket = this.#cells.get(key);
          if (!bucket) continue;
          const idx = bucket.indexOf(ci);
          if (idx >= 0) {
            bucket[idx] = bucket[bucket.length - 1];
            bucket.pop();
            if (bucket.length === 0) this.#cells.delete(key);
          }
        }
      }
      meta.cellRange = null;
    } else {
      this.#overflow.delete(ci);
    }
  }

  #recomputeAndPlaceChunk(ci: number): void {
    const meta = this.#chunks[ci];
    const f = this.#features[meta.featureIndex];
    const coords = f.coords;
    let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
    if (meta.isPoint) {
      minX = maxX = coords[0][0];
      minY = maxY = coords[0][1];
    } else {
      const len = coords.length;
      for (let e = meta.edgeStart; e < meta.edgeEnd; e++) {
        const a = coords[e];
        const b = coords[(e + 1) % len];
        if (a[0] < minX) minX = a[0];
        if (a[1] < minY) minY = a[1];
        if (a[0] > maxX) maxX = a[0];
        if (a[1] > maxY) maxY = a[1];
        if (b[0] < minX) minX = b[0];
        if (b[1] < minY) minY = b[1];
        if (b[0] > maxX) maxX = b[0];
        if (b[1] > maxY) maxY = b[1];
      }
    }
    const base = ci * 4;
    this.#bboxes[base] = minX;
    this.#bboxes[base + 1] = minY;
    this.#bboxes[base + 2] = maxX;
    this.#bboxes[base + 3] = maxY;

    const cx0 = Math.floor(minX / this.#cellSize);
    const cy0 = Math.floor(minY / this.#cellSize);
    const cx1 = Math.floor(maxX / this.#cellSize);
    const cy1 = Math.floor(maxY / this.#cellSize);
    const span = (cx1 - cx0 + 1) * (cy1 - cy0 + 1);
    const nextRange: [number, number, number, number] | null =
      span <= MAX_CELLS_PER_CHUNK ? [cx0, cy0, cx1, cy1] : null;

    const prev = meta.cellRange;
    if (
      prev && nextRange &&
      prev[0] === nextRange[0] && prev[1] === nextRange[1] &&
      prev[2] === nextRange[2] && prev[3] === nextRange[3]
    ) {
      return;
    }

    this.#removeChunkPlacement(ci, meta);
    meta.cellRange = nextRange;
    if (!nextRange) {
      this.#overflow.add(ci);
      return;
    }
    for (let cy = cy0; cy <= cy1; cy++) {
      for (let cx = cx0; cx <= cx1; cx++) {
        const key = `${cx},${cy}`;
        let bucket = this.#cells.get(key);
        if (!bucket) {
          bucket = [];
          this.#cells.set(key, bucket);
        }
        bucket.push(ci);
      }
    }
  }

  #candidateChunks(box: readonly [number, number, number, number]): number[] {
    const stamp = ++this.#stamp;
    const [minX, minY, maxX, maxY] = box;
    const cx0 = Math.floor(minX / this.#cellSize);
    const cy0 = Math.floor(minY / this.#cellSize);
    const cx1 = Math.floor(maxX / this.#cellSize);
    const cy1 = Math.floor(maxY / this.#cellSize);
    const out: number[] = [];
    const visit = (ci: number) => {
      if (this.#seen[ci] === stamp) return;
      this.#seen[ci] = stamp;
      if (this.#chunks[ci].removed) return;
      const b = ci * 4;
      if (this.#bboxes[b + 2] < minX || this.#bboxes[b] > maxX || this.#bboxes[b + 3] < minY || this.#bboxes[b + 1] > maxY) {
        return;
      }
      out.push(ci);
    };
    for (const ci of this.#overflow) visit(ci);
    for (let cy = cy0; cy <= cy1; cy++) {
      for (let cx = cx0; cx <= cx1; cx++) {
        const bucket = this.#cells.get(`${cx},${cy}`);
        if (bucket) {
          for (let i = 0; i < bucket.length; i++) visit(bucket[i]);
        }
      }
    }
    return out;
  }
}
