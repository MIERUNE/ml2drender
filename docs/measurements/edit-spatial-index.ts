// Editor-side vertex and edge spatial index benchmark & randomized parity check.
// Uses only public `@ml2drender/wasm` entry points (`CrsScreenTransform`, `createMapSession`, `MapRenderer`).
//
// Run:
//   node docs/measurements/edit-spatial-index.ts
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import epsg6677 from '../../crates/epsg/data/6677.json' with { type: 'json' };
import {
  createMapSession,
  MapRenderer,
  type Crs,
  type CrsScreenTransform,
  type StyleSpecification,
  type View,
} from '../../packages/ml2drender/src/index.ts';

type CrsPoint = readonly [east: number, north: number];
type ScreenPoint = readonly [x: number, y: number];

interface EditableFeature {
  readonly id: string;
  readonly closed: boolean;
  /** Mutable array of CRS [east, north] metres owned by the application. */
  coords: [number, number][];
}

interface VertexCandidate {
  readonly featureId: string;
  readonly vertexIndex: number;
  readonly xy: CrsPoint;
  readonly distancePx: number;
}

interface EdgeCandidate {
  readonly featureId: string;
  readonly edgeIndex: number;
  readonly t: number;
  readonly xy: CrsPoint;
  readonly distancePx: number;
}

interface SnapIndex {
  nearestVertices(
    transform: CrsScreenTransform,
    point: ScreenPoint,
    radiusPx: number,
    limit?: number,
  ): VertexCandidate[];
  nearestEdges(
    transform: CrsScreenTransform,
    point: ScreenPoint,
    radiusPx: number,
    limit?: number,
  ): EdgeCandidate[];
  updateVertex(featureId: string, vertexIndex: number, next: CrsPoint): void;
}

const EPS = 1e-9;

function compareVertices(a: VertexCandidate, b: VertexCandidate): number {
  const dd = a.distancePx - b.distancePx;
  if (Math.abs(dd) > EPS) return dd;
  if (a.featureId !== b.featureId) return a.featureId < b.featureId ? -1 : 1;
  return a.vertexIndex - b.vertexIndex;
}

function compareEdges(a: EdgeCandidate, b: EdgeCandidate): number {
  const dd = a.distancePx - b.distancePx;
  if (Math.abs(dd) > EPS) return dd;
  if (a.featureId !== b.featureId) return a.featureId < b.featureId ? -1 : 1;
  return a.edgeIndex - b.edgeIndex;
}

function edgeCount(f: EditableFeature): number {
  return f.closed ? f.coords.length : Math.max(0, f.coords.length - 1);
}

