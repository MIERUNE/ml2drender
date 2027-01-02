import {
  FeatureSet,
  type Crs,
  type MapOverlay,
  type MapSnapshot,
  type PresentedMap,
  type ProjectedBatch,
  type ProjectedFeature,
  type StyleSpecification,
  type View,
} from '../../../packages/ml2drender/src/index.ts';
import type { CrsPoint, CrsTransform } from './crs.ts';
import {
  applyVertexMoves,
  parcelLabelPoint,
  type CommitResult,
  type ParcelRecord,
  type ParcelStore,
  type VertexMove,
  type VertexRef,
} from './store.ts';

export type ScreenPoint = readonly [x: number, y: number];

export interface SnapCandidate {
  readonly target: VertexRef;
  readonly xy: CrsPoint;
  readonly screen: ScreenPoint;
  readonly distancePx: number;
}

export interface ActiveDrag {
  readonly baseRevision: number;
  readonly grabbed: readonly VertexRef[];
  readonly originalXy: CrsPoint;
  readonly currentXy: CrsPoint;
  readonly snappedTo?: SnapCandidate;
}

/**
 * Lightweight editor-side spatial hash grid over application-owned CRS vertices.
 *
 * Lives outside the renderer: combined with `PresentedMap.crsToScreen` / `screenToCrs`,
 * it answers vertex hit and snap queries without adding editing APIs to the renderer.
 */
class VertexGrid {
  readonly #cellSize: number;
  readonly #cells = new Map<string, { ref: VertexRef; xy: CrsPoint }[]>();

  constructor(parcels: readonly ParcelRecord[], cellSize: number) {
    this.#cellSize = cellSize;
    for (const parcel of parcels) {
      for (let i = 0; i < parcel.ring.length; i++) {
        const xy = parcel.ring[i];
        const key = this.#key(Math.floor(xy[0] / cellSize), Math.floor(xy[1] / cellSize));
        let bucket = this.#cells.get(key);
        if (!bucket) {
          bucket = [];
          this.#cells.set(key, bucket);
        }
        bucket.push({ ref: { parcelId: parcel.id, vertexIndex: i }, xy });
      }
    }
  }

