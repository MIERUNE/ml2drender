import type { Group } from './composite.ts';
import type { GroundMap } from './ground-maps.ts';

// A display-only pane does not request a picking index.
export type PreparedFrame = { bytes: Uint8Array<ArrayBuffer>; hits?: FrameHits };
export interface FrameHits { at(x: number, y: number): number[]; free(): void }

type Buffer = 'vertex' | 'index' | 'class0' | 'shade0' | 'class1' | 'shade1' | 'class2' | 'shade2' | LabelBuffer | SheetBuffer;
/** The labels of a tile: which quad and record to draw, the place of each label, and their paint. */
type LabelBuffer = 'instance' | 'record' | 'paint';
/** What all labels share: the quads of glyphs and icons, and their pixels. */
export type SheetBuffer = 'quads' | 'texels';
interface Write {
  mesh: number; buffer: Buffer; offset: number; start: number; length: number;
  /** Absolute (word index, value) pairs affecting bytes in [offset, scatterEnd). */
  scatterEnd?: number;
}
interface MeshSizes { mesh: number; vertex: number; index: number; index16?: boolean; class: number; modes?: number[]; packed?: boolean[]; shades: number[] }
export interface Header {
  width: number;
  height: number;
  pixelRatio: number;
  /** sin(pitch), cos(pitch), focal length and near distance in device pixels. */
  drape: [number, number, number, number] | null;
  projectedDrape?: boolean;
  /** The picture of the ground, in whose pixels its layers are, unless it is as large as the view. */
  map: GroundMap | null;
  clear: [number, number, number, number];
  /** `shades` has the size of one buffer for each channel: the color, the stroke of a line or the outline color of a fill, and the width that scales dashes. */
  creates: (MeshSizes | { mesh: number; vertices: number } | { mesh: number; label: Record<LabelBuffer, number> } | { mesh: number; sheet: Record<SheetBuffer, number> })[];
  /** Larger buffers for the sheet, which keep what the old ones hold. */
  grows: { mesh: number; sheet: Record<SheetBuffer, number> }[];
  /** New shade buffers or class mode changes, whose contents follow in the writes. */
  resizes: { mesh: number; channel: 0 | 1 | 2; size?: number; classMode?: number; classSize?: number; packed?: boolean }[];
  writes: Write[];
  /** `pieces` are the start and the count of each part, in drawing order: of vertices for an outline, of points, of indices for the others.
   * Interiors leave `mark` in the stencil, and an outline is drawn where it is not. */
  draws: { mesh: number; kind: Kind | 'extrusion' | 'terrain' | 'effects'; mark: number; pieces: [number, number][]; clip: [number, number, number, number]; toScreen: [number, number, number, number];
    /** From units of a tile to pixels from the middle of the screen: a turn that also scales, and a shift. */
    rotation?: [number, number, number, number];
    /** Instead of `rotation`, for buildings of a projected tile: TileCamera::bend in crates/core/src/gpu/camera.rs. */
    bend?: number[];
    /** The elevation of the view's center in meters, and pixels per meter. */
    heights?: [number, number];
    /** The shift of a shadow in units of a tile, for each meter of height. */
    sun?: [number, number];
    contacts?: number;
    /** How much sunlight a shadow takes away, and how dark that makes the ground. */
    shadow?: number;
    groundShadow?: number;
    /** How dark occlusion makes the ground next to a wall, and how far it reaches in units of a tile. */
    ao?: [number, number];
    perspective?: [number, number, number, number];
    light?: { dir: [number, number, number, number]; ambient: [number, number, number, number]; direct: [number, number, number, number]; gradient: number; explicitAmbient: boolean };
    /** View-relative Mercator origin and sample offsets in device pixels. */
    /** The premultiplied color of a ground without paint, from the background of a style. */
    base?: number[] | null;
    /** Of buildings: the mesh with a record for each face, and the numbers of PatternView in crates/core/src/render/fill/extrusion.rs, which are in the mesh on a globe. */
    pattern?: { mesh: number; corner?: number[]; along?: number; rise?: number };
    grid?: { camera: number[]; focus: number; scale: number; origin: number[]; x: number[]; y: number[] };
    /** The cosine and the sine of the angle by which the tile is turned. */
    turn?: [number, number];
    /** Integer origin near the camera for a projected batch. */
    anchor?: [number, number];
    /** An item of `covers`, and the number in it of the tile that owns the pixels. */
    owner?: [number, number] | null; label?: Label; repeat?: Repeat | null; sheet?: number | null;
    /** Of a background: a premultiplied color, or an image like those of a pattern. */
    color?: [number, number, number, number]; picture?: Picture;
    /** What puts the tile on a globe, and one if this draws all of a sphere, or less than zero for so many tiles (`worldCorner`). */
    globe?: number[] | null; disk?: number;
    /** Of buildings on a globe: the ambient light and intensity, the light that comes from a direction, and that direction in the frame of the tile and on the flat map. */
    globeLight?: { explicitAmbient: boolean; ambient: number[]; direct: number[]; onGlobe: number[]; onMap: number[] };
    /** The atmosphere, whose sun and strength are in `toScreen`: the distance of the camera from the center of the globe, and its focal length. */
    air?: [number, number]; tilt?: number[];
    /** What the shader of the sky above the horizon reads. */
    sky?: number[];
    /** Whether the circles lie on the ground of the globe, and whether they shrink with the distance. */
    onGround?: [number, number];
    /** Whether it stands on terrain and faces the camera, instead of being in the picture of the ground. */
    upright?: boolean;
    /** Whether this is ground of a globe, whose place comes from Header.bent. */
    bent?: boolean;
    /** The meshes of the ground on which circles stand, and, on a flat map, Flat::numbers in crates/core/src/gpu/relief.rs. */
    lift?: { near: number; far: number | null; numbers: number[] };
    /** The factor of all weights, for the kernels before a heatmap. */
    intensity?: number;
    /** Segment and polygon strip instances after a heatmap's color ramp. */
    spans?: number; spanShift?: [number, number];
    /** If those are on a flat map that the shader tilts: the sine and the cosine of the pitch, the focal length, and the middle of that map. */
    spanTilt?: number[] }[];
  /** Whether buildings hide the circles and labels behind them. */
  hidesMarks: boolean;
  /** New RGBA textures and those that nothing shows any more. */
  images: { image: number; start: number; width: number; height: number; mips?: boolean }[];
  unusedImages: number[];
  /** Tiles with their number and corners. Later ones own the pixels that they share with earlier ones. */
  boundary?: [number, number] | null;
  covers: (Cover[] | { pixels: number; uv?: boolean })[];
  /** Bent::numbers in crates/core/src/gpu/bent.rs, if a globe has terrain. */
  bent: number[] | null;
  /** Layers with an opacity or a blend mode of their own. */
  groups: Group[];
  /** Layers that this frame leaves out. */
  skipped: { layer: string; reason: string }[];
  /** Whether labels, rasters or paint are still changing with time, so that another frame should follow. */
  pending: boolean;
  drops: number[];
}
/** On a globe, the numbers, `turn` and `toScreen` of a draw instead of corners. */
export type Cover = [number, [number, number][], number[]?, [number, number]?, [number, number, number, number]?];
/** The kind `circle` is for circles in pixels, which sort across tiles or are rotated, and `point` for those of one tile. */
export type Kind = 'background' | 'globe' | 'air' | 'sky' | 'world' | 'sheets' | 'circle' | 'point' | 'fill' | 'outline' | 'line' | 'label' | Textured | 'kernel' | Repeated;
/** Kinds without paint that slots choose. */
export type Flat = 'background' | 'globe' | 'air' | 'sky' | 'world' | 'sheets' | 'circle';
/** Shapes that read the sheet. */
type Repeated = 'projectedFillPattern' | 'projectedOutlinePattern' | 'fillPattern' | 'outlinePattern' | 'dash' | 'linePattern' | 'gradient';
/** Layers with a texture. That of a heatmap is the sum of its kernels. */
export type Textured = 'raster' | 'hillshade' | 'relief' | 'heatmap' | 'fog';
export const TEXTURED: readonly string[] = ['raster', 'hillshade', 'relief', 'heatmap', 'fog'] satisfies Textured[];
export interface Picture { direct?: boolean; image: number; numbers: number; nearest: boolean; place: [number, number];
  /** What shows below a tile that is new: the scale and the corner of its part, and how much of the tile shows. */
  under?: { image: number; nearest: boolean; place: [number, number, number, number] } | null }
