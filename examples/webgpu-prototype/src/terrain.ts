import type { Terrain } from './core.ts';

interface XYZ { z: number; x: number; y: number }

/** Decoded square XYZ tile. Values are metres at pixel centers, with no gutter. */
export interface ElevationTile extends XYZ { elevations: Float32Array }

/** A rectangle of XYZ tiles at one requested zoom, starting in the northwest. */
export interface TerrainCover extends XYZ { across: number; down: number }

function checkXYZ({ z, x, y }: XYZ) {
  if (![z, x, y].every(Number.isInteger) || z < 0 || z > 30 ||
      x < 0 || x >= 2 ** z || y < 0 || y >= 2 ** z) throw new RangeError('Invalid XYZ terrain address');
}

/** Bilinear interpolation in a tile. At the border each adjacent tile contributes
 * its edge sample to the one vertex the two patches share. */
function sample(tile: ElevationTile, u: number, v: number) {
  const a = tile.elevations, n = Math.sqrt(a.length);
  const x = Math.max(0, Math.min(n - 1, u * n - 0.5));
  const y = Math.max(0, Math.min(n - 1, v * n - 0.5));
  const row = (j: number) => {
    const i = Math.floor(x), t = x - i;
    return (1 - t) * a[j * n + i]! + t * a[j * n + Math.ceil(x)]!;
  };
  const t = y - Math.floor(y);
  return (1 - t) * row(Math.floor(y)) + t * row(Math.ceil(y));
}

/** Build a single crack-free mesh input. The caller owns fetching and chooses
 * when to replace a parent with finer samples. A missing cover fails before
 * setTerrain so an incomplete update can leave the displayed surface intact. */
export function terrainFromTiles(cover: TerrainCover, tiles: Iterable<ElevationTile>, cells = 32): Terrain {
  checkXYZ(cover);
  const { z, x, y, across, down } = cover;
  const world = 2 ** z;
  if (![across, down, cells].every(n => Number.isInteger(n) && n > 0) ||
      across * cells > 256 || down * cells > 256 || x + across > world || y + down > world) {
    throw new RangeError('Invalid terrain cover or resolution');
  }
  const index = new Map<string, ElevationTile>();
  for (const tile of tiles) {
    checkXYZ(tile);
    const key = [tile.z, tile.x, tile.y].join('/');
    if (!tile.elevations.length || !Number.isInteger(Math.sqrt(tile.elevations.length)) || index.has(key)) {
      throw new RangeError('Invalid or duplicate elevation tile ' + key);
    }
    index.set(key, tile);
  }
  const columns = across * cells + 1, rows = down * cells + 1;
  const sums = new Float64Array(columns * rows), counts = new Uint8Array(sums.length);
  for (let j = 0; j < down; j++) for (let i = 0; i < across; i++) {
    const tx = x + i, ty = y + j;
    let source: ElevationTile | undefined, scale = 1;
    for (let level = z; level >= 0; level--) {
      source = index.get([level, Math.floor(tx / scale), Math.floor(ty / scale)].join('/'));
      if (source) break;
      scale *= 2;
    }
    if (!source) throw new RangeError('Missing elevation tile ' + [z, tx, ty].join('/'));
    for (let r = 0; r <= cells; r++) for (let c = 0; c <= cells; c++) {
      const k = (j * cells + r) * columns + i * cells + c;
      const value = sample(source, (tx % scale + c / cells) / scale, (ty % scale + r / cells) / scale);
      if (!Number.isFinite(value)) throw new RangeError('Invalid terrain elevation');
      sums[k] = sums[k]! + value;
      counts[k] = counts[k]! + 1;
    }
  }
  const lon = (i: number) => 360 * (i / world - 0.5);
  const lat = (j: number) => Math.atan(Math.sinh(Math.PI * (1 - 2 * j / world))) * 180 / Math.PI;
  const elevations = new Float32Array(sums.length);
  for (let i = 0; i < sums.length; i++) elevations[i] = sums[i]! / counts[i]!;
  return { columns, rows, elevations,
    bounds: [lon(x), lat(y + down), lon(x + across), lat(y)] };
}