  #key(cx: number, cy: number): string {
    return `${cx},${cy}`;
  }

  /** Return all vertices whose cell intersects the CRS bbox of `[point ± radiusPx]`. */
  queryNearScreen(
    presented: PresentedMap,
    point: ScreenPoint,
    radiusPx: number,
  ): { ref: VertexRef; xy: CrsPoint }[] {
    const corners: ScreenPoint[] = [
      [point[0] - radiusPx, point[1] - radiusPx],
      [point[0] + radiusPx, point[1] - radiusPx],
      [point[0] + radiusPx, point[1] + radiusPx],
      [point[0] - radiusPx, point[1] + radiusPx],
    ];
    let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
    for (const c of corners) {
      const xy = presented.screenToCrs(c);
      if (!xy) return [];
      if (xy[0] < minX) minX = xy[0];
      if (xy[1] < minY) minY = xy[1];
      if (xy[0] > maxX) maxX = xy[0];
      if (xy[1] > maxY) maxY = xy[1];
    }
    const cx0 = Math.floor(minX / this.#cellSize);
    const cy0 = Math.floor(minY / this.#cellSize);
    const cx1 = Math.floor(maxX / this.#cellSize);
    const cy1 = Math.floor(maxY / this.#cellSize);
    const out: { ref: VertexRef; xy: CrsPoint }[] = [];
    for (let cy = cy0; cy <= cy1; cy++) {
      for (let cx = cx0; cx <= cx1; cx++) {
        const bucket = this.#cells.get(this.#key(cx, cy));
        if (bucket) out.push(...bucket);
      }
    }
    return out;
  }
}

/**
 * Editing library layer per ADR 0010.
 *
 * Uses only public entry points of `@ml2d/render`:
 * - Does not own source data or undo history (those live in `ParcelStore`).
 * - Owns drag state, shared-vertex discovery, snap rules, spatial candidate indexing,
 *   and editor handle overlays.
 * - Sends parcel polygons directly in EPSG:6677 `f64` metres via projected batches
 *   (no lng/lat round-trip or internal tiling). Only label points and handle overlays
 *   use GeoJSON until point/symbol batches land.
 */
export class ParcelEditor {
  readonly #store: ParcelStore;
  readonly #crs: Crs;
  readonly #transform: CrsTransform;
  #drag: ActiveDrag | undefined;
  #parcelFeatures: ProjectedFeature[];
  #parcelBatch: ProjectedBatch;
  #batchRevision = 1;
  #labelFeatures: FeatureSet;
  #renderedParcels: readonly ParcelRecord[];
  #gridRevision = -1;
  #vertexGrid: VertexGrid | undefined;

  constructor(store: ParcelStore, crs: Crs, transform: CrsTransform) {
    this.#store = store;
    this.#crs = crs;
    this.#transform = transform;
    this.#renderedParcels = store.parcels;
    this.#parcelFeatures = store.parcels.map(p => this.#toProjectedPolygon(p));
    this.#parcelBatch = { revision: this.#batchRevision, features: this.#parcelFeatures };
    this.#labelFeatures = this.#buildLabelFeatureSet(store.parcels);
  }

  get activeDrag(): ActiveDrag | undefined {
    return this.#drag;
  }

  /** Effective parcels currently displayed (preview during drag, committed otherwise). */
  effectiveParcels(): readonly ParcelRecord[] {
    if (!this.#drag) return this.#store.parcels;
    const moves: VertexMove[] = this.#drag.grabbed.map(ref => ({
      parcelId: ref.parcelId,
      vertexIndex: ref.vertexIndex,
      to: this.#drag!.currentXy,
    }));
    return applyVertexMoves(this.#store.parcels, moves);
  }

  /** Convert CSS screen pixels on a presented frame directly to CRS metres (zero Wasm calls). */
  screenToCrs(presented: PresentedMap, point: ScreenPoint): CrsPoint | null {
    return presented.screenToCrs(point);
  }

  /** Convert CRS metres directly to CSS screen pixels on a presented frame (zero Wasm calls). */
  crsToScreen(presented: PresentedMap, xy: CrsPoint): ScreenPoint | null {
    return presented.crsToScreen(xy);
  }

  #ensureGrid(): VertexGrid {
    if (!this.#vertexGrid || this.#gridRevision !== this.#store.revision) {
      // Choose a cell size roughly matching typical parcel spacing (25 m default).
      this.#vertexGrid = new VertexGrid(this.#store.parcels, 25);
      this.#gridRevision = this.#store.revision;
    }
    return this.#vertexGrid;
  }

  /**
   * Pick at `point` on the presented frame and start dragging all parcel vertices
   * coinciding with the nearest vertex within `hitRadiusPx`.
   */
  beginDrag(
    presented: PresentedMap,
    point: ScreenPoint,
    hitRadiusPx = 10,
  ): ActiveDrag | undefined {
    // 1. Query rendered projected batch vertices directly on the presented frame.
    const candidates = presented.nearestVertices(point, {
      radius: hitRadiusPx,
      sources: ['parcels'],
    });
    const nearest = candidates[0];
    if (!nearest) return undefined;
    const anchorXy: CrsPoint = [nearest.xy[0], nearest.xy[1]];

    // 2. Collect every parcel vertex that shares the exact same CRS corner.
    const grabbed: VertexRef[] = [];
    for (const candidate of candidates) {
      if (candidate.xy[0] === anchorXy[0] && candidate.xy[1] === anchorXy[1]) {
        grabbed.push({ parcelId: String(candidate.id), vertexIndex: candidate.vertex });
      }
    }
    this.#drag = {
      baseRevision: this.#store.revision,
      grabbed,
      originalXy: anchorXy,
      currentXy: anchorXy,
    };
    return this.#drag;
  }

  /**
   * Update the active drag toward `point` on the currently presented frame
   * (works even after panning mid-drag because coordinates are converted via `presented`).
   */
  moveDrag(
    presented: PresentedMap,
    point: ScreenPoint,
    snapRadiusPx = 12,
  ): ActiveDrag {
    if (!this.#drag) throw new Error('No active drag');
    const grabbedSet = new Set(this.#drag.grabbed.map(g => `${g.parcelId}:${g.vertexIndex}`));

    // Look for snap candidates via the editor-side spatial grid (zero renderer queries).
    let bestSnap: SnapCandidate | undefined;
    for (const { ref, xy } of this.#ensureGrid().queryNearScreen(presented, point, snapRadiusPx)) {
      if (grabbedSet.has(`${ref.parcelId}:${ref.vertexIndex}`)) continue;
      const sp = this.crsToScreen(presented, xy);
      if (!sp) continue;
      const d = Math.hypot(sp[0] - point[0], sp[1] - point[1]);
      if (d <= snapRadiusPx && (!bestSnap || d < bestSnap.distancePx)) {
        bestSnap = {
          target: ref,
          xy,
          screen: sp,
          distancePx: d,
        };
      }
    }

    const nextXy = bestSnap ? bestSnap.xy : this.screenToCrs(presented, point);
    if (!nextXy) throw new RangeError('Pointer fell outside the CRS domain');
    this.#drag = {
      ...this.#drag,
      currentXy: nextXy,
      snappedTo: bestSnap,
    };
    return this.#drag;
  }

  /** Cancel the active drag, restoring committed coordinates without touching history. */
  cancelDrag(): void {
    this.#drag = undefined;
  }

  /** Commit the active drag as one atomic transaction against `baseRevision`. */
  commitDrag(): CommitResult {
    if (!this.#drag) throw new Error('No active drag');
    const { baseRevision, grabbed, currentXy } = this.#drag;
    const moves: VertexMove[] = grabbed.map(ref => ({
      parcelId: ref.parcelId,
      vertexIndex: ref.vertexIndex,
      to: currentXy,
    }));
    const result = this.#store.commitVertexMoves(baseRevision, moves);
    this.#drag = undefined;
    return result;
  }

  /** Build the declarative `MapSnapshot` for `MapSession.submit`. */
  buildSnapshot(view: View): MapSnapshot {
    const effective = this.effectiveParcels();
    this.#syncFeatures(effective);
    const style = buildParcelStyle(EMPTY_COLLECTION, this.#labelFeatures.data);
    const overlays = this.#buildHandleOverlay();
    return {
      style,
      crs: this.#crs,
      batches: { parcels: this.#parcelBatch },
      view,
      ...(overlays.length > 0 ? { overlays } : {}),
    };
  }

  /** Build a plain style (empty parcel GeoJSON source + labels) for independent CPU print export. */
  buildCommittedStyle(): StyleSpecification {
    const labels = this.#buildLabelFeatureSet(this.#store.parcels);
    return buildParcelStyle(EMPTY_COLLECTION, labels.data);
  }

  /** Build the committed EPSG:6677 `f64` parcel batch for direct CPU print export. */
  buildCommittedBatch(): ProjectedBatch {
    return {
      revision: this.#store.revision,
      features: this.#store.parcels.map(p => this.#toProjectedPolygon(p)),
    };
  }

  #syncFeatures(nextParcels: readonly ParcelRecord[]): void {
    if (nextParcels === this.#renderedParcels) return;
    const prevById = new Map(this.#renderedParcels.map((p, i) => [p.id, { parcel: p, index: i }]));
    const nextFeatures = new Array<ProjectedFeature>(nextParcels.length);
    let parcelsChanged = nextParcels.length !== this.#renderedParcels.length;
    let labels = this.#labelFeatures;
    for (let i = 0; i < nextParcels.length; i++) {
      const parcel = nextParcels[i];
      const prev = prevById.get(parcel.id);
      if (prev && sameParcel(prev.parcel, parcel)) {
        nextFeatures[i] = this.#parcelFeatures[prev.index];
        if (prev.index !== i) parcelsChanged = true;
      } else {
        parcelsChanged = true;
        nextFeatures[i] = this.#toProjectedPolygon(parcel);
        labels = labels.update(parcel.id, this.#toLabelFeature(parcel));
      }
    }
    if (parcelsChanged) {
      const baseRevision = this.#batchRevision;
      this.#batchRevision += 1;
      this.#parcelFeatures = nextFeatures;
      this.#parcelBatch = {
        revision: this.#batchRevision,
        baseRevision,
        features: nextFeatures,
      };
    }
    this.#labelFeatures = labels;
    this.#renderedParcels = nextParcels;
  }

  #buildLabelFeatureSet(parcels: readonly ParcelRecord[]): FeatureSet {
    return FeatureSet.from(parcels.map(p => this.#toLabelFeature(p)));
  }

  #toProjectedPolygon(parcel: ParcelRecord): ProjectedFeature {
    const coords = [...parcel.ring, parcel.ring[0]];
    return {
      type: 'Feature',
      id: parcel.id,
      properties: { chiban: parcel.chiban },
      geometry: { type: 'Polygon', coordinates: [coords] },
    };
  }

  #toLabelFeature(parcel: ParcelRecord) {
    const center = parcelLabelPoint(parcel.ring);
    return {
      type: 'Feature' as const,
      id: parcel.id,
      properties: { chiban: parcel.chiban },
      geometry: { type: 'Point' as const, coordinates: [...this.#transform.crsToLngLat(center)] },
    };
  }

  #buildHandleOverlay(): MapOverlay[] {
    if (!this.#drag) return [];
    const features: {
      type: 'Feature';
      id: string;
      properties: { kind: string };
      geometry: { type: 'Point'; coordinates: number[] };
    }[] = [
      {
        type: 'Feature',
        id: 'drag-handle',
        properties: { kind: this.#drag.snappedTo ? 'snapped' : 'active' },
        geometry: {
          type: 'Point',
          coordinates: [...this.#transform.crsToLngLat(this.#drag.currentXy)],
        },
      },
    ];
    if (this.#drag.snappedTo) {
      features.push({
        type: 'Feature',
        id: 'snap-ring',
        properties: { kind: 'snap-target' },
        geometry: {
          type: 'Point',
          coordinates: [...this.#transform.crsToLngLat(this.#drag.snappedTo.xy)],
        },
      });
    }
    return [
      {
        scope: 'editor-handles',
        style: {
          sources: {
            handles: {
              type: 'geojson',
              data: { type: 'FeatureCollection', features },
            },
          },
          layers: [
            {
              id: 'handle-dot',
              type: 'circle',
              source: 'handles',
              paint: {
                'circle-radius': ['match', ['get', 'kind'], 'snapped', 7, 'snap-target', 10, 6],
                'circle-color': ['match', ['get', 'kind'], 'snapped', '#16a34a', 'snap-target', 'rgba(22,163,74,0.2)', '#2563eb'],
                'circle-stroke-width': 2,
                'circle-stroke-color': '#ffffff',
              },
            },
          ],
        },
      },
    ];
  }
}

const EMPTY_COLLECTION = Object.freeze({
  type: 'FeatureCollection' as const,
  features: Object.freeze([] as never[]),
});

function sameParcel(a: ParcelRecord, b: ParcelRecord): boolean {
  if (a === b) return true;
  if (a.id !== b.id || a.chiban !== b.chiban || a.ring.length !== b.ring.length) return false;
  for (let i = 0; i < a.ring.length; i++) {
    if (!Object.is(a.ring[i][0], b.ring[i][0]) || !Object.is(a.ring[i][1], b.ring[i][1])) return false;
  }
  return true;
}

export function buildParcelStyle(
  parcelData: Extract<StyleSpecification['sources'][string], { type: 'geojson' }>['data'],
  labelData: Extract<StyleSpecification['sources'][string], { type: 'geojson' }>['data'],
): StyleSpecification {
  return {
    version: 8,
    glyphs: '{fontstack}/{range}.pbf',
    sources: {
      parcels: { type: 'geojson', data: parcelData, maxzoom: 18 },
      labels: { type: 'geojson', data: labelData, maxzoom: 18 },
    },
    layers: [
      {
        id: 'paper-bg',
        type: 'background',
        paint: { 'background-color': '#f8fafc' },
      },
      {
        id: 'parcels-fill',
        type: 'fill',
        source: 'parcels',
        paint: {
          'fill-color': [
            'match',
            ['get', 'chiban'],
            '101-1', '#dbeafe',
            '102-1', '#fef3c7',
            '103-1', '#dcfce7',
            '#e2e8f0',
          ],
          'fill-opacity': 0.9,
        },
      },
      {
        id: 'parcels-outline',
        type: 'line',
        source: 'parcels',
        paint: {
          'line-color': '#1e293b',
          'line-width': 2,
        },
      },
      {
        id: 'parcels-labels',
        type: 'symbol',
        source: 'labels',
        layout: {
          'text-field': ['get', 'chiban'],
          'text-font': ['sans'],
          'text-size': 14,
          'text-allow-overlap': false,
        },
        paint: {
          'text-color': '#0f172a',
          'text-halo-color': '#ffffff',
          'text-halo-width': 1.5,
        },
      },
    ],
  };
}
