import type { CrsPoint } from './crs.ts';

/** One cadastral parcel owned by the application in EPSG:6677 metres. */
export interface ParcelRecord {
  readonly id: string;
  readonly chiban: string;
  /** Open ring of vertices in EPSG:6677 [east, north] metres (not repeated at the end). */
  readonly ring: readonly CrsPoint[];
}

export interface VertexRef {
  readonly parcelId: string;
  readonly vertexIndex: number;
}

export interface VertexMove {
  readonly parcelId: string;
  readonly vertexIndex: number;
  readonly to: CrsPoint;
}

export interface StoreSnapshot {
  readonly revision: number;
  readonly parcels: readonly ParcelRecord[];
}

export type CommitResult =
  | { readonly status: 'committed'; readonly revision: number }
  | { readonly status: 'stale'; readonly expectedRevision: number; readonly currentRevision: number };

/** Compute a simple polygon centroid in CRS metres for parcel label placement. */
export function parcelLabelPoint(ring: readonly CrsPoint[]): CrsPoint {
  let area2 = 0;
  let cx = 0;
  let cy = 0;
  for (let i = 0; i < ring.length; i++) {
    const [x0, y0] = ring[i];
    const [x1, y1] = ring[(i + 1) % ring.length];
    const cross = x0 * y1 - x1 * y0;
    area2 += cross;
    cx += (x0 + x1) * cross;
    cy += (y0 + y1) * cross;
  }
  if (Math.abs(area2) < 1e-9) {
    const sum = ring.reduce((acc, p) => [acc[0] + p[0], acc[1] + p[1]] as const, [0, 0] as const);
    return [sum[0] / ring.length, sum[1] / ring.length];
  }
  return [cx / (3 * area2), cy / (3 * area2)];
}

/**
 * Application-owned source of truth for parcels, original CRS coordinates,
 * optimistic revision numbers, and undo/redo history (ADR 0010).
 *
 * Untouched vertices keep their original `CrsPoint` tuples and IEEE 754 bits
 * verbatim across edits, cancellations, commits, undo, and redo.
 */
export class ParcelStore {
  #revision = 1;
  #parcels: readonly ParcelRecord[];
  #undoStack: (readonly ParcelRecord[])[] = [];
  #redoStack: (readonly ParcelRecord[])[] = [];

  constructor(initial: readonly ParcelRecord[]) {
    this.#parcels = initial.map(freezeParcel);
  }

  get revision(): number {
    return this.#revision;
  }

  get parcels(): readonly ParcelRecord[] {
    return this.#parcels;
  }

  snapshot(): StoreSnapshot {
    return { revision: this.#revision, parcels: this.#parcels };
  }

  getParcel(id: string): ParcelRecord | undefined {
    return this.#parcels.find(p => p.id === id);
  }

  /**
   * Apply a batch of vertex moves atomically as a single undo step, guarded by
   * `baseRevision`. If the store has advanced since `baseRevision`, no change is
   * applied and `{ status: 'stale' }` is returned.
   */
  commitVertexMoves(baseRevision: number, moves: readonly VertexMove[]): CommitResult {
    if (baseRevision !== this.#revision) {
      return { status: 'stale', expectedRevision: baseRevision, currentRevision: this.#revision };
    }
    const next = applyVertexMoves(this.#parcels, moves);
    this.#undoStack.push(this.#parcels);
    this.#redoStack = [];
    this.#parcels = next;
    this.#revision += 1;
    return { status: 'committed', revision: this.#revision };
  }

  canUndo(): boolean {
    return this.#undoStack.length > 0;
  }

  canRedo(): boolean {
    return this.#redoStack.length > 0;
  }

  /** Undo submits a new revision (ADR 0010: "Undo and redo submit new revisions"). */
  undo(): StoreSnapshot | undefined {
    const previous = this.#undoStack.pop();
    if (!previous) return undefined;
    this.#redoStack.push(this.#parcels);
    this.#parcels = previous;
    this.#revision += 1;
    return this.snapshot();
  }

  redo(): StoreSnapshot | undefined {
    const next = this.#redoStack.pop();
    if (!next) return undefined;
    this.#undoStack.push(this.#parcels);
    this.#parcels = next;
    this.#revision += 1;
    return this.snapshot();
  }
}

/** Produce a new parcel array with only the targeted vertices replaced. */
export function applyVertexMoves(
  parcels: readonly ParcelRecord[],
  moves: readonly VertexMove[],
): readonly ParcelRecord[] {
  const byParcel = new Map<string, Map<number, CrsPoint>>();
  for (const move of moves) {
    let map = byParcel.get(move.parcelId);
    if (!map) {
      map = new Map();
      byParcel.set(move.parcelId, map);
    }
    map.set(move.vertexIndex, Object.freeze([move.to[0], move.to[1]] as const));
  }
  return parcels.map(parcel => {
    const edits = byParcel.get(parcel.id);
    if (!edits) return parcel;
    const ring = parcel.ring.map((pt, idx) => edits.get(idx) ?? pt);
    return freezeParcel({ ...parcel, ring });
  });
}

function freezeParcel(parcel: ParcelRecord): ParcelRecord {
  const ring = Object.freeze(parcel.ring.map(p => (Object.isFrozen(p) ? p : Object.freeze([p[0], p[1]] as const))));
  return Object.freeze({ id: parcel.id, chiban: parcel.chiban, ring });
}

/**
 * Sample cadastral block in Chiyoda-ku, Tokyo (EPSG:6677 metres near -6000 E, -35000 N).
 *
 * - `parcel-101` (west) and `parcel-102` (east) share two boundary vertices:
 *   (-5980, -34990) [101:1, 102:0] and (-5980, -35010) [101:2, 102:3].
 * - `parcel-103` (north-east) provides a snap target vertex at (-5976.5, -34986.25).
 *   Non-integer sub-metre fractions test bit-exact IEEE 754 preservation.
 */
export function createTokyoSampleParcels(): readonly ParcelRecord[] {
  return [
    {
      id: 'parcel-101',
      chiban: '101-1',
      ring: [
        [-6005.125, -34990.375],
        [-5980.0, -34990.0], // shared corner with parcel-102 (drag target)
        [-5980.0, -35010.0], // shared south corner with parcel-102
        [-6005.3125, -35010.625],
      ],
    },
    {
      id: 'parcel-102',
      chiban: '102-1',
      ring: [
        [-5980.0, -34990.0], // shared corner with parcel-101 (drag target)
        [-5955.875, -34990.1875],
        [-5955.625, -35010.4375],
        [-5980.0, -35010.0], // shared south corner with parcel-101
      ],
    },
    {
      id: 'parcel-103',
      chiban: '103-1',
      ring: [
        [-5976.5, -34986.25], // snap target corner
        [-5955.25, -34986.25],
        [-5955.25, -34972.75],
        [-5976.5, -34972.75],
      ],
    },
  ];
}
