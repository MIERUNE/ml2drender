import { sameValue } from './snapshot.ts';

type Fields = Readonly<Record<string, unknown>>;
type Position = readonly number[];
type Path = readonly Position[];
/** The number of a path, that of a vertex in it and its new position. Paths are lines or rings, counted
 * through all parts of the feature. The closing position of a ring follows vertex 0. */
export type VertexMove = readonly [path: number, vertex: number, position: Position];

function sameExcept(a: Fields, b: Fields, field: string): boolean {
  const keys = Object.keys(a);
  return keys.length === Object.keys(b).length
    && keys.every(key => Object.hasOwn(b, key) && (key === field || sameValue(a[key], b[key])));
}

function pathsOf({ type, coordinates }: Fields): readonly Path[] | undefined {
  switch (type) {
    case 'LineString': return [coordinates as Path];
    case 'MultiLineString': case 'Polygon': return coordinates as Path[];
    case 'MultiPolygon': return (coordinates as Path[][]).flat();
  }
}

/** The vertices that differ between two versions of a feature. Undefined if anything else differs, or
 * if so many moved that the whole feature is about as short. Edits share the positions they keep, so
 * that most vertices need no comparison of numbers. */
export function vertexMoves(before: object, after: object): VertexMove[] | undefined {
  const old = before as Fields, next = after as Fields;
  const a = old.geometry as Fields | null, b = next.geometry as Fields | null;
  if (!a || !b || a.type !== b.type || !sameExcept(a, b, 'coordinates') || !sameExcept(old, next, 'geometry')) return;
  const from = pathsOf(a), to = pathsOf(b);
  if (!from || !to || from.length !== to.length) return;
  const ring = b.type === 'Polygon' || b.type === 'MultiPolygon';
  let left = to.reduce((sum, path) => sum + path.length, 0) >> 1;
  const moves: VertexMove[] = [];
  for (let i = 0; i < to.length; ++i) {
    const p = from[i], q = to[i];
    if (p.length !== q.length) return;
    // An open ring is an error that the renderer reports for a whole feature.
    if (ring && !(sameValue(p[0], p.at(-1)) && sameValue(q[0], q.at(-1)))) return;
    const end = ring ? q.length - 1 : q.length;
    for (let j = 0; j < end; ++j) {
      if (p[j] === q[j] || sameValue(p[j], q[j])) continue;
      if (--left < 0) return;
      moves.push([i, j, q[j]]);
    }
  }
  return moves;
}

/** A frozen copy of a frozen feature, sharing all but the changed paths. */
export function moveVertices<T extends object>(feature: T, moves: readonly VertexMove[]): T {
  const geometry = (feature as Fields).geometry as Fields;
  const ring = geometry.type === 'Polygon' || geometry.type === 'MultiPolygon';
  const paths = pathsOf(geometry)!.slice();
  const changed = new Map<number, Position[]>();
  for (const [i, j, position] of moves) {
    let path = changed.get(i);
    if (!path) changed.set(i, paths[i] = path = paths[i].slice());
    path[j] = Object.freeze(position);
    if (ring && j === 0) path[path.length - 1] = position;
  }
  changed.forEach(Object.freeze);
  let coordinates: unknown;
  if (geometry.type === 'LineString') coordinates = paths[0];
  else if (geometry.type === 'MultiPolygon') {
    let at = 0;
    coordinates = Object.freeze((geometry.coordinates as Path[][]).map(polygon =>
      Object.freeze(paths.slice(at, at += polygon.length))));
  } else coordinates = Object.freeze(paths);
  return Object.freeze({ ...feature, geometry: Object.freeze({ ...geometry, coordinates }) });
}