export interface Image {
  texture: GPUTexture;
  view: GPUTextureView;
  // Keep only the last bind for this image. Both uniforms and the parent can change during a fade.
  binding?: { numbers: GPUBuffer; parent: GPUTextureView; bind: GPUBindGroup };
}
export interface Ownership {
  texture: GPUTexture;
  view: GPUTextureView;
  views?: GPUBuffer;
  bind?: GPUBindGroup;
}
export interface TileMask extends Ownership {
  tiles: Cover[];
  places: GPUBuffer;
  globeBind?: GPUBindGroup;
}
/** Opacity and the ramp precede the geometry in the same buffer. */
export const SPAN_OFFSET = (1 + 256 * 4) * 4;
export interface Density extends Image { inputs?: readonly unknown[]; kernels: Set<number>; spanMesh: number }
/** The softness of an edge for a font scale of one, how to sample icons, and what this pass draws. */
interface Label { sheet: number; gamma: number; linear: boolean; halo: boolean; fill: boolean;
  /** Where the x and y axes of labels go on the ground that follow a rolled viewport. */
  axes?: [[number, number], [number, number]] }
/** What repeats. That of a fill or a background has an offset, and that of a line the lengths in repeats.ts. */
interface Repeat { along: number; offset?: [number, number, number, number]; outlined?: boolean;
  shift?: number; soft?: number; dash?: [number, number, number] | null; gradient?: [number, number, number] | null }