/** Exact closest point on a screen-space segment, returning t in [0, 1] and CSS px distance. */
function pointToSegmentScreen(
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

/** Convert a screen-space search box `[point ± radiusPx]` to a conservative CRS bbox (safe under any bearing). */
function screenBoxToCrsBbox(
  transform: CrsScreenTransform,
  point: ScreenPoint,
  radiusPx: number,
): [number, number, number, number] | null {
  const pad = radiusPx + 1e-6;
  const corners: ScreenPoint[] = [
    [point[0] - pad, point[1] - pad],
    [point[0] + pad, point[1] - pad],
    [point[0] + pad, point[1] + pad],
    [point[0] - pad, point[1] + pad],
  ];
  let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
  for (const c of corners) {
    const xy = transform.screenToCrs(c);
    if (!xy) return null;
    if (xy[0] < minX) minX = xy[0];
    if (xy[1] < minY) minY = xy[1];
    if (xy[0] > maxX) maxX = xy[0];
    if (xy[1] > maxY) maxY = xy[1];
  }
  return [minX, minY, maxX, maxY];
}

// ---------------------------------------------------------------------------
// 1. FullScanIndex (exact reference oracle)
// ---------------------------------------------------------------------------
class FullScanIndex implements SnapIndex {
  readonly #features: readonly EditableFeature[];
  readonly #byId: Map<string, EditableFeature>;

  constructor(features: readonly EditableFeature[]) {
    this.#features = features;
    this.#byId = new Map(features.map(f => [f.id, f]));
  }

  nearestVertices(transform: CrsScreenTransform, point: ScreenPoint, radiusPx: number, limit = 8): VertexCandidate[] {
    const out: VertexCandidate[] = [];
    for (const f of this.#features) {
      const coords = f.coords;
      for (let i = 0; i < coords.length; i++) {
        const sp = transform.crsToScreen(coords[i]);
        if (!sp) continue;
        const d = Math.hypot(sp[0] - point[0], sp[1] - point[1]);
        if (d <= radiusPx) {
          out.push({ featureId: f.id, vertexIndex: i, xy: [coords[i][0], coords[i][1]], distancePx: d });
        }
      }
    }
    out.sort(compareVertices);
    return out.length > limit ? out.slice(0, limit) : out;
  }

  nearestEdges(transform: CrsScreenTransform, point: ScreenPoint, radiusPx: number, limit = 8): EdgeCandidate[] {
    const out: EdgeCandidate[] = [];
    for (const f of this.#features) {
      const coords = f.coords;
      const n = edgeCount(f);
      for (let i = 0; i < n; i++) {
        const a = coords[i];
        const b = coords[(i + 1) % coords.length];
        const sa = transform.crsToScreen(a);
        const sb = transform.crsToScreen(b);
        if (!sa || !sb) continue;
        const { t, dist } = pointToSegmentScreen(point[0], point[1], sa[0], sa[1], sb[0], sb[1]);
        if (dist <= radiusPx) {
          out.push({
            featureId: f.id,
            edgeIndex: i,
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

  updateVertex(featureId: string, vertexIndex: number, next: CrsPoint): void {
    const f = this.#byId.get(featureId);
    if (f) f.coords[vertexIndex] = [next[0], next[1]];
  }
}

// ---------------------------------------------------------------------------
// 2. FeatureBboxGridIndex (naive per-feature bbox grid — fails on long coastlines)
// ---------------------------------------------------------------------------
class FeatureBboxGridIndex implements SnapIndex {
  readonly #features: readonly EditableFeature[];
  readonly #byId: Map<string, number>;
  readonly #cellSize: number;
  readonly #bboxes: Float64Array;
  readonly #cells = new Map<string, number[]>();
  readonly #overflow: number[] = [];
  readonly #seen: Uint32Array;
  #stamp = 1;

  constructor(features: readonly EditableFeature[], cellSize = 50) {
    this.#features = features;
    this.#byId = new Map(features.map((f, i) => [f.id, i]));
    this.#cellSize = cellSize;
    this.#bboxes = new Float64Array(features.length * 4);
    this.#seen = new Uint32Array(features.length);
    for (let i = 0; i < features.length; i++) {
      this.#insertFeature(i);
    }
  }

  #computeBbox(fi: number): [number, number, number, number] {
    const coords = this.#features[fi].coords;
    let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
    for (let i = 0; i < coords.length; i++) {
      const x = coords[i][0], y = coords[i][1];
      if (x < minX) minX = x;
      if (y < minY) minY = y;
      if (x > maxX) maxX = x;
      if (y > maxY) maxY = y;
    }
    const base = fi * 4;
    this.#bboxes[base] = minX;
    this.#bboxes[base + 1] = minY;
    this.#bboxes[base + 2] = maxX;
    this.#bboxes[base + 3] = maxY;
    return [minX, minY, maxX, maxY];
  }

  #insertFeature(fi: number): void {
    const [minX, minY, maxX, maxY] = this.#computeBbox(fi);
    const cx0 = Math.floor(minX / this.#cellSize);
    const cy0 = Math.floor(minY / this.#cellSize);
    const cx1 = Math.floor(maxX / this.#cellSize);
    const cy1 = Math.floor(maxY / this.#cellSize);
    const count = (cx1 - cx0 + 1) * (cy1 - cy0 + 1);
    if (count > 32) {
      this.#overflow.push(fi);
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
        bucket.push(fi);
      }
    }
  }

  #candidateFeatures(box: [number, number, number, number]): number[] {
    const stamp = ++this.#stamp;
    const [minX, minY, maxX, maxY] = box;
    const cx0 = Math.floor(minX / this.#cellSize);
    const cy0 = Math.floor(minY / this.#cellSize);
    const cx1 = Math.floor(maxX / this.#cellSize);
    const cy1 = Math.floor(maxY / this.#cellSize);
    const out: number[] = [];
    const visit = (fi: number) => {
      if (this.#seen[fi] === stamp) return;
      this.#seen[fi] = stamp;
      const b = fi * 4;
      if (this.#bboxes[b + 2] < minX || this.#bboxes[b] > maxX || this.#bboxes[b + 3] < minY || this.#bboxes[b + 1] > maxY) {
        return;
      }
      out.push(fi);
    };
    for (const fi of this.#overflow) visit(fi);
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

  nearestVertices(transform: CrsScreenTransform, point: ScreenPoint, radiusPx: number, limit = 8): VertexCandidate[] {
    const box = screenBoxToCrsBbox(transform, point, radiusPx);
    if (!box) return [];
    const out: VertexCandidate[] = [];
    for (const fi of this.#candidateFeatures(box)) {
      const f = this.#features[fi];
      for (let i = 0; i < f.coords.length; i++) {
        const sp = transform.crsToScreen(f.coords[i]);
        if (!sp) continue;
        const d = Math.hypot(sp[0] - point[0], sp[1] - point[1]);
        if (d <= radiusPx) out.push({ featureId: f.id, vertexIndex: i, xy: [f.coords[i][0], f.coords[i][1]], distancePx: d });
      }
    }
    out.sort(compareVertices);
    return out.length > limit ? out.slice(0, limit) : out;
  }

  nearestEdges(transform: CrsScreenTransform, point: ScreenPoint, radiusPx: number, limit = 8): EdgeCandidate[] {
    const box = screenBoxToCrsBbox(transform, point, radiusPx);
    if (!box) return [];
    const out: EdgeCandidate[] = [];
    for (const fi of this.#candidateFeatures(box)) {
      const f = this.#features[fi];
      const n = edgeCount(f);
      for (let i = 0; i < n; i++) {
        const a = f.coords[i];
        const b = f.coords[(i + 1) % f.coords.length];
        const sa = transform.crsToScreen(a);
        const sb = transform.crsToScreen(b);
        if (!sa || !sb) continue;
        const { t, dist } = pointToSegmentScreen(point[0], point[1], sa[0], sa[1], sb[0], sb[1]);
        if (dist <= radiusPx) {
          out.push({
            featureId: f.id,
            edgeIndex: i,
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

  updateVertex(featureId: string, vertexIndex: number, next: CrsPoint): void {
    const fi = this.#byId.get(featureId);
    if (fi === undefined) return;
    this.#features[fi].coords[vertexIndex] = [next[0], next[1]];
    // Naive grid must expand or rebuild; keep bbox conservative by expanding & adding new cells.
    this.#insertFeature(fi);
  }
}

// ---------------------------------------------------------------------------
// 3. ChunkedSpatialIndex (32-edge contiguous chunks + flat Float64Array bboxes
//    + grid with overflow for long segments + O(chunk) incremental vertex update)
// ---------------------------------------------------------------------------
const CHUNK_EDGES = 32;
const MAX_CELLS_PER_CHUNK = 16;

interface ChunkMeta {
  readonly featureIndex: number;
  readonly edgeStart: number;
  readonly edgeEnd: number;
  /** Stored cell range [cx0, cy0, cx1, cy1] or null when placed in overflow. */
  cellRange: [number, number, number, number] | null;
}

class ChunkedSpatialIndex implements SnapIndex {
  readonly #features: readonly EditableFeature[];
  readonly #byId: Map<string, number>;
  readonly #featureChunkStart: Int32Array;
  readonly #chunks: ChunkMeta[] = [];
  readonly #bboxes: Float64Array;
  readonly #cellSize: number;
  readonly #cells = new Map<string, number[]>();
  readonly #overflow = new Set<number>();
  readonly #seen: Uint32Array;
  #stamp = 1;

  constructor(features: readonly EditableFeature[], cellSize = 40) {
    this.#features = features;
    this.#byId = new Map(features.map((f, i) => [f.id, i]));
    this.#cellSize = cellSize;
    this.#featureChunkStart = new Int32Array(features.length);

    for (let fi = 0; fi < features.length; fi++) {
      this.#featureChunkStart[fi] = this.#chunks.length;
      const n = edgeCount(features[fi]);
      for (let start = 0; start < n; start += CHUNK_EDGES) {
        this.#chunks.push({
          featureIndex: fi,
          edgeStart: start,
          edgeEnd: Math.min(n, start + CHUNK_EDGES),
          cellRange: null,
        });
      }
    }

    this.#bboxes = new Float64Array(this.#chunks.length * 4);
    this.#seen = new Uint32Array(this.#chunks.length);
    for (let ci = 0; ci < this.#chunks.length; ci++) {
      this.#recomputeAndPlaceChunk(ci);
    }
  }

  get chunkCount(): number {
    return this.#chunks.length;
  }

  get overflowCount(): number {
    return this.#overflow.size;
  }

  #recomputeAndPlaceChunk(ci: number): void {
    const meta = this.#chunks[ci];
    const f = this.#features[meta.featureIndex];
    const coords = f.coords;
    const len = coords.length;
    let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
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

    // Remove previous placement.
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
    } else {
      this.#overflow.delete(ci);
    }

    // Insert new placement.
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

  #candidateChunks(box: [number, number, number, number]): number[] {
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

  nearestVertices(transform: CrsScreenTransform, point: ScreenPoint, radiusPx: number, limit = 8): VertexCandidate[] {
    const box = screenBoxToCrsBbox(transform, point, radiusPx);
    if (!box) return [];
    const chunks = this.#candidateChunks(box);
    const out: VertexCandidate[] = [];
    const seenVert = new Set<string>();
    for (let c = 0; c < chunks.length; c++) {
      const meta = this.#chunks[chunks[c]];
      const f = this.#features[meta.featureIndex];
      const coords = f.coords;
      const len = coords.length;
      // Each edge e covers vertex e and (e+1)%len; deduplicate boundary vertices between adjacent chunks.
      for (let e = meta.edgeStart; e <= meta.edgeEnd; e++) {
        if (e === meta.edgeEnd && f.closed && meta.edgeEnd === len) continue;
        const vi = e % len;
        if (e === meta.edgeStart || e === meta.edgeEnd) {
          const vk = `${meta.featureIndex}:${vi}`;
          if (seenVert.has(vk)) continue;
          seenVert.add(vk);
        }
        const xy = coords[vi];
        if (xy[0] < box[0] || xy[0] > box[2] || xy[1] < box[1] || xy[1] > box[3]) continue;
        const sp = transform.crsToScreen(xy);
        if (!sp) continue;
        const d = Math.hypot(sp[0] - point[0], sp[1] - point[1]);
        if (d <= radiusPx) {
          out.push({ featureId: f.id, vertexIndex: vi, xy: [xy[0], xy[1]], distancePx: d });
        }
      }
    }
    out.sort(compareVertices);
    return out.length > limit ? out.slice(0, limit) : out;
  }

  nearestEdges(transform: CrsScreenTransform, point: ScreenPoint, radiusPx: number, limit = 8): EdgeCandidate[] {
    const box = screenBoxToCrsBbox(transform, point, radiusPx);
    if (!box) return [];
    const chunks = this.#candidateChunks(box);
    const out: EdgeCandidate[] = [];
    const [minX, minY, maxX, maxY] = box;
    for (let c = 0; c < chunks.length; c++) {
      const meta = this.#chunks[chunks[c]];
      const f = this.#features[meta.featureIndex];
      const coords = f.coords;
      const len = coords.length;
      for (let e = meta.edgeStart; e < meta.edgeEnd; e++) {
        const a = coords[e];
        const b = coords[(e + 1) % len];
        // Quick segment bbox reject in CRS space.
        if (Math.max(a[0], b[0]) < minX || Math.min(a[0], b[0]) > maxX || Math.max(a[1], b[1]) < minY || Math.min(a[1], b[1]) > maxY) {
          continue;
        }
        const sa = transform.crsToScreen(a);
        const sb = transform.crsToScreen(b);
        if (!sa || !sb) continue;
        const { t, dist } = pointToSegmentScreen(point[0], point[1], sa[0], sa[1], sb[0], sb[1]);
        if (dist <= radiusPx) {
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

  updateVertex(featureId: string, vertexIndex: number, next: CrsPoint): void {
    const fi = this.#byId.get(featureId);
    if (fi === undefined) return;
    const f = this.#features[fi];
    f.coords[vertexIndex] = [next[0], next[1]];
    const n = edgeCount(f);
    const startChunk = this.#featureChunkStart[fi];
    // At most two edges touch vertexIndex: edge (vertexIndex - 1) and edge (vertexIndex).
    const affected = new Set<number>();
    if (vertexIndex < n) affected.add(startChunk + Math.floor(vertexIndex / CHUNK_EDGES));
    const prevEdge = vertexIndex > 0 ? vertexIndex - 1 : (f.closed ? n - 1 : -1);
    if (prevEdge >= 0) affected.add(startChunk + Math.floor(prevEdge / CHUNK_EDGES));
    for (const ci of affected) {
      this.#recomputeAndPlaceChunk(ci);
    }
  }
}

// ---------------------------------------------------------------------------
// Synthetic GIS workloads in EPSG:6677 (Tokyo Zone IX metres)
// ---------------------------------------------------------------------------
function makeRng(seed: number) {
  let s = seed >>> 0;
  return () => {
    s = (Math.imul(s, 1664525) + 1013904223) >>> 0;
    return s / 0x100000000;
  };
}

function makeParcelsGrid(rows: number, cols: number): EditableFeature[] {
  const out: EditableFeature[] = [];
  const halfX = (cols * 10) / 2;
  const halfY = (rows * 10) / 2;
  for (let r = 0; r < rows; r++) {
    for (let c = 0; c < cols; c++) {
      const x0 = -6000 - halfX + c * 10;
      const y0 = -35000 - halfY + r * 10;
      out.push({
        id: `parcel-${r}-${c}`,
        closed: true,
        coords: [[x0, y0], [x0 + 10, y0], [x0 + 10, y0 + 10], [x0, y0 + 10]],
      });
    }
  }
  return out;
}

/** Single dense meandering coastline (~25 km, 0.5 m vertex spacing). */
function makeCoastline(vertexCount: number, seed = 42): EditableFeature {
  const rand = makeRng(seed);
  const coords: [number, number][] = [];
  let x = -6500;
  let y = -35000;
  for (let i = 0; i < vertexCount; i++) {
    coords.push([x, y]);
    const angle = Math.sin(i * 0.002) * 1.1 + (rand() - 0.5) * 0.6;
    x += Math.cos(angle) * 0.5;
    y += Math.sin(angle) * 0.5;
  }
  return { id: 'coastline-0', closed: false, coords };
}

/** Dense irregular polygons (e.g. 200 administrative / complex cadastral polygons x 500 vertices). */
function makeComplexPolygons(count: number, verticesPerPolygon: number, seed = 99): EditableFeature[] {
  const rand = makeRng(seed);
  const cols = Math.ceil(Math.sqrt(count));
  const out: EditableFeature[] = [];
  for (let p = 0; p < count; p++) {
    const gx = p % cols;
    const gy = Math.floor(p / cols);
    const cx = -6500 + gx * 80;
    const cy = -35500 + gy * 80;
    const coords: [number, number][] = [];
    for (let i = 0; i < verticesPerPolygon; i++) {
      const a = (i / verticesPerPolygon) * Math.PI * 2;
      const r = 30 + Math.sin(a * 7 + p) * 4 + (rand() - 0.5) * 1.5;
      coords.push([cx + Math.cos(a) * r, cy + Math.sin(a) * r]);
    }
    out.push({ id: `complex-${p}`, closed: true, coords });
  }
  return out;
}

/** Long straight road segments (500 m each) to test mixed-scale resistance against cell explosion. */
function makeLongRoads(count: number): EditableFeature[] {
  const out: EditableFeature[] = [];
  for (let i = 0; i < count; i++) {
    const y = -35500 + i * 10;
    out.push({
      id: `road-${i}`,
      closed: false,
      coords: [[-6500, y], [-6000, y + 40], [-5500, y - 20]],
    });
  }
  return out;
}

function cloneFeatures(src: readonly EditableFeature[]): EditableFeature[] {
  return src.map(f => ({ id: f.id, closed: f.closed, coords: f.coords.map(c => [c[0], c[1]]) }));
}

function median(values: readonly number[]): number {
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 1 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}

function round(v: number, digits = 3): number {
  return Number(v.toFixed(digits));
}

// ---------------------------------------------------------------------------
// Real `PresentedMap` setup using EPSG:6677 (`crsToScreen` / `screenToCrs`)
// ---------------------------------------------------------------------------
const wasm = await WebAssembly.compile(
  readFileSync(new URL('../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)),
);
const crs: Crs = {
  name: 'EPSG:6677',
  projjson: epsg6677,
  tileMatrixSet: { origin: [-100_000, 100_000], extentAtZoom0: 262_144 },
};
const emptyStyle: StyleSpecification = { version: 8, sources: {}, layers: [] };
const helper = await MapRenderer.init(emptyStyle, { wasm, cache: { ttlMs: 0 } });
const proj = helper.projected(crs);
const session = createMapSession({ wasm, progressive: false });

async function presentedFor(centerCrs: CrsPoint, zoom: number, bearing: number, pixelRatio: number) {
  const center = proj.unproject([centerCrs[0], centerCrs[1]])!;
  const view: View = { center, zoom, bearing, width: 800, height: 600, pixelRatio };
  const out = await session.submit({ style: emptyStyle, crs, view });
  assert.equal(out.status, 'applied');
  const frame = (await session.render())!;
  assert.equal(session.presentFrame(frame, () => {}), true);
  return session.presented.getSnapshot()!;
}

try {
  // --- Part A: Randomized parity checks (bearing, fractional pixelRatio, edits) ---
  const parityBase = [
    ...makeParcelsGrid(8, 8),
    makeCoastline(2_000, 7),
    ...makeLongRoads(10),
  ];
  const full = new FullScanIndex(cloneFeatures(parityBase));
  const chunked = new ChunkedSpatialIndex(cloneFeatures(parityBase), 40);
  const rand = makeRng(2027);

  const testViews: [CrsPoint, number, number, number][] = [
    [[-6000, -35000], 11.8, 0, 1],
    [[-6015, -34990], 12.2, 37, 1.25],
    [[-6450, -35000], 13.0, 143, 1.5],
    [[-6200, -35010], 11.0, 270, 2],
  ];

  for (const [center, zoom, bearing, pr] of testViews) {
    const presented = await presentedFor(center, zoom, bearing, pr);
    for (let q = 0; q < 20; q++) {
      const pt: ScreenPoint = [rand() * 800, rand() * 600];
      const radius = q % 2 === 0 ? 10 : 20;
      const fv = full.nearestVertices(presented, pt, radius, 8);
      const cv = chunked.nearestVertices(presented, pt, radius, 8);
      assert.deepEqual(
        cv.map(v => [v.featureId, v.vertexIndex, v.xy]),
        fv.map(v => [v.featureId, v.vertexIndex, v.xy]),
        `Vertex parity mismatch at bearing=${bearing}, pt=${JSON.stringify(pt)}`,
      );
      const fe = full.nearestEdges(presented, pt, radius, 8);
      const ce = chunked.nearestEdges(presented, pt, radius, 8);
      assert.deepEqual(
        ce.map(e => [e.featureId, e.edgeIndex, Number(e.t.toFixed(9))]),
        fe.map(e => [e.featureId, e.edgeIndex, Number(e.t.toFixed(9))]),
        `Edge parity mismatch at bearing=${bearing}, pt=${JSON.stringify(pt)}`,
      );
    }
  }

  // Incremental vertex edit parity check on coastline + shared parcel corner.
  const movedXy: CrsPoint = [-6412.75, -34988.25];
  full.updateVertex('coastline-0', 512, movedXy);
  chunked.updateVertex('coastline-0', 512, movedXy);
  full.updateVertex('parcel-4-4', 1, [-5992.5, -34993.25]);
  chunked.updateVertex('parcel-4-4', 1, [-5992.5, -34993.25]);

  const editPresented = await presentedFor(movedXy, 12.5, 23, 1.25);
  const movedScreen = editPresented.crsToScreen(movedXy)!;
  assert.deepEqual(
    chunked.nearestVertices(editPresented, [movedScreen[0] + 2, movedScreen[1] - 1], 14, 8),
    full.nearestVertices(editPresented, [movedScreen[0] + 2, movedScreen[1] - 1], 14, 8),
    'Vertex parity after incremental update',
  );
  assert.deepEqual(
    chunked.nearestEdges(editPresented, [movedScreen[0] + 2, movedScreen[1] - 1], 14, 8),
    full.nearestEdges(editPresented, [movedScreen[0] + 2, movedScreen[1] - 1], 14, 8),
    'Edge parity after incremental update',
  );

  // --- Part B: 4-workload comparison (FullScan vs FeatureBboxGrid vs ChunkedSpatialIndex) ---
  const workloads: {
    name: string;
    center: CrsPoint;
    editTarget: [string, number];
    build: () => EditableFeature[];
  }[] = [
    {
      name: 'parcels-10k (10,000 x 4v)',
      center: [-6000, -35000],
      editTarget: ['parcel-50-50', 1],
      build: () => makeParcelsGrid(100, 100),
    },
    {
      name: 'coastline-50k (1 x 50,000v)',
      center: [-6420, -35000],
      editTarget: ['coastline-0', 1000],
      build: () => [makeCoastline(50_000, 42)],
    },
    {
      name: 'complex-200x500 (100,000v)',
      center: [-6020, -35020],
      editTarget: ['complex-90', 120],
      build: () => makeComplexPolygons(200, 500, 99),
    },
    {
      name: 'mixed-scale-90k (10k parcels + 50k coast + 100 long roads)',
      center: [-6420, -35000],
      editTarget: ['coastline-0', 1000],
      build: () => [...makeParcelsGrid(100, 100), makeCoastline(50_000, 42), ...makeLongRoads(100)],
    },
  ];

  const report = [];
  for (const w of workloads) {
    const base = w.build();
    const totalVertices = base.reduce((acc, f) => acc + f.coords.length, 0);
    const totalEdges = base.reduce((acc, f) => acc + edgeCount(f), 0);
    const presented = await presentedFor(w.center, 12.2, 19, 1.25);

    const queryPts: ScreenPoint[] = [];
    const qRand = makeRng(777);
    // Sample pointers right next to real visible vertices/edges so every query actually exercises
    // the spatial index under realistic snapping (avoiding empty-space early exits).
    const onScreenAnchors: ScreenPoint[] = [];
    for (const f of base) {
      const step = Math.max(1, Math.floor(f.coords.length / 400));
      for (let i = 0; i < f.coords.length; i += step) {
        const sp = presented.crsToScreen(f.coords[i]);
        if (sp && sp[0] >= 40 && sp[0] <= 760 && sp[1] >= 40 && sp[1] <= 560) {
          onScreenAnchors.push(sp);
        }
      }
    }
    assert.ok(onScreenAnchors.length > 0, `No on-screen anchors for ${w.name}`);
    for (let i = 0; i < 31; i++) {
      const anchor = onScreenAnchors[Math.floor(qRand() * onScreenAnchors.length)];
      queryPts.push([anchor[0] + (qRand() - 0.5) * 6, anchor[1] + (qRand() - 0.5) * 6]);
    }

    const measureImpl = (
      name: string,
      construct: (feats: EditableFeature[]) => SnapIndex,
      runs: number,
    ) => {
      const feats = cloneFeatures(base);
      const t0 = performance.now();
      const idx = construct(feats);
      const buildMs = performance.now() - t0;

      // Warmup
      idx.nearestVertices(presented, queryPts[0], 12, 8);
      idx.nearestEdges(presented, queryPts[0], 12, 8);

      const vTimes: number[] = [];
      const eTimes: number[] = [];
      let vHits = 0;
      let eHits = 0;
      for (let i = 0; i < runs; i++) {
        const pt = queryPts[i % queryPts.length];
        let s = performance.now();
        vHits += idx.nearestVertices(presented, pt, 12, 8).length;
        vTimes.push(performance.now() - s);
        s = performance.now();
        eHits += idx.nearestEdges(presented, pt, 12, 8).length;
        eTimes.push(performance.now() - s);
      }
      assert.ok(vHits > 0 && eHits > 0, `Expected real hits for ${w.name} (${name})`);

      const [editId, editVert] = w.editTarget;
      const targetFeat = feats.find(f => f.id === editId)!;
      const orig = [...targetFeat.coords[editVert]] as const;
      const uTimes: number[] = [];
      for (let i = 0; i < 15; i++) {
        const s = performance.now();
        idx.updateVertex(editId, editVert, [orig[0] + (i + 1) * 0.1, orig[1] - (i + 1) * 0.1]);
        uTimes.push(performance.now() - s);
      }

      return {
        index: name,
        buildMs: round(buildMs, 2),
        vertexMedianMs: round(median(vTimes), 3),
        edgeMedianMs: round(median(eTimes), 3),
        avgVertexHits: round(vHits / runs, 1),
        avgEdgeHits: round(eHits / runs, 1),
        updateVertexMedianMs: round(median(uTimes), 4),
        runs,
        ...(idx instanceof ChunkedSpatialIndex
          ? { chunks: idx.chunkCount, overflowChunks: idx.overflowCount }
          : {}),
      };
    };

    const fullRes = measureImpl('FullScan', f => new FullScanIndex(f), 9);
    const featRes = measureImpl('FeatureBboxGrid', f => new FeatureBboxGridIndex(f, 50), 15);
    const chunkRes = measureImpl('ChunkedSpatialIndex', f => new ChunkedSpatialIndex(f, 40), 31);

    report.push({
      workload: w.name,
      features: base.length,
      vertices: totalVertices,
      edges: totalEdges,
      results: [fullRes, featRes, chunkRes],
    });
  }

  console.log('PASS: randomized vertex/edge parity + incremental update parity');
  console.log(JSON.stringify(report, null, 2));
} finally {
  session.dispose();
  helper.dispose();
}