export interface Mesh { buffers: Partial<Record<Buffer, GPUBuffer>>; binds: Partial<Record<Kind | 'faces' | 'patterns', GPUBindGroup>>; texels?: GPUBuffer; indexFormat?: GPUIndexFormat; modes?: number[]; packed?: boolean[] }

const decoder = new TextDecoder();
export function parse(bytes: Uint8Array<ArrayBuffer>): [Header, Uint8Array<ArrayBuffer>] {
  const n = new DataView(bytes.buffer, bytes.byteOffset).getUint32(0, true);
  return [JSON.parse(decoder.decode(bytes.subarray(4, 4 + n))) as Header, bytes.subarray(4 + n)];
}

/** Byte ranges for synchronous queue writes. Deferred frames use an owned Uint8Array. */
export interface Payload {
  readonly byteLength: number;
  subarray(start: number, end: number): Uint8Array<ArrayBuffer>;
}

/** The first part is the complete, length-prefixed header. All other parts
 * live in Wasm and may be read only until the caller releases its output. */
export function parseParts(list: Uint8Array<ArrayBuffer>): [Header, Payload] {
  if (list.byteLength < 8 || list.byteLength % 8) throw new Error('Invalid GPU frame parts');
  const words = new DataView(list.buffer, list.byteOffset, list.byteLength);
  const part = (i: number) => new Uint8Array(list.buffer, words.getUint32(i, true), words.getUint32(i + 4, true));
  const [header, rest] = parse(part(0));
  if (rest.length) throw new Error('Unexpected payload in GPU frame header');
  let byteLength = 0;
  const pieces: { start: number; bytes: Uint8Array<ArrayBuffer> }[] = [];
  for (let i = 8; i < list.byteLength; i += 8) {
    const bytes = part(i);
    if (bytes.length) pieces.push({ start: byteLength, bytes });
    byteLength += bytes.length;
  }
  return [header, {
    byteLength,
    subarray(start, end) {
      if (!(start >= 0 && start <= end && end <= byteLength)) throw new RangeError('Invalid GPU payload range');
      if (start === end) return new Uint8Array();
      let lo = 0, hi = pieces.length;
      while (hi - lo > 1) {
        const mid = (lo + hi) >>> 1;
        if (pieces[mid]!.start <= start) lo = mid;
        else hi = mid;
      }
      const piece = pieces[lo]!;
      // Each buffer write or texture in the private protocol occupies one run.
      if (end > piece.start + piece.bytes.length) throw new Error('GPU write crosses frame parts');
      return piece.bytes.subarray(start - piece.start, end - piece.start);
    },
  }];
}
