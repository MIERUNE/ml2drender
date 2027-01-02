/// <reference path="./webgpu.d.ts" />
import { PassState } from './pass-state.ts';
import { sameInputs } from './frame-inputs.ts';
import { ProjectedBoundary } from './output.ts';
// Draws the prototype's private frame format (see crates/core/src/gpu.rs) with WebGPU.
import { SceneMSAA } from './msaa.ts';
import { Composites, type Group } from './composite.ts';
import { GroundEffects } from './ground-effects.ts';
import { GroundMaps, MOST, regions, type GroundMap, type Region } from './ground-maps.ts';
import * as pictures from './pictures.ts';
import * as repeats from './repeats.ts';

// A display-only pane does not request a picking index.
type PreparedFrame = { bytes: Uint8Array<ArrayBuffer>; hits?: FrameHits };
interface FrameHits { at(x: number, y: number): number[]; free(): void }

type Buffer = 'vertex' | 'index' | 'class0' | 'shade0' | 'class1' | 'shade1' | 'class2' | 'shade2' | LabelBuffer | SheetBuffer;
/** The labels of a tile: which quad and record to draw, the place of each label, and their paint. */
type LabelBuffer = 'instance' | 'record' | 'paint';
/** What all labels share: the quads of glyphs and icons, and their pixels. */
type SheetBuffer = 'quads' | 'texels';
interface Write {
  mesh: number; buffer: Buffer; offset: number; start: number; length: number;
  /** Absolute (word index, value) pairs affecting bytes in [offset, scatterEnd). */
  scatterEnd?: number;
}
interface MeshSizes { mesh: number; vertex: number; index: number; index16?: boolean; class: number; modes?: number[]; packed?: boolean[]; shades: number[] }
interface Header {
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
    /** Instead of `rotation`, for buildings of a projected tile: Tilt::bend in crates/core/src/gpu/camera.rs. */
    bend?: number[];
    /** The elevation of the view's center in meters, and pixels per meter. */
    heights?: [number, number];
    /** The shift of a shadow in units of a tile, for each meter of height. */
    sun?: [number, number];
    contacts?: number;
    shadow?: number;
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
    /** An item of `covers`, and the number in it of the tile that owns the pixels. */
    owner?: [number, number] | null; label?: Label; repeat?: Repeat | null; sheet?: number | null;
    /** Of a background: a premultiplied color, or an image like those of a pattern. */
    color?: [number, number, number, number]; picture?: Picture;
    /** What puts the tile on a globe, and one if this draws all of a sphere, or less than zero for so many worlds of a flat map. */
    globe?: number[] | null; disk?: number;
    /** Of buildings on a globe: the ambient light and intensity, the light that comes from a direction, and that direction in the frame of the tile and on the flat map. */
    globeLight?: { explicitAmbient: boolean; ambient: number[]; direct: number[]; onGlobe: number[]; onMap: number[] };
    /** The atmosphere, whose sun and strength are in `toScreen`: the distance of the camera from the center of the globe, and its focal length. */
    air?: [number, number]; tilt?: number[];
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
  images: { image: number; start: number; width: number; height: number }[];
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
type Cover = [number, [number, number][], number[]?, [number, number]?, [number, number, number, number]?];
/** The kind `circle` is for circles in pixels, which sort across tiles or are rotated, and `point` for those of one tile. */
type Kind = 'background' | 'globe' | 'air' | 'world' | 'sheets' | 'circle' | 'point' | 'fill' | 'outline' | 'line' | 'label' | Textured | 'kernel' | Repeated;
/** Kinds without paint that slots choose. */
type Flat = 'background' | 'globe' | 'air' | 'world' | 'sheets' | 'circle';
/** Shapes that read the sheet. */
type Repeated = 'projectedFillPattern' | 'projectedOutlinePattern' | 'fillPattern' | 'outlinePattern' | 'dash' | 'linePattern' | 'gradient';
/** Layers with a texture. That of a heatmap is the sum of its kernels. */
type Textured = 'raster' | 'hillshade' | 'relief' | 'heatmap';
const TEXTURED: readonly string[] = ['raster', 'hillshade', 'relief', 'heatmap'] satisfies Textured[];
interface Picture { direct?: boolean; image: number; numbers: number; nearest: boolean; place: [number, number];
  /** What shows below a tile that is new: the scale and the corner of its part, and how much of the tile shows. */
  under?: { image: number; nearest: boolean; place: [number, number, number, number] } | null }
interface Image {
  texture: GPUTexture;
  view: GPUTextureView;
  // Keep only the last bind for this image. Both uniforms and the parent can change during a fade.
  binding?: { numbers: GPUBuffer; parent: GPUTextureView; bind: GPUBindGroup };
}
interface Ownership {
  texture: GPUTexture;
  view: GPUTextureView;
  views?: GPUBuffer;
  bind?: GPUBindGroup;
}
interface TileMask extends Ownership {
  tiles: Cover[];
  places: GPUBuffer;
  globeBind?: GPUBindGroup;
}
/** Opacity and the ramp precede the geometry in the same buffer. */
const SPAN_OFFSET = (1 + 256 * 4) * 4;
interface Density extends Image { inputs?: readonly unknown[]; kernels: Set<number>; spanMesh: number }
/** The softness of an edge for a font scale of one, how to sample icons, and what this pass draws. */
interface Label { sheet: number; gamma: number; linear: boolean; halo: boolean; fill: boolean }
/** What repeats. That of a fill or a background has an offset, and that of a line the lengths in repeats.ts. */
interface Repeat { along: number; offset?: [number, number, number, number]; outlined?: boolean;
  shift?: number; soft?: number; dash?: [number, number, number] | null; gradient?: [number, number, number] | null }
interface Mesh { buffers: Partial<Record<Buffer, GPUBuffer>>; binds: Partial<Record<Kind | 'faces' | 'patterns', GPUBindGroup>>; texels?: GPUBuffer; indexFormat?: GPUIndexFormat; modes?: number[]; packed?: boolean[] }

const SINES = `
/** sin and sinh. Those of a GPU can lose most digits of a small angle, which moves what is in a tile by a pixel. */
fn sine(x: f32) -> f32 {
  let y = x * x;
  return select(sin(x), x * (1 - y / 6 * (1 - y / 20 * (1 - y / 42))), abs(x) < 0.25);
}
fn hyperbolicSine(x: f32) -> f32 {
  let y = x * x;
  return select(sinh(x), x * (1 + y / 6 * (1 + y / 20 * (1 + y / 42))), abs(x) < 0.25);
}`;
const PLACE = `${SINES}
struct View { scale: vec2f, shift: vec2f, pixel: vec2f, size: vec2f, dash: vec4f, ratio: f32, owner: u32, turn: vec2f,
  offset: vec4f, color: vec4f, along: f32, modes: u32,
  /** How many times smaller the output is than the shapes. */
  smaller: f32,
  /** GlobeCamera::numbers in crates/core/src/render/globe.rs. All are zero on a flat map. */
  globe: array<vec4f, 9> }
@group(0) @binding(0) var<uniform> view: View;
/** Which tile owns each pixel, for tiles that do not own a rectangle. */
@group(0) @binding(1) var owners: texture_2d<u32>;
fn turned(p: vec2f) -> vec2f { return vec2f(p.x * view.turn.x - p.y * view.turn.y, p.x * view.turn.y + p.y * view.turn.x); }
fn place(p: vec2f) -> vec2f { return turned(p) * view.scale + view.shift; }
/** The difference on the globe from the middle of the tile, without the cancellation of large numbers. */
fn globePoint(q: vec2f) -> vec3f {
  let g = view.globe;
  let a = (q.x - 4096) * g[4].x / 2;
  let b = (4096 - q.y) * g[4].x / 2;
  let h = hyperbolicSine(b);
  let s = sine(a);
  let grow = 2 * h * h + g[4].y * 2 * h * sqrt(1 + h * h);
  let c = g[4].z / (1 + grow);
  return vec3f(2 * s * cos(a) * c, 2 * h * sqrt(1 + h * h) * c * g[4].z, -g[4].z * grow / (1 + grow) - 2 * s * s * c);
}
/** TileScreenQuad in crates/core/src/render/tile_warp.rs: a projected tile. It turns what is drawn beside its points. */
fn bend(p: vec2f, shift: vec2f) -> vec4f {
  let g = view.globe;
  let q = (p - g[3].x) / g[3].y;
  let at = g[0].xy + q.x * (g[0].zw + q.x * g[1].zw + q.y * g[2].zw) + q.y * (g[1].xy + q.y * g[2].xy);
  let x = g[0].zw + 2 * q.x * g[1].zw + q.y * g[2].zw;
  let y = g[1].xy + 2 * q.y * g[2].xy + q.x * g[2].zw;
  let t = normalize(vec2f(x.x + y.y, x.y - y.x));
  return vec4f(place(at) + vec2f(shift.x * t.x - shift.y * t.y, shift.x * t.y + shift.y * t.x) * view.pixel, 0, 1);
}
/**
 * Where a point of the tile is after a move by 'shift' CSS pixels. On a globe, z is negative behind the horizon,
 * so that the near plane clips it.
 */
fn moved(p: vec2f, shift: vec2f) -> vec4f {
  let g = view.globe;
  if (g[6].w == 0) { return vec4f(place(p) + turned(shift) * view.pixel, 0, 1); }
  if (g[6].w == 3) { return bend(p, shift); }
  // Nothing of a tile that is the whole world shows outside.
  if (g[6].w == 2 && (p.x < 0 || p.x > 8192)) { return vec4f(0, 0, -1e6, 1); }
  // Nor does what is beyond the end of the flat map. A cell on both sides of it ends there.
  let beyond = (g[7].x - p.x) * g[7].y;
  if (beyond > g[7].z || (g[7].w != 0 && abs(p.y) >= 30000)) { return vec4f(0, 0, -1e6, 1); }
  // A pole of the flat map is its edge.
  var at = vec3f(0, sign(-p.y) - g[4].y, -g[4].z);
  var q = vec2f(select(p.x, g[7].x, beyond > 0), p.y);
  if (abs(p.y) >= 30000) { q = vec2f(q.x, select(0.0, 8192.0, p.y > 0)) + g[5].zw; } else {
    // The width of a line is that in the middle of the view, whatever the latitude.
    let here = (4096 - p.y) * g[4].x / 2;
    let wide = select(g[5].x * (cosh(2 * here) + g[4].y * sinh(2 * here)) / g[4].z, 1, all(shift == vec2f(0)));
    q += g[5].zw + shift * g[5].y * mix(1, wide, g[4].w);
    at = globePoint(q);
  }
  return blended(q, at);
}
/** The point of the globe that is 'at' from the middle of the tile, or in a transition between it and the flat 'q'. */
fn blended(q: vec2f, at: vec3f) -> vec4f {
  let g = view.globe;
  let part = g[4].w;
  let v = vec4f(at, 1);
  let round = vec4f(dot(g[0], v), dot(g[1], v), dot(g[2], v), dot(g[3], v));
  if (part == 1) { return round; }
  // place has the translation already.
  // The camera is one and a half times as far away as the output is high.
  let f = place(q - g[5].zw);
  let xyw = mix(vec3f(f.x, f.y * g[8].x, 1 + f.y * g[8].y / 3), round.xyw, part);
  return vec4f(xyw.xy, select(0.5 * xyw.z, min(round.z, xyw.z), part > 0.2), xyw.z);
}
/** Whether the ray through a pixel meets the sphere. This is exact, unlike the outline of the cells. */
fn onSphere(p: vec2f) -> bool {
  let tilt = view.globe[8];
  let ray = vec3f(p.x - view.size.x / 2, view.size.y / 2 - p.y, 1.5 * view.size.y);
  let near = (tilt.z + tilt.x) * ray.z - tilt.y * ray.y;
  return near > 0 && near * near >= dot(ray, ray) * tilt.z * (tilt.z + 2 * tilt.x);
}
fn project(p: vec2f) -> vec4f { return moved(p, vec2f(0)); }
/** A point of the ground on a globe that is 'offset' CSS pixels from the point p, whatever the latitude. */
fn aside(p: vec2f, offset: vec2f) -> vec4f {
  let g = view.globe;
  let q = p + g[5].zw;
  let at = globePoint(q);
  let v = at + vec3f(0, g[4].yz);
  let east = normalize(vec3f(v.z, 0, -v.x));
  let south = vec3f(-east.z * v.y, east.z * v.x - east.x * v.z, east.x * v.y);
  let angle = tan(offset * g[4].x * g[5].y * g[5].x);
  let t = east * angle.x + south * angle.y;
  let n = sqrt(1 + dot(t, t));
  return blended(q + offset * g[5].y, at + t / n - v * (dot(t, t) / (n * (n + 1))));
}
/** Corner i of the squares into which a mark on a globe is cut, from -1 to 1. */
fn squareCorner(i: u32) -> vec2f {
  let corner = vec2u(0x32u >> (i % 6), 0x2cu >> (i % 6)) & vec2u(1);
  return vec2f(vec2u(i / 6 % 4, i / 24) + corner) / 2 - 1;
}
/** Corner i of the triangles of a tile on a globe, which go on to a pole. */
fn cellCorner(i: u32) -> vec2f {
  let n = u32(view.globe[6].x);
  let corner = vec2u(0x32u >> (i % 6), 0x2cu >> (i % 6)) & vec2u(1);
  let at = vec2i(vec2u(i / 6 % n, i / 6 / n) + corner) - vec2i(0, i32(view.globe[6].y));
  let y = select(select(f32(at.y) * 8192 / f32(n), 32768, at.y > i32(n)), -32768, at.y < 0);
  return vec2f(f32(at.x) * 8192 / f32(n), y);
}
/** Corner i of all that a globe shows. If 'along' is less than zero, that is so many worlds of a flat map side by side. */
fn worldCorner(i: u32) -> vec2f { return cellCorner(i) * vec2f(max(-view.along, 1), 1); }
fn foreign(p: vec4f) -> bool { return view.owner != 0 && textureLoad(owners, vec2i(p.xy), 0).x != view.owner; }`;
const VIEW_CLASSES = `${PLACE}
@group(1) @binding(0) var<storage, read> classes: array<u32>;
fn pick0(slot: u32) -> u32 {
  let m = view.modes & 3u;
  if (m == 1u) { return 0u; }
  if (m == 2u) { return slot; }
  return classes[slot];
}`;
const VIEW = `${VIEW_CLASSES}
@group(1) @binding(1) var<storage, read> colors: array<vec4f>;`;
const COLOR_VIEW = `${VIEW_CLASSES}
@group(1) @binding(1) var<storage, read> colors: array<u32>;
fn color0(slot: u32) -> vec4f {
  let i = pick0(slot);
  if ((view.modes & 64u) != 0u) { return unpack4x8unorm(colors[i]); }
  let at = 4u * i;
  return bitcast<vec4f>(vec4u(colors[at], colors[at + 1u], colors[at + 2u], colors[at + 3u]));
}`;

const FILL = `${COLOR_VIEW}
struct Out { @builtin(position) position: vec4f, @location(0) @interpolate(flat) color: vec4f }
@vertex fn vertex(@location(0) p: vec2f, @location(1) slot: u32) -> Out {
  var color = color0(slot & 0x3fffffff);
  // Solid interiors have full coverage. Keep the RGBA8 blend input used by
  // opaque palettes, even when a translucent entry promotes the buffer.
  // Outlines and lines still multiply coverage before rounding.
  if ((view.modes & 64u) == 0u) { color = unpack4x8unorm(pack4x8unorm(color)); }
  if (color.a == 0.0) { return Out(vec4f(0, 0, 0, 1), vec4f()); }
  return Out(project(p), color);
}
@fragment fn fragment(in: Out) -> @location(0) vec4f {
  if (foreign(in.position)) { discard; }
  return in.color;
}`;

// A line of one pixel, like `gl.LINES`. Backends choose its pixels differently, so this covers more and
// keeps those that the CPU draws (`line_solid` in crates/core/src/render/raster/scan.rs).
const edges = (stride: number) => `${COLOR_VIEW}
/** Position and slot of each vertex. The highest bit of the slot starts an edge to the next vertex. */
@group(1) @binding(2) var<storage, read> vertices: array<u32>;
fn corner(i: u32) -> vec2f { return bitcast<vec2f>(vec2u(vertices[i * ${stride}], vertices[i * ${stride} + 1])); }
fn screen(p: vec4f) -> vec2f { return (p.xy / p.w * vec2f(0.5, -0.5) + 0.5) * view.size; }
struct Edge { position: vec4f, ends: vec4f, slot: u32, shows: bool }
fn edgeOf(i: u32) -> Edge {
  let slot = vertices[i / 6 * ${stride} + 2];
  let nothing = Edge(vec4f(0, 0, 0, 1), vec4f(), slot, false);
  if (slot >> 31 == 0) { return nothing; }
  var start = project(corner(i / 6));
  var stop = project(corner(i / 6 + 1));
  // Only the part in front of the horizon.
  if (max(start.z, stop.z) < 0) { return nothing; }
  let cut = start.z / (start.z - stop.z);
  if (start.z < 0) { start = mix(start, stop, cut); } else if (stop.z < 0) { stop = mix(start, stop, cut); }
  // And of the camera.
  let near = vec2f(start.w, stop.w) - 0.01;
  if (max(near.x, near.y) < 0) { return nothing; }
  let ahead = near.x / (near.x - near.y);
  if (near.x < 0) { start = mix(start, stop, ahead); } else if (near.y < 0) { stop = mix(start, stop, ahead); }
  let a = screen(start);
  let b = screen(stop);
  if (max(a.x, b.x) < -1.0 || min(a.x, b.x) > view.size.x + 1.0 ||
      max(a.y, b.y) < -1.0 || min(a.y, b.y) > view.size.y + 1.0) { return nothing; }
  let d = b - a;
  let xMajor = abs(d.x) >= abs(d.y);
  let majorA = select(a.y, a.x, xMajor);
  let majorB = select(b.y, b.x, xMajor);
  let lo = min(majorA, majorB);
  let hi = max(majorA, majorB);
  // Exact pixel-center test matching onLine: no pixel center k + 0.5 lies in [lo, hi)
  // iff ceil(lo - 0.5) >= ceil(hi - 0.5). Culls sub-pixel edges before rasterization.
  if (ceil(lo - 0.5) >= ceil(hi - 0.5)) { return nothing; }
  let along = d / (hi - lo);
  let across = select(vec2f(1, 0), vec2f(0, 1), xMajor);
  let side = vec2u(0x32u >> (i % 6), 0x2cu >> (i % 6)) & vec2u(1);
  // onLine only keeps p.x in [lo, hi) and p.y == ceil(center) - 0.5 (within 0.5 px of center),
  // so a narrow strip covers every kept pixel. The spare quarter pixel absorbs the rounding of f32
  // for ends that lie millions of pixels outside the view, as in a tile zoomed in far.
  let end = select(a - along * 0.25, b + along * 0.25, side.x == 1);
  let p = end + select(-0.75, 0.75, side.y == 1) * across;
  return Edge(vec4f((p / view.size * 2 - 1) * vec2f(1, -1), 0, 1), vec4f(a, b), slot, true);
}
/** The coverage of a pixel, which is zero if the line does not have it, and how far along the line it is. */
fn onLine(position: vec2f, ends: vec4f) -> vec2f {
  let d = ends.zw - ends.xy;
  let steep = abs(d.x) < abs(d.y);
  // [along, across] the main axis
  let a = select(ends.xy, ends.yx, steep);
  let b = select(ends.zw, ends.wz, steep);
  let p = select(position, position.yx, steep);
  let t = (p.x - a.x) / (b.x - a.x);
  let center = a.y + (b.y - a.y) * t;
  if (p.x < min(a.x, b.x) || p.x >= max(a.x, b.x) || ceil(center) - 0.5 != p.y) { return vec2f(0); }
  return vec2f(1 - smoothstep(0, 1, abs(p.y - center)), t);
}`;
const EDGES = edges(3);
const OUTLINE = `${EDGES}
struct Out {
  @builtin(position) position: vec4f,
  @location(0) @interpolate(flat) color: vec4f,
  @location(1) @interpolate(flat) ends: vec4f,
}
@vertex fn vertex(@builtin(vertex_index) i: u32) -> Out {
  let edge = edgeOf(i);
  if (!edge.shows) { return Out(vec4f(0, 0, 0, 1), vec4f(), vec4f()); }
  let color = color0(edge.slot & 0x3fffffff);
  if (color.a == 0.0) { return Out(vec4f(0, 0, 0, 1), vec4f(), vec4f()); }
  return Out(edge.position, color, edge.ends);
}
@fragment fn fragment(in: Out) -> @location(0) vec4f {
  if (foreign(in.position)) { discard; }
  let coverage = onLine(in.position.xy, in.ends).x;
  if (coverage == 0) { discard; }
  return in.color * coverage;
}`;

// The same formulas as the CPU's strips (crates/core/src/render/line/strip.rs).
const LINE = `${COLOR_VIEW}
${repeats.lineEdge}
@group(1) @binding(2) var<storage, read> strokeClasses: array<u32>;
/** How far a line reaches from its center, how far its gap does, its soft edge, and its offset. */
@group(1) @binding(3) var<storage, read> strokes: array<vec4f>;
fn pickStroke(slot: u32) -> u32 {
  let m = (view.modes >> 2u) & 3u;
  if (m == 1u) { return 0u; }
  if (m == 2u) { return slot; }
  return strokeClasses[slot];
}
struct Out {
  @builtin(position) position: vec4f,
  @location(0) @interpolate(flat) color: vec4f,
  @location(1) stroke: vec3f,
  @location(2) side: vec2f,
}
@vertex fn vertex(@location(0) p: vec2f, @location(1) bytes: vec4i, @location(2) flags: u32) -> Out {
  let slot = flags & 0x3fffffff;
  let color = color0(slot);
  let stroke = strokes[pickStroke(slot)];
  if (color.a == 0.0 || stroke.x <= 0.0) { return Out(vec4f(0, 0, 0, 1), vec4f(), vec3f(), vec2f()); }
  let side = vec2f(f32((flags >> 30) & 1), select(-1.0, 1.0, flags >> 31 == 1));
  let extrude = vec4f(bytes) / 63;
  // Where the output is smaller, an edge is as soft in its pixels, and a line thinner than one is fainter.
  let soft = stroke.z * view.smaller;
  let grown = (soft - stroke.z) / 2;
  let width = select(2 * stroke.x - stroke.z, stroke.x - stroke.y, stroke.y > 0);
  let faint = select(1.0, clamp(width / soft, 0, 1), view.smaller > 1);
  let reach = stroke.x + grown;
  let edge = lineEdge(p, stroke.w * side.y * extrude.zw, reach * extrude.xy);
  return Out(edge.position, color * faint, vec3f(reach, stroke.y - grown, soft * edge.squeeze), side);
}
@fragment fn fragment(in: Out) -> @location(0) vec4f {
  if (foreign(in.position)) { discard; }
  let d = length(in.side) * in.stroke.x;
  return in.color * clamp(min(d - (in.stroke.y - in.stroke.z), in.stroke.x - d) / in.stroke.z, 0, 1);
}`;

// Writes the numbers of tiles.
const COVER = `
struct Out { @builtin(position) position: vec4f, @location(0) @interpolate(flat) tile: u32 }
@vertex fn vertex(@location(0) p: vec2f, @location(1) tile: f32) -> Out { return Out(vec4f(p, 0, 1), u32(tile)); }
@fragment fn fragment(in: Out) -> @location(0) u32 { return in.tile; }`;

// The same for tiles on a globe. The number of the tile is in `along`.
const GLOBE_COVER = `${PLACE}
@vertex fn vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f { return project(cellCorner(i)); }
@fragment fn fragment() -> @location(0) u32 { return u32(view.along); }`;

// The ground of a globe. If it is not in transition, `along` is one, and its outline that of the sphere.
const GLOBE = `${PLACE}
@vertex fn vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
  // In a transition, the two ends of the flat map are apart behind a pole. The last column is between them.
  if (view.along < 0) { return project(worldCorner(i)); }
  if (view.along == 0) {
    let n = u32(view.globe[6].x);
    let cell = i / 6;
    let last = cell % (n + 1) == n;
    let p = cellCorner(select(cell - cell / (n + 1), cell / (n + 1) * n, last) * 6 + i % 6);
    return project(select(p, vec2f(select(8192.0, 0.0, p.x > 0), p.y), last));
  }
  return vec4f(vec2f(vec2u(i & 1u, i >> 1u)) * 4.0 - 1.0, 0, 1);
}
@fragment fn fragment(@builtin(position) p: vec4f) -> @location(0) vec4f {
  if (view.along > 0 && !onSphere(p.xy)) { discard; }
  return view.color;
}`;

// The formulas of crates/core/src/render/atmosphere.rs, which follow atmosphere.fragment.glsl of GL JS.
const AIR = `
struct Air { sun: vec3f, blend: f32, camera: f32, focal: f32, size: vec2f, tilt: vec2f }
@group(0) @binding(0) var<uniform> air: Air;
const PI = 3.14159265358979;
const GROUND = 6371000.0;
const TOP = 6471000.0;
const RAYLEIGH = vec3f(5.5e-6, 13e-6, 22.4e-6);
const MIE = 21e-6;
@vertex fn vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
  return vec4f(vec2f(vec2u(i & 1u, i >> 1u)) * 4.0 - 1.0, 0, 1);
}
/** Below the ground, no light is left long before the exponent ends. */
fn density(p: vec3f, step: f32) -> vec2f { return exp(min((GROUND - length(p)) / vec2f(8000, 1200), vec2f(30))) * step; }
@fragment fn fragment(@builtin(position) position: vec4f) -> @location(0) vec4f {
  let p = vec3f(position.x - air.size.x / 2, air.size.y / 2 - position.y, -air.focal);
  let far = length(p);
  // The center of the globe is on the z axis.
  let ray = vec3f(p.x, p.y * air.tilt.y - p.z * air.tilt.x, p.y * air.tilt.x + p.z * air.tilt.y) / far;
  // Half of the way through a sphere, from the distance between its center and the ray.
  let side = air.camera * length(ray.xy);
  let middle = air.camera * -ray.z;
  let reach = (TOP - side) * (TOP + side);
  if (reach < 0 || middle < 0) { discard; }
  let near = max(middle - sqrt(reach), 0);
  let deep = (GROUND - side) * (GROUND + side);
  let step = (select(middle + sqrt(reach), middle - sqrt(max(deep, 0)), deep >= 0) - near) / 5;
  var depth = vec2f();
  var molecular = vec3f();
  var aerosol = vec3f();
  for (var i = 0; i < 5; i++) {
    let p = vec3f(0, 0, air.camera) + ray * (near + step * (f32(i) + 0.5));
    let here = density(p, step);
    depth += here;
    let b = dot(p, air.sun);
    let part = (sqrt(max(b * b - dot(p, p) + TOP * TOP, 0)) - b) / 3;
    var light = vec2f();
    for (var j = 0; j < 3; j++) { light += density(p + air.sun * (part * (f32(j) + 0.5)), part); }
    let left = exp(-MIE * (depth.y + light.y) - RAYLEIGH * (depth.x + light.x));
    molecular += here.x * left;
    aerosol += here.y * left;
  }
  const G = 0.758;
  let mu = dot(ray, air.sun);
  let phase = 3 / (16 * PI) * (1 + mu * mu);
  let mie = 2 * phase * (1 - G * G) / (pow(1 + G * G - 2 * G * mu, 1.5) * (2 + G * G));
  let color = pow(1 - exp(-22 * (phase * RAYLEIGH * molecular + mie * MIE * aerosol)), vec3f(1 / 2.2));
  let thick = length(RAYLEIGH) * length(molecular) + MIE * length(aerosol);
  return vec4f(color, max(1 - exp(-thick / 2.2), max(color.r, max(color.g, color.b)))) * air.blend;
}`;

// A background higher in the stack uses the four transform words as a premultiplied color.
const BACKGROUND = `
@group(0) @binding(0) var<uniform> color: vec4f;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
  return vec4f(vec2f(vec2u(i & 1u, i >> 1u)) * 4.0 - 1.0, 0, 1);
}
@fragment fn fs() -> @location(0) vec4f { return color; }
`;

/** The color of a ground that the host has set. */
const GROUND = [202 / 255, 219 / 255, 184 / 255, 1];
const opaque = ({ base }: Header['draws'][number]) => !base || base[3]! >= 1;

const SURFACE = `
struct SurfaceView {
  transform: vec4f, pixel: vec2f, size: vec2f, camera: vec4f,
  /** terrain is 0 for buildings, 1 for a mesh, 2 for a grid and 3 for a mesh with a tilted ground picture. */
  groundMix: f32, terrain: f32, focus: f32, scale: f32,
  origin: vec2f, stepX: vec2f, stepY: vec2f, rotation: vec4f,
  lightDir: vec4f, lightAmbient: vec4f, lightDirect: vec4f, wallParams: vec4f,
  /** The color of the ground where nothing is painted. */
  base: vec4f,
  /** Of buildings of a projected tile, the terms of its place. Of each picture of the ground: its corner from that of the view, its scale, and whether it is there. */
  maps: array<vec4f, 3>,
  shadowRay: vec4f,
}
@group(0) @binding(0) var<uniform> view: SurfaceView;
// A later pass draws only where the depth is equal. Without @invariant, another
// entry point or pipeline may round the same position differently and leave holes.
struct Surface {
  @builtin(position) @invariant pos: vec4f, @location(0) @interpolate(linear) color: vec4f,
  @location(1) lighting: vec2f,
}
fn perspective(xy: vec2f, h: f32) -> vec4f {
  let tilt = view.camera.xy;
  let focal = view.camera.z;
  let w = focal - dot(vec2f(xy.y, h), tilt);
  let plane = vec2f(xy.x, h * tilt.x - xy.y * tilt.y);
  return vec4f(plane * (2.0 * focal) / view.size, w - view.camera.w, w);
}
// The prepass and the equal-depth color pass must project exactly the same positions.
fn surfacePosition(p: vec3f, word: u32) -> vec4f {
  if (view.terrain == 2.0) {
    let xy = view.origin + f32(word & 65535u) * view.stepX + f32(word >> 16u) * view.stepY;
    return perspective(xy, (p.z - view.focus) * view.scale);
  }
  if (view.terrain == 0.0 && view.camera.z > 0.0) {
    let r = view.rotation;
    var xy = p.x * r.xy + p.y * vec2f(-r.y, r.x) + r.zw;
    if (view.wallParams.z == 2.0) {
      let m = view.maps;
      let q = p.xy / 4096.0 - 1.0;
      xy = m[0].xy + q.x * (m[0].zw + q.x * m[1].zw + q.y * m[2].zw) + q.y * (m[1].xy + q.y * m[2].xy);
    }
    return perspective(xy, (p.z - view.focus) * view.scale);
  }
  return vec4f(p.xy * view.transform.xy + view.transform.zw, p.z, 1);
}
fn projectSurface(p: vec3f, word: u32) -> Surface {
  let pos = surfacePosition(p, word);
  if (view.terrain == 0.0) {
    return Surface(pos, unpack4x8unorm(word), vec2f(1));
  }
  let base = view.base;
  if (view.terrain == 2.0) {
    let slope = p.xy * view.scale / vec2f(length(view.stepX), length(view.stepY));
    let cosine = (1.0 + dot(slope, vec2f(0.55, 0.45))) * inverseSqrt(1.0 + dot(slope, slope));
    let light = 0.55 + 0.45 * clamp(cosine, 0.0, 1.2);
    return Surface(pos, base, vec2f(mix(1.0, light, view.groundMix), 1.0));
  }
  // CPU projection already divided by w. Recover near/w from depth to
  // interpolate light in perspective even on coarse, tilted triangles.
  let q = 1.0 - p.z;
  if (word == 0u) { return Surface(pos, vec4f(0), vec2f(1)); }
  return Surface(pos, base, vec2f(mix(1.0, bitcast<f32>(word), view.groundMix) * q, q));
}
fn illuminate(color: vec4f, lighting: vec2f) -> vec4f {
  return vec4f(color.rgb * (lighting.x / max(lighting.y, 1e-9)), color.a);
}
`;
const TERRAIN = SURFACE + `
@vertex fn vs(@location(0) p: vec3f, @location(1) word: u32) -> Surface {
  return projectSurface(p, word);
}
`;
const SHADE_SURFACE = `
@fragment fn fs(in: Surface) -> @location(0) vec4f { return illuminate(in.color, in.lighting); }
`;
const DEPTH = `
@fragment fn depthFs() -> @location(0) vec4f { return vec4f(); }
`;
const PLANE = TERRAIN + SHADE_SURFACE + DEPTH + `
@vertex fn depthVs(@location(0) p: vec3f, @location(1) word: u32) -> @builtin(position) @invariant vec4f {
  return surfacePosition(p, word);
}
`;
/** With a pattern, the light alone multiplies the image, as on the CPU, and the color only gives the opacity. */
const building = (patterned: boolean, onRoof = patterned ? ', imageOf(patterns[face]), onRoof(patterns[face], p.xy)' : '',
  onWall = patterned ? ', imageOf(patterns[face]), onWall(patterns[face], i == 1u || i == 2u || i == 4u, bitcast<f32>(c.w) + p.z - bitcast<f32>(a.z))' : '') => SURFACE + DEPTH + (patterned ? repeats.onBuildings(3) : '') + `
@group(1) @binding(0) var<storage> faces: array<array<vec4u, 3>>;
@group(2) @binding(0) var casterHeight: texture_2d<f32>;
struct BuildingOut {
  @builtin(position) @invariant pos: vec4f,
  @location(0) @interpolate(linear) tiledColor: vec4f,
  @location(1) @interpolate(flat) baseColor: vec4f,
  @location(2) @interpolate(flat) flatInfo: vec4f,
  @location(3) @interpolate(perspective) vary: vec4f,
  @location(4) receiver: vec3f,${patterned ? `
  @location(5) @interpolate(flat) image: vec4f,
  @location(6) place: vec2f,` : ''}
}
fn unpackS10(bits: u32) -> f32 { return (f32(bits & 1023u) - 511.0) / 511.0; }
fn unpackNormal(xy: vec2f) -> vec3f { return vec3f(xy, sqrt(max(0.0, 1.0 - dot(xy, xy)))); }
// Six vertices per wall or roof triangle. Preserve exact vertex order even
// for MSAA. A lone triangle has a degenerate second half. Instances of so few
// vertices take twice as long on some GPUs, and ten times in software.
fn buildingVertex(i: u32, a: vec4u, b: vec4u, c: vec4u) -> vec4u {
  let isWall = c.x == 0xffffffffu;
  var v: vec4u;
  if (isWall) {
    let bottom = vec4u(b.xy, a.zw);
    let top = vec4u(a.xy, c.yz);
    v = select(select(a, bottom, i == 1u), b, i == 2u || i == 4u);
    if (i == 5u) { v = top; }
  } else {
    v = select(select(a, b, i == 1u), c, i >= 2u);
  }
  return v;
}
@vertex fn depthVs(@builtin(vertex_index) index: u32) -> @builtin(position) @invariant vec4f {
  let face = index / 6u;
  let v = buildingVertex(index % 6u, faces[face][0], faces[face][1], faces[face][2]);
  return surfacePosition(bitcast<vec3f>(v.xyz), v.w);
}
@vertex fn vs(@builtin(vertex_index) index: u32) -> BuildingOut {
  let i = index % 6u;
  let face = index / 6u;
  let a = faces[face][0];
  let b = faces[face][1];
  let c = faces[face][2];
  let isWall = c.x == 0xffffffffu;
  let v = buildingVertex(i, a, b, c);
  let p = bitcast<vec3f>(v.xyz);
  let surf = projectSurface(p, v.w);
  var receiver = vec3f(0.);
  if (view.shadowRay.z > 0.) {
    // Use the same map plane as the ground mask, before perspective.
    var xy = p.xy;
    var h = (1. - p.z) * 100000.; // inverse of the orthographic tile depth
    if (view.wallParams.z != 0.) {
      let r = view.rotation;
      xy = p.x * r.xy + p.y * vec2f(-r.y, r.x) + r.zw + view.size * 0.5;
      h = p.z;
    }
    receiver = vec3f(xy + h * view.shadowRay.xy, h);
  }
  if (view.wallParams.z == 0.0) {
    return BuildingOut(surf.pos, surf.color, vec4f(0.0), vec4f(0.0), vec4f(0.0), receiver${onRoof});
  }
  let baseColor = unpack4x8unorm(a.w);
  if (isWall) {
    let d = bitcast<vec2f>(b.xy) - bitcast<vec2f>(a.xy);
    let len = length(d);
    let wn = select(vec2f(0.0, 1.0), vec2f(d.y, -d.x) / len, len > 0.0);
    let above = p.z - bitcast<f32>(a.z);
    let wallH = bitcast<f32>(b.w);
    return BuildingOut(surf.pos, vec4f(0.0), baseColor, vec4f(wn, 0.0, 2.0), vec4f(above, wallH, 0.0, 0.0), receiver${onWall});
  }
  let curved = (c.w >> 30u) != 0u;
  let n0 = unpackNormal(vec2f(unpackS10(b.w), unpackS10(b.w >> 10u)));
  if (!curved) {
    return BuildingOut(surf.pos, vec4f(0.0), baseColor, vec4f(n0, 0.0), vec4f(0.0), receiver${onRoof});
  }
  var vn = n0;
  if (i == 1u) {
    vn = unpackNormal(vec2f(unpackS10(b.w >> 20u), unpackS10((b.w >> 30u) | ((c.w & 255u) << 2u))));
  } else if (i >= 2u) {
    vn = unpackNormal(vec2f(unpackS10(c.w >> 8u), unpackS10(c.w >> 18u)));
  }
  return BuildingOut(surf.pos, vec4f(0.0), baseColor, vec4f(0.0, 0.0, 0.0, 1.0), vec4f(vn, 0.0), receiver${onRoof});
}
@fragment fn fs(in: BuildingOut) -> @location(0) vec4f {
  var sun = 1.;
  let p = in.receiver;
  var at = p.xy;
  // How many pixels of the map a texel of the mask covers.
  var texel = 1.;
  if (view.wallParams.w != 0.) {
    // The mask is tilted, as in GroundEffects.
    let d = p.xy - view.size * 0.5;
    let w = 1. - d.y * view.camera.x / view.camera.z;
    at = select(vec2f(-1.), view.size * 0.5 + vec2f(d.x, d.y * view.camera.y) / w, w > 0.);
    texel = max(w, w * w / view.camera.y);
  }
  if (view.shadowRay.z > 0. && all(at >= vec2f(0.)) && all(at < view.size)) {
    let h = textureLoad(casterHeight, vec2i(at), 0).r;
    // Allow for half-float height quantization and a texel of slope.
    let bias = max(0.01, abs(p.z) * 0.001) + view.shadowRay.w * texel * (1. - in.flatInfo.z);
    if (h > p.z + bias) { sun -= view.shadowRay.z; }
  }
  if (view.wallParams.z == 0.0) { return vec4f(in.tiledColor.rgb * sun, in.tiledColor.a); }
  let kind = in.flatInfo.w;
  var n = in.flatInfo.xyz;
  var ao = 0.0;
  var grad = 1.0;
  if (kind == 1.0) {
    n = normalize(in.vary.xyz);
  } else if (kind == 2.0) {
    let above = max(in.vary.x, 0.0);
    let wallH = in.vary.y;
    if (view.wallParams.y > 0.0 && wallH > 0.0) {
      grad = 0.72 + 0.28 * clamp(above / wallH, 0.0, 1.0);
    }
    if (view.lightDirect.w > 0.0) {
      ao = view.lightAmbient.w * max(1.0 - above / view.lightDirect.w, 0.0);
    }
  }
  let intensity = view.lightDir.w;
  let facing = clamp(dot(n, view.lightDir.xyz), 0., 1.);
  let minimum = select(0.3 * (vec3f(1.) - view.lightDirect.xyz), vec3f(0.), view.wallParams.x > 0.);
  ${patterned ? `
  let lit = (1. - intensity) * (1. - ao) + (max(0.5 + intensity, 1.) - (1. - intensity)) * facing * sun;
  let ink = cell(in.image, in.place);
  return vec4f(ink.rgb * clamp(view.lightDirect.xyz * lit * grad, minimum, vec3f(1.)), ink.a) * in.baseColor.a;
}` : `
  // Match CPU surface shading. AO dims the ambient contribution and a
  // shadow attenuates only the direct component, after clamping incidence.
  let luminance = dot(in.baseColor.rgb, vec3f(0.2126, 0.7152, 0.0722));
  let peak = max(1. - luminance + intensity, 1.);
  let direct = (peak - (1. - intensity)) * facing * sun;
  let light = view.lightAmbient.xyz * (1. - ao) + view.lightDirect.xyz * direct;
  let rgb = clamp((in.baseColor.rgb + vec3f(0.03)) * light * grad, minimum, vec3f(1.)) * in.baseColor.a;
  return vec4f(rgb, in.baseColor.a);
}`}
`;
const BUILDING = building(false);
const PATTERNED_BUILDING = building(true);

// GlobeCamera::raise and ExtrusionLight::uniforms, so that neither the camera nor the light changes a vertex.
const globeBuilding = (patterned: boolean) => `${PLACE}${patterned ? repeats.onGlobeBuildings(1) : ''}
struct Out { @invariant @builtin(position) position: vec4f, @location(0) color: vec4f,
  /** How far the point is below the plane through the horizon, its height, and how far it is beyond the end of the flat map. */
  @location(1) normal: vec3f, @location(2) sun: vec3f, @location(3) shade: vec2f,
  @location(4) hidden: vec3f,${patterned ? ' @location(5) @interpolate(flat) image: vec4f, @location(6) repeat: vec2f' : ''} }
@vertex fn vs(@location(0) p: vec3f, @location(1) color: vec4f, @location(2) normal: vec4f, @location(3) shade: vec4f${patterned ? ', @builtin(vertex_index) i: u32' : ''}) -> Out {
  let g = view.globe;${patterned ? ' let record = patterns[2 + i / 3];' : ''}
  let height = p.z / 6371008.8;
  let f = place(p.xy);
  let up = (height - g[8].w) * 3 / g[8].z;
  let ground = vec3f(f.x, f.y * g[8].x + up * g[8].y, 1 + (f.y * g[8].y - up * g[8].x) / 3);
  let at = globePoint(p.xy + g[5].zw);
  let v = at + vec3f(0, g[4].yz);
  let round = vec4f(at + v * height, 1);
  let xyw = mix(ground, vec3f(dot(g[0], round), dot(g[1], round), dot(g[3], round)), g[4].w);
  let n = normal.xyz;
  let east = normalize(vec3f(v.z, 0, -v.x));
  let south = vec3f(-east.z * v.y, east.z * v.x - east.x * v.z, east.x * v.y);
  let local = vec3f(dot(east, view.offset.xyz), dot(south, view.offset.xyz), dot(v, view.offset.xyz));
  let sun = mix(vec3f(view.offset.w, view.color.w, view.along), local, g[4].w);
  return Out(vec4f(xyw.xy, xyw.z - 0.01, xyw.z), color, n, sun, shade.xy,
    vec3f(-2 * dot(g[2], round), height, (g[7].x - p.x) * g[7].y)${patterned ? ', imageOf(record), onBuilding(record, p, shade.zw)' : ''});
}
@fragment fn fs(in: Out) -> @location(0) vec4f {
  let g = view.globe;
  let far = 1 + g[8].z * (g[8].z + 2 * g[8].x) + g[8].w * (2 + 2 * g[8].z * g[8].x + g[8].w);
  let below = max(in.hidden.x, 0);
  if (in.hidden.z > 0 || (g[4].w > 0.2 && below * below * far > in.hidden.y * (2 + in.hidden.y) * (far - 1))) { discard; }
  // Normalize after interpolation, as on a flat map, especially on curved roofs.
  let facing = clamp(dot(normalize(in.normal), in.sun), 0., 1.);
  let intensity = view.dash.w;
  let minimum = select(0.3 * (vec3f(1.) - view.color.rgb), vec3f(0.), view.ratio > 0.);${patterned ? `
  let light = (1. - intensity) * (1. - in.shade.y) + (max(0.5 + intensity, 1.) - (1. - intensity)) * facing;
  let ink = cell(in.image, in.repeat);
  return vec4f(ink.rgb * clamp(view.color.rgb * light * in.shade.x, minimum, vec3f(1.)), ink.a) * in.color.a;` : `
  let base = in.color.rgb / max(in.color.a, 1e-6);
  let luminance = dot(base, vec3f(0.2126, 0.7152, 0.0722));
  let direct = (max(1. - luminance + intensity, 1.) - (1. - intensity)) * facing;
  let light = (1 - in.shade.y) * view.dash.rgb + view.color.rgb * direct;
  let lit = clamp((base + vec3f(0.03)) * light * in.shade.x, minimum, vec3f(1.));
  return vec4f(lit * in.color.a, in.color.a);`}
}
`;
const GLOBE_BUILDING = globeBuilding(false);
const PATTERNED_GLOBE_BUILDING = globeBuilding(true);

/** Read the pictures of the ground. */
const MAPS = `
@group(1) @binding(0) var near: texture_2d<f32>;
@group(1) @binding(1) var middle: texture_2d<f32>;
@group(1) @binding(2) var whole: texture_2d<f32>;
@group(1) @binding(3) var smoothly: sampler;
@group(1) @binding(4) var nearDark: texture_2d<f32>;
@group(1) @binding(5) var middleDark: texture_2d<f32>;
@group(1) @binding(6) var wholeDark: texture_2d<f32>;
/** What is painted at a point, and how dark buildings make it. */
struct Paint { ink: vec4f, dark: f32 }
/** The same of the ground with a color of its own. */
fn covered(p: Paint, base: vec4f) -> vec4f {
  let color = p.ink + base * (1.0 - p.ink.a);
  return vec4f(color.rgb * (1.0 - p.dark), color.a + (1.0 - color.a) * p.dark);
}
/** The point is in pixels from the corner of the view. */
fn paintAt(xy: vec2f) -> Paint {
  let dx = dpdx(xy) / view.size;
  let dy = dpdy(xy) / view.size;
  // The finest picture that has the point.
  for (var i = 0; i < 3; i++) {
    let map = view.maps[i];
    let uv = (xy - map.xy) * map.z / view.size;
    if (map.w == 0 || any(uv < vec2f(0)) || any(uv >= vec2f(1))) { continue; }
    var d = 0.0;
    if (i == 0) { d = textureSampleLevel(nearDark, smoothly, uv, 0.0).r; }
    if (i == 1) { d = textureSampleLevel(middleDark, smoothly, uv, 0.0).r; }
    if (i == 2) { d = textureSampleLevel(wholeDark, smoothly, uv, 0.0).r; }
    if (i == 0) { return Paint(textureSampleGrad(near, smoothly, uv, dx * map.z, dy * map.z), d); }
    if (i == 1) { return Paint(textureSampleGrad(middle, smoothly, uv, dx * map.z, dy * map.z), d); }
    return Paint(textureSampleGrad(whole, smoothly, uv, dx * map.z, dy * map.z), d);
  }
  return Paint(vec4f(), 0.0);
}
`;

// Invert the perspective division at the fragment depth, just like
// Drape::map_point. This also works for triangles clipped at the near plane.
const DRAPE = TERRAIN + MAPS + `
@fragment fn fs(in: Surface) -> @location(0) vec4f {
  let center = view.size * 0.5;
  let w = select(view.camera.w / (1.0 - in.pos.z), 1.0 / in.pos.w, view.terrain == 2.0);
  let p = (in.pos.xy - center) * (w / view.camera.z);
  let ground = vec2f(p.x, p.y * view.camera.y + (view.camera.z - w) * view.camera.x);
  var xy = center + ground;
  if (view.terrain == 3.0) {
    // Projected ground textures already have pitch, matching Drape::map_point.
    let scale = view.camera.z / max(view.camera.z - ground.y * view.camera.x, view.camera.z / 64.0);
    xy = center + vec2f(ground.x, ground.y * view.camera.y) * scale;
  }
  return illuminate(covered(paintAt(xy), in.color), in.lighting);
}
`;

// Bent and Eye in crates/core/src/gpu/bent.rs. The numbers are relative to the middle of a tile near the center, and in
// its units.
const BENT = `
struct Bent {
  /** From the frame of the tile on a sphere to output pixels, with the weight of the globe. */
  round: array<vec4f, 3>,
  /** The same for the flat map, whose heights are in z.w. The last number is a meter in radii. */
  flatX: vec4f, flatY: vec4f,
  /** The angle of a unit, the sine and the cosine of the latitude of the tile, and the height at the center. */
  tile: vec4f,
  /** The sine and the cosine of the pitch, the distance and the nearest distance. */
  camera: vec4f,
  /** Half of the view, and what the picture of the ground has more on each side. */
  middle: vec4f,
  /** The distance of the camera of that picture, how far things are raised, and the two ends of the world. */
  above: vec4f,
  nearStep: vec4f, nearSize: vec4f, farStep: vec4f, farSize: vec4f,
  /** From output pixels on the flat map to units, and the center there. Then a meter and the radius in pixels. */
  fromFlat: vec4f, center: vec4f,
}
/** Where a point is at a height in meters, relative to the center. Rows beyond 65533 are the poles. */
fn bentAt(u: vec2f, h: f32, pole: f32) -> vec3f {
  let sinT = bent.tile.y;
  let cosT = bent.tile.z;
  var at = vec3f(0, pole - sinT, -cosT);
  if (pole == 0) {
    let a = u.x * bent.tile.x / 2;
    let b = -u.y * bent.tile.x / 2;
    let s = hyperbolicSine(b);
    let twice = 2 * s * sqrt(1 + s * s);
    let grow = 2 * s * s + sinT * twice;
    let c = cosT / (1 + grow);
    let sinA = sine(a);
    at = vec3f(2 * sinA * cos(a) * c, twice * c * cosT, -cosT * grow / (1 + grow) - 2 * sinA * sinA * c);
  }
  let v = vec4f(at + (at + vec3f(0, sinT, cosT)) * (h * bent.flatY.w), 1);
  let p = vec3f(u, 1);
  return vec3f(dot(bent.round[0], v), dot(bent.round[1], v), dot(bent.round[2], v))
    + vec3f(dot(bent.flatX.xyz, p), dot(bent.flatY.xyz, p), h * bent.flatX.w);
}
/** x and y from the middle of the output, with y up, and the distance from the camera, before the division by that. */
fn bentSeen(p: vec3f) -> vec3f {
  let c = bent.camera;
  let z = p.z - bent.tile.w;
  return vec3f(p.x * c.z, (p.y * c.y + z * c.x) * c.z, c.z + p.y * c.x - z * c.y);
}`;

// The ground of a globe, in front of its camera. `above` is where the picture of the ground has it.
const GLOBE_TERRAIN = `${SURFACE}
${SINES}
${MAPS}
@group(2) @binding(0) var<uniform> bent: Bent;
${BENT}
struct Ground { @builtin(position) @invariant position: vec4f, @location(0) above: vec3f, @location(1) light: f32 }
fn ground(p: vec3f, word: u32, step: vec4f, size: vec4f) -> Ground {
  let row = word >> 16u;
  let pole = select(0.0, 1.0, row == 0xffffu) - select(0.0, 1.0, row == 0xfffeu);
  // On the flat map, a pole is the edge of the grid.
  let cell = vec2f(f32(word & 65535u), select(f32(row), select(0, size.y - 1, pole < 0), pole != 0));
  let place = step.xy + cell * step.zw;
  // The flat map also ends in the west and in the east.
  let u = vec2f(clamp(place.x, bent.above.z, bent.above.w), place.y);
  let at = bentSeen(bentAt(u, p.z, pole));
  let low = bentAt(u, 0, pole);
  // Each cell is as wide as the parallel there allows.
  let meters = step.zw * bent.tile.x / bent.flatY.w / cosh(clamp(u.y * bent.tile.x - atanh(bent.tile.y), -10, 10));
  let slope = p.xy / meters;
  let cosine = (1.0 + dot(slope, vec2f(0.55, 0.45))) * inverseSqrt(1.0 + dot(slope, slope));
  let light = mix(1.0, 0.55 + 0.45 * clamp(cosine, 0.0, 1.2), view.groundMix);
  return Ground(vec4f(at.xy / bent.middle.xy, at.z - bent.camera.w, at.z),
    vec3f(low.x * bent.above.x, -low.y * bent.above.x, bent.above.x - low.z), light);
}
@vertex fn nearby(@location(0) p: vec3f, @location(1) word: u32) -> Ground { return ground(p, word, bent.nearStep, bent.nearSize); }
@vertex fn distant(@location(0) p: vec3f, @location(1) word: u32) -> Ground { return ground(p, word, bent.farStep, bent.farSize); }
@fragment fn fs(in: Ground) -> @location(0) vec4f {
  let color = covered(paintAt(bent.middle.xy + in.above.xy / in.above.z), view.base);
  return vec4f(color.rgb * in.light, color.a);
}
`;

// Shade at the pixel center just as on the CPU. `params` are the center, the size and the soft edge.
const DISK = `
struct Disk {
  @builtin(position) position: vec4f,
  @location(0) @interpolate(flat) params: vec4f,
  @location(1) @interpolate(flat) fill: vec4f,
  @location(2) @interpolate(flat) stroke: vec4f,
  @location(3) @interpolate(flat) edge: f32,
  /** Within a circle that lies on a globe, whose size is zero. */
  @location(4) at: vec2f,
}
@fragment fn fs(d: Disk) -> @location(0) vec4f {
  let dist = length(select(d.at, (d.position.xy - d.params.xy) / d.params.z, d.params.z > 0));
  let blur = d.params.w;
  let a = smoothstep(0.0, blur, 1.0 - dist);
  let t = select(0.0, smoothstep(-blur, 0.0, dist - d.edge), d.edge >= 0.0);
  return a * mix(d.fill, d.stroke, t);
}`;

/** Whether a mark at an output pixel is behind the far side of a building, so that one in it still shows. `near` is how
 * large things look there. The same as `is_behind_building` in crates/core/src/query/extrusion.rs. */
const BEHIND = (group: number) => `
@group(${group}) @binding(0) var farSides: texture_depth_2d;
fn behindBuilding(at: vec2f, near: f32) -> bool {
  if (any(at < vec2f(0)) || any(at >= vec2f(textureDimensions(farSides)))) { return false; }
  return textureLoad(farSides, vec2i(at), 0) < 1 - 0.01 * 1.002 * near;
}`;

// Circles that sort across tiles or are rotated: one instance per point, in circle-sort-key order.
const circle = (hides = false) => `${DISK}
${hides ? BEHIND(1) : ''}
struct View { transform: vec4f, pixel: vec2f, size: vec2f }
@group(0) @binding(0) var<uniform> view: View;
@vertex fn vs(@builtin(vertex_index) i: u32, @location(0) params: vec4f,
              @location(1) fill: vec4f, @location(2) stroke: vec4f, @location(3) edge: f32, @location(4) near: f32) -> Disk {
  ${hides ? 'if (behindBuilding(params.xy, near)) { return Disk(vec4f(0, 0, 0, 1), vec4f(), vec4f(), vec4f(), 0, vec2f()); }' : ''}
  let corner = vec2u(0x32u >> i, 0x2cu >> i) & vec2u(1);
  // The transform is that to clip space, and the output can be smaller than the pixels of the circles.
  let clip = params.xyz * vec3f(view.transform.xy, view.transform.x) + vec3f(view.transform.zw, 0);
  let own = vec4f((clip.xy * vec2f(1, -1) + 1) / 2 * view.size, clip.z / 2 * view.size.x, params.w);
  let screen = own.xy + (vec2f(corner) * 2.0 - 1.0) * own.z;
  return Disk(vec4f((screen / view.size * 2 - 1) * vec2f(1, -1), 0, 1), own, fill, stroke, edge, vec2f());
}
`;
const CIRCLE = circle();

// Relief::place and Relief::hides, with the heights that the grids of the ground have.
const LIFT = (depth: string) => `
@group(2) @binding(0) var<storage, read> nearGround: array<vec4u>;
@group(2) @binding(1) var<storage, read> farGround: array<vec4u>;
@group(2) @binding(2) var distances: ${depth};
/** The cell of a point: that of the near grid, or of the far one if i is 4. */
fn cellOf(i: u32, p: vec2f) -> vec2f {
  let d = p - view.globe[i].xy;
  let along = view.globe[i + 1];
  return vec2f(dot(d, along.xy), dot(d, along.zw));
}
fn covered(i: u32, cell: vec2f) -> bool { return all(cell >= vec2f(-1e-3)) && all(cell <= view.globe[i].zw - 0.999); }
fn sampleOf(far: bool, x: u32, y: u32) -> f32 {
  if (far) { return bitcast<f32>(farGround[y * u32(view.globe[4].z) + x].z); }
  return bitcast<f32>(nearGround[y * u32(view.globe[2].z) + x].z);
}
fn height(p: vec2f) -> f32 {
  let other = cellOf(4, p);
  var cell = cellOf(2, p);
  let far = !covered(2, cell) && covered(4, other);
  cell = select(cell, other, far);
  let last = select(view.globe[2].zw, view.globe[4].zw, far) - 1;
  cell = clamp(cell, vec2f(0), last);
  let at = min(vec2u(cell), vec2u(last) - 1);
  let f = cell - vec2f(at);
  let a = sampleOf(far, at.x, at.y);
  let d = sampleOf(far, at.x + 1, at.y + 1);
  if (f.x >= f.y) { return a * (1 - f.x) + sampleOf(far, at.x + 1, at.y) * (f.x - f.y) + d * f.y; }
  return a * (1 - f.y) + sampleOf(far, at.x, at.y + 1) * (f.y - f.x) + d * f.x;
}
/** The output pixel and the distance from the camera of a point at a height, in pixels from the focus. */
fn standing(q: vec2f, z: f32) -> vec3f {
  let camera = view.globe[0];
  let w = camera.z - q.y * camera.x - z * camera.y;
  return vec3f(vec2f(q.x, q.y * camera.y - z * camera.x) * (camera.z / w) + view.size / 2, w);
}
/** Where a point of the tile is in the output, and how large things look there. Zero if the ground hides it. */
fn lifted(p: vec2f) -> vec3f {
  let camera = view.globe[0];
  let ground = view.globe[1];
  let q = turned(p) * view.scale + view.shift - ground.zw - view.size / 2;
  let z = (height(q) - ground.x) * ground.y;
  let at = standing(q, z);
  if (at.z <= camera.w) { return vec3f(0); }
  let above = standing(q, z + view.globe[6].x * at.z / camera.z);
  if (above.z <= camera.w) { return vec3f(0); }
  if (all(above.xy >= vec2f(0)) && all(above.xy < view.size)
    && textureLoad(distances, vec2i(above.xy), 0) < 1 - camera.w / above.z) { return vec3f(0); }
  return vec3f(at.xy, camera.z / at.z);
}`;

// The same on a globe.
const LIFT_ON_GLOBE = (depth: string) => `
@group(2) @binding(0) var<storage, read> nearGround: array<vec4u>;
@group(2) @binding(1) var<storage, read> farGround: array<vec4u>;
@group(2) @binding(2) var distances: ${depth};
@group(2) @binding(3) var<uniform> bent: Bent;
${BENT}
fn covered(cell: vec2f, size: vec4f) -> bool { return all(cell >= vec2f(-1e-3)) && all(cell <= size.xy - 0.999); }
fn sampleOf(far: bool, x: u32, y: u32) -> f32 {
  if (far) { return bitcast<f32>(farGround[y * u32(bent.farSize.x) + x].z); }
  return bitcast<f32>(nearGround[y * u32(bent.nearSize.x) + x].z);
}
fn height(u: vec2f) -> f32 {
  let other = (u - bent.farStep.xy) / bent.farStep.zw;
  var cell = (u - bent.nearStep.xy) / bent.nearStep.zw;
  let far = bent.farSize.z != 0 && !covered(cell, bent.nearSize) && covered(other, bent.farSize);
  cell = select(cell, other, far);
  let last = select(bent.nearSize.xy, bent.farSize.xy, far) - 1;
  cell = clamp(cell, vec2f(0), last);
  let at = min(vec2u(cell), vec2u(last) - 1);
  let f = cell - vec2f(at);
  let a = sampleOf(far, at.x, at.y);
  let d = sampleOf(far, at.x + 1, at.y + 1);
  if (f.x >= f.y) { return a * (1 - f.x) + sampleOf(far, at.x + 1, at.y) * (f.x - f.y) + d * f.y; }
  return a * (1 - f.y) + sampleOf(far, at.x, at.y + 1) * (f.y - f.x) + d * f.x;
}
/** Whether the globe itself is in front of a point. Only for one outside the view, where no distances are. */
fn behindGlobe(p: vec3f) -> bool {
  let r = bent.center.w;
  if (r == 0) { return false; }
  let c = bent.camera;
  let eye = vec3f(0, -c.z * c.x, bent.tile.w + c.z * c.y + r);
  let ray = p + vec3f(0, 0, r) - eye;
  let b = dot(eye, ray);
  let a = dot(ray, ray);
  let root = b * b - a * (dot(eye, eye) - r * r);
  return root > 0 && b < 0 && -b - sqrt(root) < a * 0.999;
}
/** Where a point of the tile is in the output, and how large things look there. Zero if the ground hides it. */
fn lifted(p: vec2f) -> vec3f {
  let q = turned(p) * view.scale + view.shift - bent.middle.zw - view.size / 2;
  var u = vec2f(dot(bent.fromFlat.xy, q), dot(bent.fromFlat.zw, q)) + bent.center.xy;
  // A globe has one world, whichever copy the tile is of.
  let world = bent.above.w - bent.above.z;
  u.x -= world * floor((u.x - bent.above.z) / world);
  let h = height(u);
  let at = bentSeen(bentAt(u, h, 0));
  if (at.z <= bent.camera.w) { return vec3f(0); }
  let there = bentAt(u, h + bent.above.y * at.z / bent.camera.z / bent.center.z, 0);
  let above = bentSeen(there);
  if (above.z <= bent.camera.w) { return vec3f(0); }
  let pixel = above.xy / above.z * vec2f(1, -1) + view.size / 2;
  if (all(pixel >= vec2f(0)) && all(pixel < view.size)) {
    if (textureLoad(distances, vec2i(pixel), 0) < 1 - bent.camera.w / above.z) { return vec3f(0); }
  } else if (behindGlobe(there)) { return vec3f(0); }
  return vec3f(at.xy / at.z * vec2f(1, -1) + view.size / 2, bent.camera.z / at.z);
}`;

// The circles of one tile, in tile units. The view maps them to pixels, so that a pan moves none.
// On terrain, `depth` is the type of the texture with the distance of the ground.
const point = (depth = '', bent = false, hides = false) => `${DISK}
${VIEW}
${hides ? BEHIND(depth ? 3 : 2) : ''}
${depth && (bent ? LIFT_ON_GLOBE : LIFT)(depth)}
/** How far a circle reaches, its soft edge, and where its stroke starts. */
@group(1) @binding(2) var<storage, read> diskClasses: array<u32>;
@group(1) @binding(3) var<storage, read> disks: array<vec4f>;
@group(1) @binding(4) var<storage, read> strokeClasses: array<u32>;
@group(1) @binding(5) var<storage, read> strokeColors: array<vec4f>;
fn pickDisk(slot: u32) -> u32 {
  let m = (view.modes >> 2u) & 3u;
  if (m == 1u) { return 0u; }
  if (m == 2u) { return slot; }
  return diskClasses[slot];
}
fn pickStroke(slot: u32) -> u32 {
  let m = (view.modes >> 4u) & 3u;
  if (m == 1u) { return 0u; }
  if (m == 2u) { return slot; }
  return strokeClasses[slot];
}
@vertex fn vs(@builtin(vertex_index) i: u32, @location(0) p: vec2f, @location(1) flags: u32) -> Disk {
  let nothing = Disk(vec4f(0, 0, 0, 1), vec4f(), vec4f(), vec4f(), 0, vec2f());
  // Room to spare has no flag.
  if (flags >> 31 == 0) { return nothing; }
  let slot = flags & 0x3fffffff;
  let disk = disks[pickDisk(slot)];
  if (disk.x <= 0) { return nothing; }
  let fill = colors[pick0(slot)];
  let stroke = strokeColors[pickStroke(slot)];
  var center = turned(p) * view.scale + view.shift;
  var size = disk.x / max(view.smaller, 1);
  var near = 1.0;
  ${depth && `
  let on = lifted(p);
  if (on.z <= 0) { return nothing; }
  center = on.xy;
  near = on.z;
  size *= select(1, on.z, view.dash.y != 0);`}
  if (view.globe[6].w != 0) {
    let on = project(p);
    if (on.z < 0 || on.w <= 0) { return nothing; }
    // w is the distance from the camera, which is one in the middle of a flat map.
    near = 1 / on.w;
    center = (on.xy / on.w * vec2f(1, -1) + 1) / 2 * view.size;
    ${hides ? 'if (behindBuilding(center, near)) { return nothing; }' : ''}
    if (view.dash.x != 0) {
      let at = squareCorner(i);
      let reach = disk.x / (view.ratio * max(view.smaller, 1)) * select(on.w, 1, view.dash.y != 0);
      return Disk(aside(p, at * reach), vec4f(0, 0, 0, disk.y), fill, stroke, disk.z, at);
    }
    size *= select(1, near, view.dash.y != 0);
  }
  ${hides ? 'if (behindBuilding(center, near)) { return nothing; }' : ''}
  let corner = vec2u(0x32u >> i, 0x2cu >> i) & vec2u(1);
  let screen = center + (vec2f(corner) * 2.0 - 1.0) * size;
  return Disk(vec4f((screen / view.size * 2 - 1) * vec2f(1, -1), 0, 1), vec4f(center, size, disk.y), fill, stroke, disk.z, vec2f());
}
`;
const POINT = point();

// Upright glyphs use the CPU's pixel-center rules. Rotated ones interpolate
// texture coordinates on the triangles used by the CPU's symbol renderer.
const label = (hides = false) => `${PLACE}
${hides ? BEHIND(3) : ''}
struct Quad { tl: u32, br: u32, fixedTl: u32, fixedBr: u32, least: u32, x: f32, y: f32, w: f32, h: f32, texels: u32, size: u32, kind: u32, tr: u32, bl: u32 }
struct Record { at: vec2f, scale: f32, paint: u32, rotation: vec2f }
struct Paint { fill: u32, halo: u32, opacity: f32, width: f32, blur: f32, shown: f32 }
@group(1) @binding(0) var<storage, read> records: array<Record>;
@group(1) @binding(1) var<storage, read> paints: array<Paint>;
@group(2) @binding(0) var<storage, read> quads: array<Quad>;
@group(2) @binding(1) var<storage, read> texels: array<u32>;
struct Out {
  @builtin(position) position: vec4f,
  @location(0) @interpolate(flat) ends: vec4f,
  @location(1) @interpolate(flat) edge: vec4f,
  @location(2) @interpolate(flat) rect: vec4f,
  /** First word, packed size, kind and whether to sample the nearest icon pixel. */
  @location(3) @interpolate(flat) image: vec4u,
  @location(4) @interpolate(flat) colors: vec2u,
  @location(5) @interpolate(flat) opacity: f32,
  @location(6) uv: vec2f,
}
fn pair(v: u32) -> vec2f { return vec2f(vec2i(i32(v << 16) >> 16, i32(v) >> 16)); }
@vertex fn vertex(@builtin(vertex_index) i: u32, @location(0) which: vec2u) -> Out {
  let record = records[which.y & 0x1fffffff];
  let paint = paints[record.paint];
  var out: Out;
  out.position.w = 1;
  if (paint.opacity < 0.1 || paint.shown == 0) { return out; }
  let quad = quads[which.x];
  let flags = which.y >> 29;
  let fill = select(0u, paint.fill, view.dash.w != 0 && (flags & 2) == 0);
  let halo = select(0u, paint.halo, view.dash.z != 0 && (flags & 4) == 0);
  // RGBA icons use their own color, including images embedded in text.
  if (quad.kind != 2 && (fill | halo) == 0) { return out; }
  let scale = max(pair(quad.least) / 256, vec2f(record.scale));
  ${hides ? `
  // The core puts how large things look there into the length.
  var near = length(record.rotation);
  let c = select(record.rotation / near, vec2f(1, 0), record.rotation.y == 0 && record.rotation.x > 0);
  var stands = record.at * view.scale + view.shift;
  if (view.globe[6].w != 0) {
    let on = moved(record.at, vec2f());
    near = 1 / on.w;
    stands = (on.xy / on.w * vec2f(1, -1) + 1) / 2 * view.size;
  }
  if (behindBuilding(stands, near)) { return out; }`
    : 'let c = record.rotation;'}
  let a = (record.at + pair(quad.tl) / 32 * scale + pair(quad.fixedTl) / 16) * view.scale + view.shift;
  let b = (record.at + pair(quad.br) / 32 * scale + pair(quad.fixedBr) / 16) * view.scale + view.shift;
  let corner = vec2u(0x32u >> i, 0x2cu >> i) & vec2u(1);
  // Preserve the CPU's pixel-center rules for upright rectangles. For other
  // quads use the CPU triangle diagonal and interpolate the actual UVs.
  let upright = all(c == vec2f(1, 0)) && all(pair(quad.tr) == vec2f(pair(quad.br).x, pair(quad.tl).y))
    && all(pair(quad.bl) == vec2f(pair(quad.tl).x, pair(quad.br).y)) && all(b > a);
  var p = select(a - 1, b + 1, corner == vec2u(1));
  if (!upright) {
    let corners = array(quad.tl, quad.tr, quad.bl, quad.br);
    let fixed = select(pair(quad.fixedTl), pair(quad.fixedBr), corner == vec2u(1));
    let v = pair(corners[corner.x + 2u * corner.y]) / 32 * scale + fixed / 16;
    let r = vec2f(c.x * v.x - c.y * v.y, c.y * v.x + c.x * v.y);
    p = (record.at + r) * view.scale + view.shift;
  }
  let gamma = view.dash.x / record.scale;
  let haloSoft = (paint.blur * 1.19 / 8 + view.dash.x) / record.scale;
  let edge = (6 - paint.width / record.scale) / 8;
  out.rect = vec4f(quad.x, quad.y, quad.w, quad.h);
  out.image = vec4u(quad.texels, quad.size, quad.kind, select(0u, 1u, view.dash.y == 0 && (flags & 1) == 0));
  out.colors = vec2u(fill, halo);
  out.opacity = paint.opacity * paint.shown;
  out.edge = vec4f(gamma, haloSoft, edge, 0);
  out.uv = vec2f(corner);
  if (view.globe[6].w != 0) {
    let fixed = select(pair(quad.fixedTl), pair(quad.fixedBr), corner == vec2u(1));
    let v = pair(array(quad.tl, quad.tr, quad.bl, quad.br)[corner.x + 2u * corner.y]) / 32 * scale + fixed / 16;
    out.position = moved(record.at, vec2f(c.x * v.x - c.y * v.y, c.y * v.x + c.x * v.y));
  } else {
    out.position = vec4f((p / view.size * 2 - 1) * vec2f(1, -1), 0, 1);
    out.ends = vec4f(a, b);
    out.edge.w = select(0., 1., upright);
  }
  return out;
}
// Adjacent glyph bytes share a word unless the first is its last byte.
fn glyphPair(base: u32, i: u32) -> vec2f {
  let at = base + i / 4;
  let word = texels[at];
  let shift = (i % 4) * 8;
  var next = word >> (shift + 8);
  if (shift == 24) { next = texels[at + 1]; }
  return vec2f(vec2u(word >> shift, next) & vec2u(255)) / 255;
}
fn icon(base: u32, size: vec2i, x: i32, y: i32) -> vec4f {
  let p = clamp(vec2i(x, y), vec2i(0), size - 1);
  return unpack4x8unorm(texels[base + u32(p.y * size.x + p.x)]);
}
@fragment fn fragment(in: Out) -> @location(0) vec4f {
  let p = in.position.xy;
  let a = in.ends.xy;
  let b = in.ends.zw;
  var uv = in.uv;
  if (in.edge.w != 0) {
    if (p.x < a.x || p.x >= b.x || p.y <= a.y || p.y > b.y) { discard; }
    uv = (p - a) / (b - a);
  }
  let base = in.image.x;
  let size = vec2i(i32(in.image.y & 0xffff), i32(in.image.y >> 16));
  let kind = in.image.z;
  // An edge is as soft on the ground of a globe, whatever its distance.
  let depth = 1 / in.position.w;
  let opacity = in.opacity;
  let t = in.rect.xy + uv * in.rect.zw;
  if (kind == 2 && in.image.w != 0) {
    let i = vec2i(floor(t));
    return icon(base, size, i.x, i.y) * opacity;
  }
  let corner = floor(t - 0.5);
  let f = t - 0.5 - corner;
  let i = vec2i(corner);
  var distance = 0.0;
  if (kind == 0) {
    let j = clamp(i, vec2i(-1), size - 3) + 1;
    let at = u32(j.y * size.x + j.x);
    let top = glyphPair(base, at);
    let bottom = glyphPair(base, at + u32(size.x));
    distance = mix(mix(top.x, top.y, f.x), mix(bottom.x, bottom.y, f.x), f.y);
  } else {
    let color = mix(mix(icon(base, size, i.x, i.y), icon(base, size, i.x + 1, i.y), f.x),
      mix(icon(base, size, i.x, i.y + 1), icon(base, size, i.x + 1, i.y + 1), f.x), f.y);
    if (kind == 2) { return color * opacity; }
    distance = color.a;
  }
  var fill = vec4f();
  var halo = vec4f();
  if (in.colors.x != 0) { fill = unpack4x8unorm(in.colors.x) * opacity * smoothstep(0.75 - in.edge.x * depth, 0.75 + in.edge.x * depth, distance); }
  if (in.colors.y != 0) {
    let soft = in.edge.y * depth;
    halo = unpack4x8unorm(in.colors.y) * opacity * min(smoothstep(in.edge.z - soft, in.edge.z + soft, distance), 1 - smoothstep(0.75, 0.75 + 2 * soft, distance));
  }
  return fill + (1 - fill.a) * halo;
}`;
const LABEL = label();

const decoder = new TextDecoder();
function parse(bytes: Uint8Array<ArrayBuffer>): [Header, Uint8Array<ArrayBuffer>] {
  const n = new DataView(bytes.buffer, bytes.byteOffset).getUint32(0, true);
  return [JSON.parse(decoder.decode(bytes.subarray(4, 4 + n))) as Header, bytes.subarray(4 + n)];
}

/** The position, the extrusion, the distance along the line, how much longer an offset makes it, and the slot. */
const STRIP: [GPUVertexFormat, number][] = [['float32x2', 0], ['sint8x4', 8], ['float32', 12], ['float32', 16], ['uint32', 20]];
/** With the progress and the row of the gradient. */
const GRADED: [GPUVertexFormat, number][] = [...STRIP.slice(0, 4), ['float32', 20], ['uint32', 24], ['uint32', 28]];

const FULL_VIEW = { x: 0, y: 0, scale: 1 };
const QUAD = [0, 1, 2, 0, 2, 3];
const SQUARES = 96;
function putClip(data: Float32Array, at: number, sx: number, sy: number, tx: number, ty: number, width: number, height: number) {
  data[at] = 2 * sx / width;
  data[at + 1] = -2 * sy / height;
  data[at + 2] = 2 * tx / width - 1;
  data[at + 3] = 1 - 2 * ty / height;
}
const cellCorners = (globe: number[]) => globe[24]! * (globe[24]! + globe[25]! + globe[26]!) * 6;

const SHEET = GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_SRC;

export class Executor {
  readonly #device: GPUDevice;
  readonly #context: GPUCanvasContext;
  readonly #pipelines: Record<Kind, GPURenderPipeline>;
  readonly #heatSpans: GPURenderPipeline;
  readonly #meshes = new Map<number, Mesh>();
  #stencil?: GPUTexture;
  #stencilView?: GPUTextureView;
  #depth?: GPUTexture;
  #depthView?: GPUTextureView;
  /** The distance of the ground without buildings, for circles that it may hide. */
  #distances?: GPUTexture;
  readonly #liftedPipelines: Partial<Record<string, GPURenderPipeline>> = {};
  readonly #liftedPipeline: (samples: 1 | 4, bent: boolean, hides: boolean) => GPURenderPipeline;
  /** The distance of the far sides of buildings, for the marks that they hide. */
  #farSides?: GPUTexture;
  readonly #farSidesLayout: GPUBindGroupLayout;
  readonly #facesLayout: GPUBindGroupLayout;
  readonly #patternsLayout: GPUBindGroupLayout;
  readonly #patternedPipeline: (samples: 1 | 4, globe: boolean) => GPURenderPipeline;
  readonly #patterned: Record<string, GPURenderPipeline> = {};
  readonly #farSidesPipeline: (globe: boolean) => GPURenderPipeline;
  readonly #farSidesPipelines: GPURenderPipeline[] = [];
  readonly #hidingPipeline: (kind: 'label' | 'point' | 'circle') => GPURenderPipeline;
  readonly #hidingPipelines: Partial<Record<Kind, GPURenderPipeline>> = {};
  /** Header.bent. */
  #bent?: GPUBuffer;
  readonly #bentPipeline: (samples: 1 | 4, mode: 'depth' | 'opaque' | 'shade', far: boolean) => GPURenderPipeline;
  #samples: 1 | 4 = 1;
  #msaa?: SceneMSAA;
  readonly #terrainPipeline: (samples: 1 | 4, mode: 'depth' | 'opaque' | 'shade', draped: boolean) => GPURenderPipeline;

  /** Change coverage sampling for terrain and buildings on the next draw. */
  setSceneSamples(samples: 1 | 4) {
    if (samples !== 1 && samples !== 4) throw new RangeError('Scene samples must be 1 or 4');
    this.#samples = samples;
  }

  #ground?: GroundMaps;
  /** Number of times this executor repainted its flat map texture. */
  groundPasses = 0;
  #effects?: GroundEffects;
  get effectPasses() { return this.#effects?.passes ?? 0; }
  get effectRestores() { return this.#effects?.cachedPasses ?? 0; }
  readonly #noDarkness: GPUTextureView;
  readonly #composites: Composites;
  #groundLighting = 0;

  /** Apply slope lighting to the composed ground on the next draw. */
  setGroundLighting(mix: number) {
    if (!(mix >= 0 && mix <= 1)) throw new RangeError('Ground lighting must be between 0 and 1');
    this.#groundLighting = mix;
  }
  readonly #buildingPipelines: (samples: 1 | 4, globe: boolean) => GPURenderPipeline[];
  readonly #building: Partial<Record<string, GPURenderPipeline[]>> = {};
  readonly #noCover: GPUTextureView;
  readonly #zeroClass: GPUBuffer;
  readonly #nearestSampler: GPUSampler;
  readonly #linearSampler: GPUSampler;
  #images = new Map<number, Image>();
  /** The sums of the kernels of each heatmap of the frame. */
  #densities: Density[] = [];
  /** Number of density passes actually encoded, across all heatmap layers. */
  densityPasses = 0;
  #coverPipeline?: GPURenderPipeline;
  #globeCoverPipeline?: GPURenderPipeline;
  /** Of pictures on a globe, which need no vertices. */
  readonly #globePictures: Partial<Record<Kind, GPURenderPipeline>>;
  /** By size and tiles. */
  readonly #boundary: ProjectedBoundary;
  #projectedCovers = new Map<number, Ownership>();
  #covers: TileMask[] = [];
  #coverData = new Float32Array(0);
  #views?: { buffer: GPUBuffer; bind: GPUBindGroup };
  #viewData = new Float32Array(16 * 64);
  #viewWords = new Uint32Array(this.#viewData.buffer);
  #bentData = new Float32Array(0);
  readonly #offset = new Uint32Array(1);
  /** Prepared but not presented. The buffers still hold what is on screen. */
  #pending: PreparedFrame[] = [];
  #shown?: { header: Header; hits?: FrameHits };
  uploaded = 0;

  private constructor(device: GPUDevice, canvas: HTMLCanvasElement | OffscreenCanvas) {
    this.#device = device;
    this.#boundary = new ProjectedBoundary(device);
    this.#composites = new Composites(device, 'rgba8unorm');
    const context = canvas.getContext('webgpu');
    if (!context || !('configure' in context)) throw new Error('WebGPU canvas is unavailable');
    this.#context = context;
    this.#context.configure({
      device, format: 'rgba8unorm', alphaMode: 'premultiplied',
      usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.COPY_SRC,
    });
    const layout = (...buffers: GPUBufferBindingLayout[]) => device.createBindGroupLayout({
      entries: buffers.map((buffer, binding) => ({ binding, visibility: GPUShaderStage.VERTEX | GPUShaderStage.FRAGMENT, buffer })),
    });
    const both = GPUShaderStage.VERTEX | GPUShaderStage.FRAGMENT;
    const view = device.createBindGroupLayout({ entries: [
      { binding: 0, visibility: both, buffer: { type: 'uniform', hasDynamicOffset: true } },
      { binding: 1, visibility: GPUShaderStage.FRAGMENT, texture: { sampleType: 'uint' } },
    ] });
    const faces = this.#facesLayout = device.createBindGroupLayout({ entries: [
      { binding: 0, visibility: GPUShaderStage.VERTEX, buffer: { type: 'read-only-storage' } }] });
    const farSides = this.#farSidesLayout = device.createBindGroupLayout({ entries: [
      { binding: 0, visibility: GPUShaderStage.VERTEX, texture: { sampleType: 'depth' } }] });
    this.#noCover = this.#coverTexture(1, 1).createView();
    this.#zeroClass = this.#buffer(4, GPUBufferUsage.STORAGE);
    this.#nearestSampler = device.createSampler({ minFilter: 'nearest', magFilter: 'nearest', addressModeU: 'clamp-to-edge', addressModeV: 'clamp-to-edge' });
    this.#linearSampler = device.createSampler({ minFilter: 'linear', magFilter: 'linear', addressModeU: 'clamp-to-edge', addressModeV: 'clamp-to-edge' });
    this.#noDarkness = device.createTexture({ size: [1, 1], format: 'r8unorm', usage: GPUTextureUsage.TEXTURE_BINDING }).createView();
    const patterns = this.#patternsLayout = device.createBindGroupLayout({ entries: [
      { binding: 0, visibility: GPUShaderStage.VERTEX, buffer: { type: 'read-only-storage' } },
      { binding: 1, visibility: GPUShaderStage.FRAGMENT, buffer: { type: 'read-only-storage' } },
    ] });
    const shadowLayout = device.createBindGroupLayout({ entries: [
      { binding: 0, visibility: GPUShaderStage.FRAGMENT, texture: {} },
    ] });
    const pipeline = (code: string, storages: number, formats: [GPUVertexFormat, number][], stencil: GPUStencilFaceState,
      { over = 'one-minus-src-alpha', mode = 'shade', count = 1, textured = false, sheet = 0, stencilMask = 0xff, distances, bent = false, entryPoint, hides = false }: { over?: GPUBlendFactor; mode?: 'shade' | 'depth' | 'opaque'; count?: number; textured?: boolean; sheet?: number; stencilMask?: number; distances?: 1 | 4; bent?: boolean; hides?: boolean; entryPoint?: string } = {}) => {
      const module = device.createShaderModule({ code });
      const readOnly = { type: 'read-only-storage' as const };
      const storage = Array.from({ length: storages }, () => readOnly);
      const groups = [view];
      if (textured) groups.push(device.createBindGroupLayout({ entries: [
        { binding: 0, visibility: GPUShaderStage.FRAGMENT, buffer: readOnly },
        { binding: 1, visibility: GPUShaderStage.FRAGMENT, texture: {} },
        { binding: 2, visibility: GPUShaderStage.FRAGMENT, texture: {} },
        { binding: 3, visibility: GPUShaderStage.FRAGMENT, sampler: {} },
        { binding: 4, visibility: GPUShaderStage.FRAGMENT, sampler: {} },
      ] }));
      if (storages) groups.push(layout(...storage));
      if (sheet) groups.push(layout(...Array.from({ length: sheet }, () => readOnly)));
      const flatBuilding = code === BUILDING || code === PATTERNED_BUILDING;
      const separateDepth = flatBuilding || code === PLANE;
      const depthOnly = separateDepth && mode === 'depth';
      if (flatBuilding) groups.push(faces);
      if (flatBuilding && !depthOnly) groups.push(shadowLayout);
      if (code === PATTERNED_BUILDING || code === PATTERNED_GLOBE_BUILDING) groups.push(patterns);
      if (distances) groups.push(device.createBindGroupLayout({ entries: [
        ...[0, 1].map(binding => ({ binding, visibility: GPUShaderStage.VERTEX, buffer: readOnly })),
        { binding: 2, visibility: GPUShaderStage.VERTEX, texture: { sampleType: 'depth', multisampled: distances === 4 } },
        ...(bent ? [{ binding: 3, visibility: GPUShaderStage.VERTEX, buffer: { type: 'uniform' as const } }] : []),
      ] }));
      if (hides) groups.push(farSides);
      if (code === DRAPE || code === GLOBE_TERRAIN) groups.push(device.createBindGroupLayout({ entries: [
        ...Array.from({ length: MOST }, (_, binding) => ({ binding, visibility: GPUShaderStage.FRAGMENT, texture: {} })),
        { binding: MOST, visibility: GPUShaderStage.FRAGMENT, sampler: {} },
        ...Array.from({ length: MOST }, (_, i) => ({ binding: MOST + 1 + i, visibility: GPUShaderStage.FRAGMENT, texture: {} })),
      ] }));
      if (code === GLOBE_TERRAIN) groups.push(layout({ type: 'uniform' }));
      return device.createRenderPipeline({
        layout: device.createPipelineLayout({ bindGroupLayouts: groups }),
        vertex: {
          module, entryPoint: separateDepth ? depthOnly ? 'depthVs' : 'vs' : entryPoint,
          buffers: formats.length ? [{
            arrayStride: formats[0]![0] === 'uint32x2' ? 8 : formats.at(-1)![1] + (textured ? 12 : formats.at(-1)![0] === 'float32x2' ? 8 : 4),
            stepMode: formats[0]![0] === 'uint32x2' || code === CIRCLE || code === POINT || distances || hides ? 'instance' : 'vertex',
            attributes: formats.map(([format, offset], shaderLocation) => ({ shaderLocation, offset, format })),
          }] : [],
        },
        multisample: { count },
        depthStencil: flatBuilding || code === GLOBE_BUILDING || code === PATTERNED_GLOBE_BUILDING || code === PLANE || code === DRAPE || code === GLOBE_TERRAIN ? {
          format: 'depth24plus-stencil8', depthWriteEnabled: mode !== 'shade',
          depthCompare: mode === 'opaque' ? 'less' : mode === 'depth' ? 'less-equal' : 'equal',
          stencilReadMask: stencilMask, stencilWriteMask: stencilMask, stencilFront: stencil, stencilBack: stencil,
        } : { format: 'stencil8', stencilFront: stencil, stencilBack: stencil },
        fragment: {
          module, entryPoint: separateDepth ? depthOnly ? 'depthFs' : 'fs' : undefined,
          targets: [{
            format: 'rgba8unorm',
            ...(mode === 'depth' ? { writeMask: 0 } : {}),
            blend: {
              color: { srcFactor: 'one', dstFactor: over },
              alpha: { srcFactor: 'one', dstFactor: 'one-minus-src-alpha' },
            },
          }],
        },
      });
    };
    // First find the nearest surface, then blend it once even for coincident
    // triangles. Terrain uses stencil bit 0 and extrusions use bit 1 so both
    // share one merged 3D render pass without clearing stencil between them.
    const formats: [GPUVertexFormat, number][] = [['float32x3', 0], ['uint32', 12]];
    const onGlobe: typeof formats = [['float32x3', 0], ['unorm8x4', 12], ['snorm8x4', 16], ['unorm8x4', 20]];
    const terrain = new Map<string, GPURenderPipeline>();
    this.#terrainPipeline = (samples, mode, draped) => {
      const key = [samples, mode, draped].join('/');
      let result = terrain.get(key);
      if (!result) {
        result = pipeline(draped ? DRAPE : PLANE, 0, formats,
          mode === 'shade' ? { compare: 'not-equal', passOp: 'replace' } : {},
          { mode, count: samples, stencilMask: mode === 'shade' ? 0x01 : 0 });
        terrain.set(key, result);
      }
      return result;
    };
    const points: [GPUVertexFormat, number][] = [['float32x2', 0], ['uint32', 8]];
    const circles: typeof points = [['float32x4', 0], ['unorm8x4', 16], ['unorm8x4', 20], ['float32', 24], ['float32', 28]];
    this.#liftedPipeline = (samples, bent, hides) => this.#liftedPipelines[`${samples}/${bent}/${hides}`] ??= pipeline(
      point(samples === 4 ? 'texture_depth_multisampled_2d' : 'texture_depth_2d', bent, hides), 6,
      points, {}, { distances: samples, bent, hides });
    this.#hidingPipeline = kind => this.#hidingPipelines[kind] ??= kind === 'label' ? pipeline(label(true), 2, [['uint32x2', 0]], {}, { sheet: 2, hides: true })
      : kind === 'point' ? pipeline(point('', false, true), 6, points, {}, { hides: true }) : pipeline(circle(true), 0, circles, {}, { hides: true });
    this.#farSidesPipeline = globe => this.#farSidesPipelines[+globe] ??= (() => {
      const module = device.createShaderModule({ code: globe ? GLOBE_BUILDING : BUILDING });
      const attributes = onGlobe.map(([format, offset], shaderLocation) => ({ format, offset, shaderLocation }));
      return device.createRenderPipeline({
        layout: device.createPipelineLayout({ bindGroupLayouts: globe ? [view] : [view, faces] }),
        vertex: { module, entryPoint: globe ? 'vs' : 'depthVs', buffers: globe ? [{ arrayStride: 24, attributes }] : [] },
        // Only what faces away from the camera.
        primitive: { frontFace: 'cw', cullMode: 'front' },
        depthStencil: { format: 'depth32float', depthWriteEnabled: true, depthCompare: 'less' },
        // Globe fragments clip at the horizon. Flat depth needs no shading or shadow texture.
        ...(globe ? { fragment: { module, targets: [] } } : {}),
      });
    })();
    this.#bentPipeline = (count, mode, far) => {
      const key = ['bent', count, mode, far].join('/');
      let result = terrain.get(key);
      if (!result) {
        result = pipeline(GLOBE_TERRAIN, 0, formats, mode === 'shade' ? { compare: 'not-equal', passOp: 'replace' } : {},
          { mode, count, stencilMask: mode === 'shade' ? 0x01 : 0, entryPoint: far ? 'distant' : 'nearby' });
        terrain.set(key, result);
      }
      return result;
    };
    this.#buildingPipelines = (count, globe) => {
      const code = globe ? GLOBE_BUILDING : BUILDING;
      const vertex = globe ? onGlobe : [];
      return [pipeline(code, 0, vertex, {}, { mode: 'depth', count, stencilMask: 0 }),
        pipeline(code, 0, vertex, { compare: 'not-equal', passOp: 'replace' }, { count, stencilMask: 0x02 })];
    };
    this.#patternedPipeline = (count, globe) => this.#patterned[`${count}/${globe}`] ??=
      pipeline(globe ? PATTERNED_GLOBE_BUILDING : PATTERNED_BUILDING, 0, globe ? onGlobe : [], { compare: 'not-equal', passOp: 'replace' }, { count, stencilMask: 0x02 });
    const textured = (code: string, corners = true) =>
      pipeline(code, 0, corners ? [['float32x2', 0], ['float32x3', 8]] : [], {}, { textured: true });
    const heat = (code: string, layouts: GPUBindGroupLayout[], arrayStride: number, attributes: GPUVertexAttribute[]) => {
      const module = device.createShaderModule({ code });
      const add: GPUBlendComponent = { srcFactor: 'one', dstFactor: 'one' };
      return device.createRenderPipeline({
        layout: device.createPipelineLayout({ bindGroupLayouts: [view, ...layouts] }),
        vertex: { module, buffers: [{ arrayStride, stepMode: 'instance', attributes }] },
        fragment: { module, targets: [{ format: 'r16float', blend: { color: add, alpha: add } }] },
      });
    };
    this.#heatSpans = heat(pictures.heatSpans(PLACE), [], 32, [
      { shaderLocation: 0, offset: 0, format: 'float32x4' }, { shaderLocation: 1, offset: 16, format: 'float32x4' }]);
    this.#globePictures = {
      raster: textured(pictures.raster(PLACE, true), false),
      hillshade: textured(pictures.hillshade(PLACE, true), false),
      relief: textured(pictures.relief(PLACE, true), false),
    };
    this.#pipelines = {
      // Where a transition folds the ground, it shows once.
      globe: pipeline(GLOBE, 0, [], { compare: 'not-equal', passOp: 'replace' }),
      air: pipeline(AIR, 0, [], {}, { over: 'one-minus-src' }),
      raster: textured(pictures.raster(PLACE)),
      hillshade: textured(pictures.hillshade(PLACE)),
      relief: textured(pictures.relief(PLACE)),
      heatmap: textured(pictures.heatmap(PLACE), false),
      kernel: heat(pictures.kernel(VIEW), [layout({ type: 'read-only-storage' }, { type: 'read-only-storage' })], 12, [
        { shaderLocation: 0, offset: 0, format: 'float32x2' }, { shaderLocation: 1, offset: 8, format: 'uint32' }]),
      background: pipeline(BACKGROUND, 0, [], {}),
      circle: pipeline(CIRCLE, 0, circles, {}),
      point: pipeline(POINT, 6, points, {}),
      fill: pipeline(FILL, 2, [['float32x2', 0], ['uint32', 8]], { passOp: 'replace' }),
      outline: pipeline(OUTLINE, 3, [], { compare: 'not-equal' }),
      line: pipeline(LINE, 4, [['float32x2', 0], ['sint8x4', 8], ['uint32', 12]], {}),
      dash: pipeline(repeats.strip(COLOR_VIEW, 'dash'), 6, STRIP, {}, { sheet: 1 }),
      linePattern: pipeline(repeats.strip(VIEW, 'linePattern'), 6, STRIP, {}, { sheet: 1 }),
      gradient: pipeline(repeats.strip(VIEW, 'gradient'), 6, GRADED, {}, { sheet: 1 }),
      projectedFillPattern: pipeline(repeats.fillPattern(COLOR_VIEW, true), 4,
        [['float32x2', 0], ['uint32', 8], ['float32x2', 12]], {}, { sheet: 1 }),
      projectedOutlinePattern: pipeline(repeats.outlinePattern(edges(5), true), 5, [], {}, { sheet: 1 }),
      fillPattern: pipeline(repeats.fillPattern(COLOR_VIEW), 4, [['float32x2', 0], ['uint32', 8]], {}, { sheet: 1 }),
      outlinePattern: pipeline(repeats.outlinePattern(EDGES), 5, [], {}, { sheet: 1 }),
      sheets: pipeline(repeats.sheets(PLACE), 0, [], {}, { sheet: 1 }),
      world: pipeline(repeats.world(PLACE), 0, [], {}),
      label: pipeline(LABEL, 2, [['uint32x2', 0]], {}, { sheet: 2 }),
    };
  }

  /** `onError` receives errors that WebGPU reports after a call has returned. By default they are logged. */
  static async create(canvas: HTMLCanvasElement | OffscreenCanvas, onError = (error: GPUError) => console.error(error.message)): Promise<Executor> {
    const adapter = await navigator.gpu?.requestAdapter();
    if (!adapter) throw new Error('WebGPU is unavailable');
    // The buildings of a tile are one storage buffer. Allow it to be as large as any other buffer.
    const { maxStorageBufferBindingSize } = adapter.limits;
    const device = await adapter.requestDevice({ requiredLimits: { maxStorageBufferBindingSize: Math.min(maxStorageBufferBindingSize, 256 << 20) } });
    device.addEventListener('uncapturederror', event => onError(event.error));
    try {
      return new Executor(device, canvas);
    } catch (error) {
      device.destroy();
      throw error;
    }
  }

  /** Whether pictures leave the canvas. Some systems run every command without an error and hand over an empty one. */
  reaches(canvas: OffscreenCanvas): boolean {
    const encoder = this.#device.createCommandEncoder();
    encoder.beginRenderPass({ colorAttachments: [{
      view: this.#context.getCurrentTexture().createView(), clearValue: [1, 0, 1, 1], loadOp: 'clear', storeOp: 'store',
    }] }).end();
    this.#device.queue.submit([encoder.finish()]);
    const bitmap = canvas.transferToImageBitmap();
    const read = new OffscreenCanvas(1, 1).getContext('2d')!;
    read.drawImage(bitmap, 0, 0);
    bitmap.close();
    const [r, g, b, a] = read.getImageData(0, 0, 1, 1).data;
    return r! > 200 && g! < 50 && b! > 200 && a === 255;
  }

  /** Layers that the presented frame leaves out, and why. */
  get skipped() { return this.#shown!.header.skipped; }
  /** Whether another frame should follow, because something is still changing with time. */
  get pending() { return this.#shown!.header.pending; }

  /** Glyphs and icons in the presented frame, counting each pass. */
  get quads() { return this.#shown!.header.draws.reduce((n, d) => d.label ? n + d.pieces[0]![1] : n, 0); }

  /** The greatest width and height of a picture. */
  get maxSize() { return this.#device.limits.maxTextureDimension2D; }
  get lost() { return this.#device.lost; }
  get info() { return this.#device.adapterInfo; }

  /** Accept a frame without touching the screen, its buffers or its hits. */
  prepare(frame: PreparedFrame) { this.#pending.push(frame); }

  /** Show the newest prepared frame. Frames it overtakes still contribute their uploads. */
  present() {
    this.uploaded = 0;
    this.#drain();
    this.redraw();
  }

  #drain() {
    const pending = this.#pending;
    this.#pending = [];
    let i = 0;
    try {
      for (; i < pending.length; ++i) {
        const { bytes, hits } = pending[i]!;
        const header = this.#upload(bytes);
        this.#shown?.hits?.free();
        this.#shown = { header, hits };
      }
    } finally {
      for (; i < pending.length; ++i) pending[i]!.hits?.free();
    }
  }

  #upload(bytes: Uint8Array<ArrayBuffer>): Header {
    const [header, payload] = parse(bytes);
    // A skipped frame can contain the only write to a road's paint buffer.
    // Keep invalidation until the texture has actually been repainted.
    const cache = this.#ground;
    if (cache && (header.writes.some(w => cache.meshes.has(w.mesh))
        || header.resizes.some(r => cache.meshes.has(r.mesh)))) cache.draws = undefined;
    for (const d of this.#densities) {
      if (header.writes.some(w => d.kernels.has(w.mesh) || (w.mesh === d.spanMesh && w.offset + w.length > SPAN_OFFSET))
          || header.resizes.some(r => d.kernels.has(r.mesh))) d.inputs = undefined;
    }
    // Drops name resources of earlier frames only. Retire them before
    // allocating replacements, including when presenting several frames at once.
    for (const id of header.drops) {
      for (const buffer of Object.values(this.#meshes.get(id)!.buffers)) buffer.destroy();
      this.#meshes.delete(id);
    }
    for (const id of header.unusedImages) {
      this.#images.get(id)!.texture.destroy();
      this.#images.delete(id);
    }
    for (const c of header.creates) this.#create(c);
    for (const { mesh, sheet } of header.grows) this.#grow(this.#meshes.get(mesh)!, sheet);
    for (const { mesh: id, channel, size, classMode, classSize, packed } of header.resizes) {
      const mesh = this.#meshes.get(id)!;
      if (size !== undefined) {
        if (packed !== undefined) mesh.packed![channel] = packed;
        mesh.buffers[`shade${channel}`]!.destroy();
        mesh.buffers[`shade${channel}`] = this.#buffer(size, GPUBufferUsage.STORAGE);
        mesh.binds = {};
      }
      if (classMode !== undefined) {
        mesh.modes![channel] = classMode;
        mesh.buffers[`class${channel}`]?.destroy();
        if (classMode === 0) {
          mesh.buffers[`class${channel}`] = this.#buffer(classSize!, GPUBufferUsage.STORAGE);
        } else {
          delete mesh.buffers[`class${channel}`];
        }
        mesh.binds = {};
      }
    }
    // Each scattered write owns a different vertex buffer for this frame.
    // Submit before the next queued frame can overwrite or drop any of them.
    let scatter: GPUCommandEncoder | undefined;
    const sources: GPUBuffer[] = [];
    for (const w of header.writes) {
      const buffer = this.#meshes.get(w.mesh)!.buffers[w.buffer]!;
      if (w.scatterEnd !== undefined) {
        this.#effects?.invalidate(w.mesh, w.offset, w.scatterEnd - w.offset);
        scatter ??= this.#device.createCommandEncoder();
        const source = this.#buffer(w.length, GPUBufferUsage.STORAGE);
        sources.push(source);
        this.#device.queue.writeBuffer(source, 0, payload, w.start, w.length);
        this.#scatter(scatter, source, buffer);
      } else {
        this.#effects?.invalidate(w.mesh, w.offset, w.length);
        this.#device.queue.writeBuffer(buffer, w.offset, payload, w.start, w.length);
      }
    }
    if (scatter) {
      this.#device.queue.submit([scatter.finish()]);
      for (const source of sources) source.destroy();
    }
    for (const { image, start, width, height } of header.images) {
      const texture = this.#device.createTexture({ size: [width, height], format: 'rgba8unorm',
        usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST });
      this.#device.queue.writeTexture({ texture }, payload, { offset: start, bytesPerRow: width * 4 }, [width, height]);
      this.#images.set(image, { texture, view: texture.createView() });
    }
    // A payload offset can be reused for a different camera. Refresh these
    // textures on every new frame, keeping them for redraws of this frame.
    for (const [i, { texture }] of this.#projectedCovers) {
      const cover = header.covers[i];
      if (!cover || Array.isArray(cover) || texture.width !== header.width || texture.height !== header.height
        || texture.format !== (cover.uv ? 'rg32uint' : 'r16uint')) {
        texture.destroy();
        this.#projectedCovers.delete(i);
      }
    }
    header.covers.forEach((cover, i) => {
      if (Array.isArray(cover)) return;
      const { width, height } = header;
      let texture = this.#projectedCovers.get(i)?.texture;
      if (!texture) {
        texture = this.#device.createTexture({
          size: [width, height], format: cover.uv ? 'rg32uint' : 'r16uint',
          usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST,
        });
        this.#projectedCovers.set(i, { texture, view: texture.createView() });
      }
      if (cache) cache.draws = undefined;
      const bytesPerRow = cover.uv ? width * 8 : Math.ceil(width / 2) * 4;
      this.#device.queue.writeTexture({ texture }, payload, { offset: cover.pixels, bytesPerRow }, [width, height]);
    });
    this.#boundary.prepare(header, payload);
    this.uploaded += payload.byteLength;
    return header;
  }

  /**
   * Edit, prepare and present without returning to the event loop. Nobody can ask for the hits of
   * the old frame in between, so they are given up first instead of being built for nothing.
   *
   * If the edit is rejected, this presents the current state again and throws. If the frame cannot
   * be prepared, the old picture stays without hits, and the host must show another, such as one
   * from the CPU.
   */
  change(core: { gpuFrame(): PreparedFrame }, edit: () => void) {
    this.uploaded = 0;
    // Skipped frames can contain writes needed by the next frame.
    this.#drain();
    // Keep the released handle until a new frame succeeds. Its at() reports
    // a failed presentation, while a frame without queries simply returns [].
    this.#shown?.hits?.free();
    const draw = () => {
      this.prepare(core.gpuFrame());
      this.#drain();
      this.redraw();
    };
    try {
      edit();
    } catch (error) {
      // What went wrong first matters more than that no frame follows.
      try { draw(); } catch { /* The same trouble. */ }
      throw error;
    }
    draw();
  }

  /** Forget everything, so that the frames of another core can follow. */
  reset() {
    for (const { hits } of this.#pending) hits?.free();
    this.#pending = [];
    this.#shown?.hits?.free();
    for (const { buffers } of this.#meshes.values()) for (const buffer of Object.values(buffers)) buffer.destroy();
    for (const { texture } of this.#images.values()) texture.destroy();
    for (const map of [this.#meshes, this.#images]) map.clear();
    for (const { texture, places } of this.#covers) {
      texture.destroy();
      places.destroy();
    }
    this.#covers = [];
    for (const { texture } of this.#projectedCovers.values()) texture.destroy();
    this.#projectedCovers.clear();
    this.#ground?.destroy();
    this.#ground = undefined;
    this.#effects?.release();
    for (const d of this.#densities) d.texture.destroy();
    this.#densities = [];
  }

  #within([sx, sy, tx, ty]: [number, number, number, number], { x, y, scale }: Region): [number, number, number, number] {
    return [sx * scale, sy * scale, (tx - x) * scale, (ty - y) * scale];
  }

  /** Adjust the first two clip-space rows of GlobeCamera::numbers for a ground region. */
  #adjustGlobe(data: number[] | Float32Array, at: number, globe: number[], { x, y, scale }: Region) {
    const { width, height, map } = this.#shown!.header;
    const a = (map?.size[0] ?? width) * scale / width;
    const b = (map?.size[1] ?? height) * scale / height;
    const left = a - 2 * x * scale / width - 1;
    const top = 1 - b + 2 * y * scale / height;
    for (let k = 0; k < 4; k++) {
      data[at + k] = globe[k]! * a + globe[k + 12]! * left;
      data[at + 4 + k] = globe[k + 4]! * b + globe[k + 12]! * top;
    }
  }

  /** The same for a turn around the middle of the picture of the ground, which the shader adds to that of the output. */
  #turnedWithin([c, s, x, y]: [number, number, number, number], region: Region, width: number, height: number) {
    const [mx, my] = this.#shown!.header.map?.margin ?? [0, 0];
    const { scale } = region;
    return [c * scale, s * scale, (x + mx + width / 2 - region.x) * scale - width / 2, (y + my + height / 2 - region.y) * scale - height / 2];
  }

  /** The uniforms of all draws for one picture of the ground, or for the view itself. */
  #place(start: number, region: Region, parts: Region[], ray: number[] | undefined) {
    const { width, height, draws, drape, projectedDrape, map, groups, bent, pixelRatio } = this.#shown!.header;
    const data = this.#viewData, whole = this.#viewWords;
    const ratio = pixelRatio * region.scale;
    // Without a draped ground, the shadow masks are in the tilted view.
    const shadowsTilt = draws.some(d => d.kind === 'effects' && d.tilt);
    const mx = map?.margin[0] ?? 0, my = map?.margin[1] ?? 0;
    // Each draw has a zeroed 256-byte slot. Write the common prefix once, then the
    // fields of View or SurfaceView, without constructing arrays for each draw.
    for (let i = 0; i < draws.length; i++) {
      const at = start + i * 64;
      const d = draws[i]!;
      const { kind, toScreen, upright, globe, label, picture, grid, repeat, rotation, perspective, lift, globeLight } = d;
      if (kind === 'background') {
        data.set(toScreen, at);
        continue;
      }
      // The rotation of effects already leads into the picture of the region.
      const area = upright || kind === 'terrain' || kind === 'extrusion' || (kind === 'effects' && rotation) ? FULL_VIEW : region;
      const sx = toScreen[0] * area.scale, sy = toScreen[1] * area.scale;
      const tx = (toScreen[2] - area.x) * area.scale, ty = (toScreen[3] - area.y) * area.scale;
      const point = kind === 'point' && !globe;
      if (d.air || lift || point || (label && !globe)) {
        data[at] = sx;
        data[at + 1] = sy;
        data[at + 2] = tx;
        data[at + 3] = ty;
      } else putClip(data, at, sx, sy, tx, ty, width, height);
      data[at + 6] = width;
      data[at + 7] = height;
      if (d.air) {
        data.set(d.air, at + 4);
        data.set(d.tilt!, at + 8);
        continue;
      }
      if (lift) {
        data.set(d.onGround!, at + 8);
        data[at + 12] = ratio;
      } else if (!point) {
        data[at + 4] = 2 * ratio / width;
        data[at + 5] = -2 * ratio / height;
        if (label) {
          data[at + 8] = label.gamma / region.scale;
          data[at + 9] = +label.linear;
          data[at + 10] = +label.halo;
          data[at + 11] = +label.fill;
          data[at + 12] = ratio;
        } else if (perspective) {
          data.set(perspective, at + 8);
        } else if (rotation) {
          data[at + 8] = rotation[0] * region.scale;
          data[at + 9] = rotation[1] * region.scale;
          data[at + 10] = (rotation[2] + mx + width / 2 - region.x) * region.scale - width / 2;
          data[at + 11] = (rotation[3] + my + height / 2 - region.y) * region.scale - height / 2;
          if (d.tilt) data.set(d.tilt, at + 12);
        } else if (grid) {
          data.set(grid.camera, at + 8);
          data[at + 12] = this.#groundLighting;
          data[at + 13] = 2;
          data[at + 14] = grid.focus;
          data[at + 15] = grid.scale;
          data.set(grid.origin, at + 16);
          data.set(grid.x, at + 18);
          data.set(grid.y, at + 20);
        } else if (kind === 'terrain') {
          if (drape) data.set(drape, at + 8);
          data[at + 12] = this.#groundLighting;
          data[at + 13] = projectedDrape ? 3 : 1;
        } else if (globeLight) {
          data.set(globeLight.ambient, at + 8);
          data[at + 12] = +globeLight.explicitAmbient;
        } else {
          data[at + 12] = ratio;
          if (repeat?.soft) {
            data[at + 8] = repeat.along;
            data[at + 9] = repeat.shift!;
            data[at + 10] = repeat.soft;
            data[at + 11] = repeat.dash ? 0 : 1;
          } else if (picture) {
            data[at + 8] = +picture.nearest;
            data.set(picture.place, at + 9);
            data[at + 11] = Number(!!picture.direct);
          } else if (d.spanShift) {
            data[at + 8] = d.spanShift[0] - region.x;
            data[at + 9] = d.spanShift[1] - region.y;
          } else if (d.onGround) data.set(d.onGround, at + 8);
          else data[at + 8] = d.intensity ?? 0;
        }
      }
      if (kind === 'terrain') {
        data.set(d.base ?? GROUND, at + 44);
        for (let k = 0; k < parts.length; k++) {
          const part = parts[k]!, offset = at + 48 + k * 4;
          data[offset] = part.x - mx;
          data[offset + 1] = part.y - my;
          data[offset + 2] = part.scale;
          data[offset + 3] = 1;
        }
      }
      if (kind === 'extrusion' && ray) {
        data.set(ray, at + 60);
        if (d.heights) data[at + 63] = 1 / d.heights[1];
      }
      if (d.pattern?.corner) {
        data.set(d.pattern.corner, at + 16);
        data[at + 20] = d.pattern.along!;
        data[at + 21] = d.pattern.rise!;
      }
      if (d.ao) {
        data[at + 12] = d.shadow!;
        data.set(d.ao, at + 13);
        data[at + 15] = 0;
        data.set(d.sun!, at + 16);
        if (d.tilt) data.set(d.tilt, at + 20);
      }
      if (perspective && rotation) {
        data.set(d.heights!, at + 14);
        data.set(rotation, at + 24);
        const light = d.light;
        if (light) {
          data.set(light.dir, at + 28);
          data.set(light.ambient, at + 32);
          data.set(light.direct, at + 36);
          data[at + 40] = +light.explicitAmbient;
          data[at + 41] = light.gradient;
          data[at + 42] = d.bend ? 2 : 1;
          data[at + 43] = +shadowsTilt;
        }
        if (d.bend) data.set(d.bend, at + 48);
      }
      if (kind === 'heatmap') {
        data[at + 26] = 1 / region.scale;
        if (d.spanTilt) {
          const [sin, cos, focal, x, y] = d.spanTilt;
          data[at + 8] = d.spanShift![0] - x!;
          data[at + 9] = d.spanShift![1] - y!;
          data[at + 16] = sin!;
          data[at + 17] = cos!;
          data[at + 18] = focal!;
        }
      }
      if (!d.turn) continue;
      whole[at + 13] = d.owner?.[1] ?? 0;
      data.set(d.turn, at + 14);
      const offset = repeat?.offset ?? repeat?.gradient ?? picture?.under?.place;
      if (offset) data.set(offset, at + 16);
      else if (picture) data[at + 19] = 1;
      const color = d.color ?? repeat?.dash;
      if (color) data.set(color, at + 20);
      else data[at + 20] = +(picture?.under?.nearest ?? 0);
      data[at + 24] = repeat?.outlined ? -repeat.along : repeat?.along ?? d.disk ?? 0;
      const mesh = this.#meshes.get(d.mesh);
      if (mesh?.modes) whole[at + 25] = this.#modes(kind as Kind, mesh);
      if (globeLight) {
        data.set(globeLight.onGlobe, at + 16);
        data[at + 19] = globeLight.onMap[0]!;
        data.set(globeLight.direct, at + 20);
        data[at + 23] = globeLight.onMap[1]!;
        data[at + 24] = globeLight.onMap[2]!;
      }
      data[at + 26] = 1 / region.scale;
      if (globe) {
        data.set(globe, at + 28);
        if (bent && !globeLight && !upright) this.#adjustGlobe(data, at + 28, globe, region);
      } else if (lift) data.set(lift.numbers, at + 28);
    }
    // A second blend can amplify the device sampler's fractional-weight error.
    for (const group of groups) {
      if (group.blend === 'normal') continue;
      for (let i = group.first; i < group.end; ++i) {
        if (draws[i]!.kind === 'raster') data[start + i * 64 + 21] = 1;
      }
    }
  }

  #bindView(pass: GPURenderPassEncoder, bind: GPUBindGroup, index: number) {
    this.#offset[0] = index * 256;
    pass.setBindGroup(0, bind, this.#offset, 0, 1);
  }

  /** Draw the presented frame again, for example after the canvas was cleared. */
  redraw() {
    const { width, height, clear, draws, drape, map, covers, groups, bent, hidesMarks } = this.#shown!.header;
    const canvas = this.#context.canvas;
    if (canvas.width !== width || canvas.height !== height) Object.assign(canvas, { width, height });
    const parts = drape ? regions(map, width, height) : [{ x: map?.margin[0] ?? 0, y: map?.margin[1] ?? 0, scale: 1 }];
    const views = this.#view(draws.length * parts.length);
    const words = draws.length * parts.length * 64;
    if (this.#viewData.length < words) {
      this.#viewData = new Float32Array(Math.max(words, this.#viewData.length * 2));
      this.#viewWords = new Uint32Array(this.#viewData.buffer);
    }
    this.#viewData.fill(0, 0, words);
    // For flat Mercator views every tile has the same shadow offset in
    // device pixels per meter. Terrain uses different foundation elevations.
    const effectIndex = draws.findIndex(d => d.kind === 'effects');
    let effectEnd = effectIndex;
    while (draws[effectEnd]?.kind === 'effects') effectEnd++;
    const caster = effectIndex < 0 ? undefined : draws.slice(effectIndex, effectEnd)
      .find(d => d.shadow && d.pieces[0]![1] > 2 * (d.contacts ?? 0));
    let ray: number[] | undefined;
    if (caster && parts.length === 1 && !draws.some(d => d.grid)) {
      const [x, y] = caster.sun!;
      const [c, s] = caster.rotation!;
      ray = [x * c - y * s, x * s + y * c, caster.shadow!, 0];
    }
    for (let i = 0; i < parts.length; i++) this.#place(i * draws.length * 64, parts[i]!, parts, ray);
    this.#device.queue.writeBuffer(views.buffer, 0, this.#viewData, 0, words);
    if (bent) {
      if (bent.length > this.#bentData.length) {
        this.#bent?.destroy();
        this.#bentData = new Float32Array(bent.length);
        this.#bent = this.#buffer(bent.length * 4, GPUBufferUsage.UNIFORM);
      }
      this.#bentData.set(bent);
      this.#device.queue.writeBuffer(this.#bent!, 0, this.#bentData, 0, bent.length);
    }
    // Flat passes always clear and discard stencil. Allocate lazily so pure 3D or
    // cached-ground draped frames never create an unused stencil8 texture.
    const attachment = GPUTextureUsage.RENDER_ATTACHMENT;
    const transientUsage = attachment | (GPUTextureUsage.TRANSIENT_ATTACHMENT ?? 0);
    const stencilView = () => {
      if (this.#stencil?.width !== width || this.#stencil.height !== height) {
        this.#stencil?.destroy();
        this.#stencil = this.#device.createTexture({ size: [width, height], format: 'stencil8', usage: transientUsage });
        this.#stencilView = this.#stencil.createView();
      }
      return this.#stencilView!;
    };
    const encoder = this.#device.createCommandEncoder();
    // Tiles on a globe have no corners here.
    const owned = this.#cover(encoder, parts.flatMap(region =>
      !bent && !region.x && !region.y && region.scale === 1 ? covers :
      covers.map(tiles => !Array.isArray(tiles) ? tiles : tiles.map(([tile, corners, globe, turn, place]): Cover => {
        if (!globe) return [tile, corners.map(([x, y]) => [(x - region.x) * region.scale, (y - region.y) * region.scale])];
        const adjusted = bent ? globe.slice() : globe;
        if (bent) this.#adjustGlobe(adjusted, 0, globe, region);
        return [tile, [], adjusted, turn!, this.#within(place!, region)];
      }))), width, height, views.buffer, covers.length);
    let heats = new Map<number, Image>();
    const [r, g, b, a] = clear.map(v => v / 255) as Header['clear'];
    this.#composites.prepare(groups, width, height);
    // What stands on the ground comes after its picture, and can be a part of a layer.
    const part = (upright: boolean) => !drape ? groups.map((g, at) => ({ ...g, at })) : groups.flatMap((g, at) => {
      const own = draws.flatMap((d, i) => i >= g.first && i < g.end && !!d.upright === upright ? [i] : []);
      return own.length ? [{ ...g, first: own[0]!, end: own.at(-1)! + 1, at }] : [];
    });
    const [flatGroups, viewGroups] = [part(false), part(true)];
    const canvasTexture = this.#context.getCurrentTexture();
    const target = canvasTexture.createView();
    const begin = (loadOp: GPULoadOp) => encoder.beginRenderPass({
      colorAttachments: [{ view: target, clearValue: { r, g, b, a }, loadOp, storeOp: 'store' }],
      depthStencilAttachment: { view: stencilView(), stencilLoadOp: 'clear', stencilStoreOp: 'discard' },
    });
    const samples = this.#samples;
    const lastSurface = draws.findLastIndex(d => d.kind === 'extrusion' || d.kind === 'terrain');
    if (this.#depth && (this.#depth.width !== width || this.#depth.height !== height ||
        this.#depth.sampleCount !== samples || lastSurface < 0)) {
      this.#depth.destroy();
      this.#depth = undefined;
      this.#depthView = undefined;
      this.#msaa?.release();
    }
    // The layers have independent contact radii and intensities, but
    // all contribute to one max mask, composited once before the buildings.
    if (effectIndex < 0) this.#effects?.release();
    const effectLayers = (part: number) => draws.slice(effectIndex, effectEnd).map((d, i) => ({
      offset: (part * draws.length + effectIndex + i) * 256, vertices: this.#meshes.get(d.mesh)!.buffers.vertex!,
      rows: d.pieces[0]![1], contacts: d.contacts ?? 0, mesh: d.mesh,
      transform: [...this.#within(d.toScreen, parts[part]!), ...this.#turnedWithin(d.rotation!, parts[part]!, width, height)], shadow: d.shadow!, sun: d.sun!, ao: d.ao!,
      place: [parts[part]!.scale, d.tilt],
    }));
    if (effectIndex >= 0) {
      this.#effects ??= new GroundEffects(this.#device, this.#pipelines.fill.getBindGroupLayout(0));
      // Mask generation needs its own passes. Finish them before opening the flat pass.
      if (!drape) this.#effects.renderMask(encoder, width, height, views.bind, effectLayers(0), !!ray);
    }
    // The far sides of all buildings, whatever the order of the layers.
    let hiding: GPUBindGroup | undefined;
    if (!hidesMarks) {
      this.#farSides?.destroy();
      this.#farSides = undefined;
    } else {
      if (this.#farSides?.width !== width || this.#farSides.height !== height) {
        this.#farSides?.destroy();
        this.#farSides = this.#device.createTexture({ size: [width, height], format: 'depth32float',
          usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING });
      }
      const view = this.#farSides.createView();
      const pass = encoder.beginRenderPass({ colorAttachments: [], depthStencilAttachment: { view, depthClearValue: 1, depthLoadOp: 'clear', depthStoreOp: 'store' } });
      draws.forEach((d, j) => {
        if (d.kind !== 'extrusion') return;
        pass.setPipeline(this.#farSidesPipeline(!!d.globe));
        this.#bindView(pass, views.bind, j);
        const mesh = this.#meshes.get(d.mesh)!;
        if (d.globe) pass.setVertexBuffer(0, mesh.buffers.vertex!);
        else pass.setBindGroup(1, this.#faces(mesh));
        // Three rows of a face make six vertices.
        pass.draw(d.pieces[0]![1] * (d.globe ? 1 : 2));
      });
      pass.end();
      hiding = this.#device.createBindGroup({ layout: this.#farSidesLayout, entries: [{ binding: 0, resource: view }] });
    }
    // The same for all circles of a frame.
    let standsOn: GPUBindGroup | undefined;
    let state: PassState | undefined;
    const flat = (pass: GPURenderPassEncoder, i: number, part = 0) => {
      const { mesh: id, kind, mark, pieces, label, sheet, picture, owner, globe, clip: [x0, y0, x1, y1] } = draws[i]!;
      if (kind === 'kernel' || kind === 'extrusion' || kind === 'terrain' || kind === 'effects') return;
      const { lift } = draws[i]!;
      // What lies in the picture of the ground is below the buildings anyway.
      const stands = hiding && (!drape || draws[i]!.upright) && (kind === 'label' || kind === 'point' || kind === 'circle') && kind;
      const { x, y, scale } = draws[i]!.upright ? FULL_VIEW : parts[part]!;
      const left = Math.max(0, Math.round((x0 - x) * scale));
      const right = Math.min(width, Math.round((x1 - x) * scale));
      const top = Math.max(0, Math.round((y0 - y) * scale));
      const bottom = Math.min(height, Math.round((y1 - y) * scale));
      if (left >= right || top >= bottom) return;
      if (state?.pass !== pass) state = new PassState(pass);
      if (stands) state.bind(kind === 'label' || lift ? 3 : kind === 'point' ? 2 : 1, hiding!);
      if (lift) state.pipeline(this.#liftedPipeline(samples, !!bent, !!stands));
      else if (stands) state.pipeline(this.#hidingPipeline(stands));
      else state.pipeline(picture && globe && !pieces[0]![1] ? this.#globePictures[kind]! : this.#pipelines[kind]);
      state.scissor(left, top, right, bottom);
      this.#bindView(pass, owner ? owned[part * covers.length + owner[0]]! : views.bind, part * draws.length + i);
      if (kind === 'background' || kind === 'air') {
        pass.draw(3);
        return;
      }
      if (kind === 'globe') {
        state.stencil(mark);
        const { disk = 0 } = draws[i]!;
        pass.draw(disk > 0 ? 3 : disk < 0 ? cellCorners(globe!) : cellCorners(globe!) / globe![24]! * (globe![24]! + 1));
        return;
      }
      if (kind === 'world' || kind === 'sheets') {
        if (kind === 'sheets') state.bind(1, this.#texels(sheet));
        pass.draw(globe ? cellCorners(globe) : 6);
        return;
      }
      const mesh = this.#meshes.get(id)!;
      const { vertex, index } = mesh.buffers;
      if (kind === 'circle') {
        state.vertex(vertex!);
        pass.draw(6, pieces[0]![1]);
        return;
      }
      if (picture || kind === 'heatmap') {
        const image = picture ? this.#images.get(picture.image)! : heats.get(i)!;
        const numbers = picture ? this.#meshes.get(picture.numbers)!.buffers.vertex! : vertex!;
        const parent = picture?.under ? this.#images.get(picture.under.image)!.view : image.view;
        if (image.binding?.numbers !== numbers || image.binding.parent !== parent) {
          const bind = this.#device.createBindGroup({ layout: this.#pipelines[kind].getBindGroupLayout(1),
            entries: [{ binding: 0, resource: { buffer: numbers } }, { binding: 1, resource: image.view },
              { binding: 2, resource: parent },
              { binding: 3, resource: this.#nearestSampler }, { binding: 4, resource: this.#linearSampler }] });
          image.binding = { numbers, parent, bind };
        }
        state.bind(1, image.binding.bind);
        if (!picture) {
          pass.draw(globe && (draws[i]!.disk ?? 0) <= 0 ? cellCorners(globe) : 3);
          return;
        }
        if (globe && !pieces[0]![1]) {
          pass.draw(cellCorners(globe));
          return;
        }
        state.vertex(vertex!);
        for (const [first, count] of pieces) pass.draw(count, 1, first);
        return;
      }
      if (TEXTURED.includes(kind)) return;
      state.bind(1, mesh.binds[kind] ??= this.#bind(kind as Exclude<typeof kind, Textured>, mesh.buffers));
      state.stencil(mark);
      if (label) {
        const sheet = this.#meshes.get(label.sheet)!;
        state.bind(2, sheet.binds.label ??= this.#group(kind, 2, [sheet.buffers.quads!, sheet.buffers.texels!]));
        state.vertex(mesh.buffers.instance!);
        for (const [first, count] of pieces) pass.draw(6, count, 0, first);
        return;
      }
      if (kind === 'point') {
        state.vertex(vertex!);
        if (lift) {
          const ground = (id: number) => ({ buffer: this.#meshes.get(id)!.buffers.vertex! });
          state.bind(2, standsOn ??= this.#device.createBindGroup({
            layout: this.#liftedPipeline(samples, !!bent, !!hiding).getBindGroupLayout(2), entries: [
              { binding: 0, resource: ground(lift.near) }, { binding: 1, resource: ground(lift.far ?? lift.near) },
              { binding: 2, resource: this.#distances!.createView({ aspect: 'depth-only' }) },
              ...(bent ? [{ binding: 3, resource: { buffer: this.#bent! } }] : [])] }));
        }
        for (const [first, count] of pieces) pass.draw(draws[i]!.onGround?.[0] ? SQUARES : 6, count, 0, first);
        return;
      }
      if (sheet !== undefined) state.bind(2, this.#texels(sheet));
      if (kind === 'outline' || kind === 'outlinePattern' || kind === 'projectedOutlinePattern') {
        for (const [first, count] of pieces) pass.draw(count * 6, 1, first * 6);
        return;
      }
      if (!pieces.length) return;
      state.vertex(vertex!);
      pass.setIndexBuffer(index!, mesh.indexFormat ?? 'uint32');
      for (const [first, count] of pieces) pass.drawIndexed(count, 1, first);
    };
    // A layer that is composited as a whole has a pass of its own.
    const enter = (pass: GPURenderPassEncoder, i: number, groups = viewGroups) => {
      if (!groups.some(g => g.first === i)) return pass;
      pass.end();
      return this.#composites.begin(encoder, stencilView());
    };
    const leave = (pass: GPURenderPassEncoder, i: number, texture: GPUTexture, resume: (loadOp: GPULoadOp) => GPURenderPassEncoder, groups = viewGroups) => {
      const group = groups.find(g => g.end === i + 1);
      if (!group) return pass;
      pass.end();
      this.#composites.finish(encoder, texture, group, group.at);
      return resume('load');
    };
    // Render the ordinary fill, outline, line and dash draws in style order.
    // The transparent texture covers the same extent as the flat hit index.
    const kept = this.#ground;
    if (kept && (!drape || kept.width !== width || kept.height !== height || kept.textures.length !== parts.length)) {
      kept.destroy();
      this.#ground = undefined;
    }
    if (drape) {
      const ground = this.#ground ??= new GroundMaps(this.#device,
        this.#terrainPipeline(samples, 'opaque', true).getBindGroupLayout(1), parts.length, width, height);
      ground.darken(parts.map((_, part) => effectIndex < 0 ? this.#noDarkness
        : this.#effects!.renderMask(encoder, width, height, views.bind, effectLayers(part), !!ray, part)));
      // Transforms, clips, dashes and draw order can change without a mesh
      // write. Compare only the small draw descriptors, never vertex data.
      // Exclude `effects` so shadow/AO/building edits do not repaint the 2D ground map.
      const onMap = draws.filter(d => d.kind !== 'terrain' && d.kind !== 'extrusion' && d.kind !== 'effects' && !d.upright);
      const signature = [this.#shown!.header.pixelRatio, onMap, covers, flatGroups, parts, map?.size, !!bent];
      if (!sameInputs(signature, ground.draws)) {
        ground.views.forEach((view, part) => {
          heats = this.#heat(encoder, draws, views.bind, width, height, parts, part);
          const resume = (loadOp: GPULoadOp) => encoder.beginRenderPass({
            label: 'ground map',
            colorAttachments: [{ view, clearValue: [0, 0, 0, 0], loadOp, storeOp: 'store' }],
            depthStencilAttachment: { view: stencilView(), stencilLoadOp: 'clear', stencilStoreOp: 'discard' },
          });
          let pass = resume('clear');
          draws.forEach((draw, i) => {
            if (draw.upright) return;
            pass = enter(pass, i, flatGroups);
            flat(pass, i, part);
            pass = leave(pass, i, ground.textures[part]!, resume, flatGroups);
          });
          pass.end();
        });
        ground.shrink(encoder);
        ground.draws = signature;
        ground.meshes = new Set(onMap.map(d => d.mesh));
        // Glyph and icon texels can change without changing label instances.
        for (const draw of onMap) {
          if (draw.label) ground.meshes.add(draw.label.sheet);
          if (draw.sheet != null) ground.meshes.add(draw.sheet);
          if (draw.picture) ground.meshes.add(draw.picture.numbers);
        }
        this.groundPasses++;
      }
    } else heats = this.#heat(encoder, draws, views.bind, width, height, parts, 0);
    // The ground draws in a draped view have already gone into the map
    // texture. Only terrain, extrusions and what stands there remain in the main pass.
    const surface = (i: number) => draws[i]?.kind === 'extrusion' || draws[i]?.kind === 'terrain';
    const next = (i: number) => {
      if (drape) while (i < draws.length && !surface(i) && !draws[i]!.upright) i++;
      return i;
    };
    let pass: GPURenderPassEncoder | undefined;
    let hasDepth = false, haveRoofs = false, painted = false, begun = false;
    let shadowBind: GPUBindGroup | undefined, bentBind: GPUBindGroup | undefined;
    for (let i = next(0); i < draws.length;) {
      if (!surface(i)) {
        pass ??= begin(painted ? 'load' : 'clear');
        painted = true;
        if (draws[i]!.kind === 'effects') {
          this.#effects!.composite(pass);
          state?.afterComposite();
          i = effectEnd;
          continue;
        } else {
          pass = enter(pass, i);
          flat(pass, i);
          pass = leave(pass, i, canvasTexture, begin);
        }
        i = next(i + 1);
        continue;
      }
      pass?.end();
      pass = undefined;
      const aa = samples === 4 ? this.#msaa ??= new SceneMSAA(this.#device) : undefined;
      // Merge consecutive terrain and extrusion draws into a single render pass
      // so 4x MSAA color and depth stay on-chip in TBDR tile memory.
      let runEnd = i;
      // Circles on the terrain need its distances before buildings are in front.
      const keep = !hasDepth && draws[i]!.kind === 'terrain' && draws.some(d => d.lift);
      while (keep ? draws[runEnd]?.kind === 'terrain' : surface(runEnd)) runEnd = next(runEnd + 1);
      const moreSurface = runEnd <= lastSurface;
      if (!hasDepth) {
        const usage = keep ? attachment | GPUTextureUsage.COPY_SRC : moreSurface ? attachment : transientUsage;
        if (this.#depth?.usage !== usage) {
          this.#depth?.destroy();
          this.#depth = this.#device.createTexture({ size: [width, height], sampleCount: samples,
            format: 'depth24plus-stencil8', usage });
          this.#depthView = this.#depth.createView();
        }
      }
      // The samples stay if buildings follow at once.
      const goesOn = keep && surface(runEnd);
      const resolve = Boolean(aa && !painted) && !goesOn;
      // Only a single clear-and-resolve pass can discard its samples immediately.
      // Runs split by a distance copy or a 2D layer need stored or sampled color.
      const transient = !hasDepth && !painted && !moreSurface;
      const scene = encoder.beginRenderPass({
        label: 'terrain and buildings',
        colorAttachments: [{
          view: aa?.view(width, height, transient) ?? target, resolveTarget: resolve ? target : undefined,
          loadOp: !begun && (aa || !painted) ? 'clear' : 'load',
          clearValue: painted ? [0, 0, 0, 0] : { r, g, b, a }, storeOp: resolve ? 'discard' : 'store',
        }],
        depthStencilAttachment: { view: this.#depthView!, depthClearValue: 1,
          depthLoadOp: hasDepth ? 'load' : 'clear', depthStoreOp: moreSurface || keep ? 'store' : 'discard',
          stencilLoadOp: haveRoofs ? 'load' : 'clear', stencilStoreOp: moreSurface || keep ? 'store' : 'discard' },
      });
      const surfaceState = new PassState(scene);
      const draw = (j: number, own?: GPURenderPipeline, step = 1) => {
        const d = draws[j]!;
        // The second mesh of a bent ground is that of the distance.
        const far = draws[j - 1]?.kind === 'terrain';
        if (d.bent) surfaceState.bind(2, bentBind ??= this.#device.createBindGroup({ layout: this.#bentPipeline(samples, 'opaque', false).getBindGroupLayout(2),
          entries: [{ binding: 0, resource: { buffer: this.#bent! } }] }));
        // The prepass is that of plain buildings.
        const pattern = step === 0 ? undefined : d.pattern;
        const pipeline = pattern ? this.#patternedPipeline(samples, !!d.globe) : d.bent ? this.#bentPipeline(samples, step === 0 ? 'depth' : opaque(d) ? 'opaque' : 'shade', far) : own ?? (this.#building[`${samples}/${!!d.globe}`] ??= this.#buildingPipelines(samples, !!d.globe))[step]!;
        surfaceState.pipeline(pipeline);
        if (step !== 0 && !own && !d.globe && !d.bent) {
          shadowBind ??= this.#device.createBindGroup({ layout: pipeline.getBindGroupLayout(2),
            entries: [{ binding: 0, resource: this.#effects?.heights ?? this.#noDarkness }] });
          surfaceState.bind(2, shadowBind);
        }
        const mesh = this.#meshes.get(d.mesh)!;
        const buffers = mesh.buffers;
        this.#bindView(scene, views.bind, j);
        if (pattern) surfaceState.bind(d.globe ? 1 : 3, this.#patterns(this.#meshes.get(pattern.mesh)!, d.sheet!));
        if (d.kind === 'extrusion' && !d.globe) {
          surfaceState.bind(1, this.#faces(mesh));
          scene.draw(d.pieces[0]![1] * 2);
          return;
        }
        surfaceState.vertex(buffers.vertex!);
        if (d.grid || d.bent) {
          scene.setIndexBuffer(buffers.index!, mesh.indexFormat ?? 'uint32');
          for (const [first, count] of d.pieces) scene.drawIndexed(count, 1, first);
        } else scene.draw(d.pieces[0]![1]);
      };
      while (i < runEnd) {
        const terrain = draws[i]!.kind === 'terrain';
        let end = next(i + 1);
        if (!terrain) while (end < runEnd && draws[end]?.kind === 'extrusion') end = next(end + 1);
        // The indexed grid is opaque even under a transparent map texture.
        // Shade the closest sample in one pass. Transparent planes and
        // buildings still need the depth prepass to avoid blending twice.
        const grid = (draws[i]!.grid || draws[i]!.bent) && opaque(draws[i]!);
        // Bent terrain reads the ground picture in the depth pass too, even
        // with color writes disabled (transparent style backgrounds).
        if (terrain && this.#ground) surfaceState.bind(1, this.#ground.bind);
        if (!haveRoofs && !grid) {
          if (terrain) draws.forEach((d, j) => { if (d.kind === 'terrain') draw(j, this.#terrainPipeline(samples, 'depth', false), 0); });
          else {
            // All layers share depth, including those above a 2D overlay.
            draws.forEach((d, j) => { if (d.kind === 'extrusion') draw(j, undefined, 0); });
            haveRoofs = true;
          }
        }
        hasDepth = true;
        const how = grid ? 'opaque' : 'shade';
        const ground = !terrain ? undefined : draws[i]!.bent ? this.#bentPipeline(samples, how, false) : this.#terrainPipeline(samples, how, !!this.#ground);
        if (!terrain) surfaceState.stencil(2);
        else if (!grid) surfaceState.stencil(1);
        for (; i < end; i = next(i + 1)) draw(i, ground);
      }
      scene.end();
      if (keep) {
        const kept = this.#distances;
        if (kept?.width !== width || kept.height !== height || kept.sampleCount !== samples) {
          kept?.destroy();
          this.#distances = this.#device.createTexture({ size: [width, height], sampleCount: samples, format: 'depth24plus-stencil8',
            usage: GPUTextureUsage.COPY_DST | GPUTextureUsage.TEXTURE_BINDING | (samples === 4 ? GPUTextureUsage.RENDER_ATTACHMENT : 0) });
        }
        encoder.copyTextureToTexture({ texture: this.#depth! }, { texture: this.#distances! }, [width, height]);
      }
      begun = goesOn;
      if (begun) continue;
      if (aa && painted) aa.composite(encoder, target);
      painted = true;
    }
    if (!painted) pass = begin('clear');
    pass?.end();
    this.#boundary.smooth(encoder, canvasTexture);
    this.#device.queue.submit([encoder.finish()]);
  }

  /** Feature IDs under a point of the presented frame, topmost first. */
  hits(x: number, y: number) { return this.#shown!.hits?.at(x, y) ?? []; }

  /** Read the canvas back. Call in the task that drew it. */
  async pixels(): Promise<Uint8Array> {
    const texture = this.#context.getCurrentTexture();
    const { width, height } = texture;
    const bytesPerRow = Math.ceil(width * 4 / 256) * 256;
    const buffer = this.#device.createBuffer({
      size: bytesPerRow * height, usage: GPUBufferUsage.COPY_DST | GPUBufferUsage.MAP_READ,
    });
    const encoder = this.#device.createCommandEncoder();
    encoder.copyTextureToBuffer({ texture }, { buffer, bytesPerRow }, [width, height]);
    this.#device.queue.submit([encoder.finish()]);
    await buffer.mapAsync(GPUMapMode.READ);
    const mapped = new Uint8Array(buffer.getMappedRange());
    const out = new Uint8Array(width * height * 4);
    for (let y = 0; y < height; y++) out.set(mapped.subarray(y * bytesPerRow, y * bytesPerRow + width * 4), y * width * 4);
    buffer.destroy();
    return out;
  }

  /** Free the hits, the buffers and the device. */
  destroy() {
    for (const { hits } of this.#pending) hits?.free();
    this.#shown?.hits?.free();
    this.#device.destroy();
  }

  idle() { return this.#device.queue.onSubmittedWorkDone(); }

  #scatterPipeline?: GPUComputePipeline;
  #scatter(encoder: GPUCommandEncoder, source: GPUBuffer, target: GPUBuffer) {
    const pipeline = this.#scatterPipeline ??= this.#device.createComputePipeline({
      layout: 'auto',
      compute: { module: this.#device.createShaderModule({ code: `
        @group(0) @binding(0) var<storage, read> pairs: array<vec2u>;
        @group(0) @binding(1) var<storage, read_write> vertices: array<u32>;
        @compute @workgroup_size(64)
        fn update(@builtin(global_invocation_id) id: vec3u) {
          if (id.x >= arrayLength(&pairs)) { return; }
          let pair = pairs[id.x];
          vertices[pair.x] = pair.y;
        }
      ` }) },
    });
    const pass = encoder.beginComputePass({ label: 'update surface words' });
    pass.setPipeline(pipeline);
    pass.setBindGroup(0, this.#device.createBindGroup({
      layout: pipeline.getBindGroupLayout(0),
      entries: [source, target].map((buffer, binding) => ({ binding, resource: { buffer } })),
    }));
    pass.dispatchWorkgroups(Math.ceil(source.size / (8 * 64)));
    pass.end();
  }

  #faces({ buffers, binds }: Mesh) {
    return binds.faces ??= this.#device.createBindGroup({ layout: this.#facesLayout, entries: [{ binding: 0, resource: { buffer: buffers.vertex! } }] });
  }

  /** The records of a tile, and the pixels of the sheet, whose buffer a larger one can replace. */
  #patterns(mesh: Mesh, sheet: number) {
    const texels = this.#meshes.get(sheet)!.buffers.texels!;
    if (mesh.texels !== texels) {
      mesh.texels = texels;
      mesh.binds.patterns = this.#device.createBindGroup({ layout: this.#patternsLayout,
        entries: [mesh.buffers.vertex!, texels].map((buffer, binding) => ({ binding, resource: { buffer } })) });
    }
    return mesh.binds.patterns!;
  }

  #buffer(size: number, usage: number) {
    return this.#device.createBuffer({ size, usage: usage | GPUBufferUsage.COPY_DST });
  }

  #empty?: GPUBindGroup;
  /** The pixels of the sheet. Without one, the shader reads none, but a buffer must be bound. */
  #texels(id?: number | null) {
    if (id == null) return this.#empty ??= this.#group('dash', 2, [this.#buffer(4, GPUBufferUsage.STORAGE)]);
    const sheet = this.#meshes.get(id)!;
    return sheet.binds.dash ??= this.#group('dash', 2, [sheet.buffers.texels!]);
  }

  #modes(kind: Kind, { buffers, modes, packed }: Mesh): number {
    if (!modes) return 0;
    const m0 = modes[0] ?? 0;
    const m1 = buffers.shade1 ? (modes[1] ?? 0) : m0;
    const m2 = buffers.shade2 ? (modes[2] ?? 0) : m0;
    // Bits 0..5 select the classes. Bit 6 describes the first bound shade.
    const outline = (kind === 'outline' && buffers.shade1) || (kind === 'outlinePattern' && buffers.shade2);
    const format = packed?.[outline ? 1 : 0] ? 64 : 0;
    switch (kind) {
      case 'outline': return format | m1;
      case 'projectedFillPattern':
      case 'fillPattern': return format | m0 | ((buffers.shade2 ? m2 : m1) << 2);
      case 'projectedOutlinePattern':
      case 'outlinePattern': return format | (buffers.shade2 ? m1 : m0) | ((buffers.shade2 ? m2 : m1) << 2);
      default: return format | m0 | (m1 << 2) | (m2 << 4);
    }
  }

  #bind(kind: Exclude<Kind, Flat | Textured>, { vertex, class0, shade0, class1, shade1, class2, shade2, record, paint }: Mesh['buffers']) {
    const c0 = class0 ?? this.#zeroClass;
    const c1 = shade1 ? (class1 ?? this.#zeroClass) : c0;
    const s1 = shade1 ?? shade0;
    const c2 = shade2 ? (class2 ?? this.#zeroClass) : c0;
    const s2 = shade2 ?? shade0;
    const strip = [c0, shade0, c1, s1, c2, s2];
    // An outline without a color of its own has that of the interior.
    const outlined = shade2 ? [c1, s1] : [c0, shade0];
    const image = shade2 ? [c2, s2] : [c1, s1];
    const buffers = {
      fillPattern: [c0, shade0, ...image],
      projectedFillPattern: [c0, shade0, ...image],
      outlinePattern: [...outlined, vertex, ...image],
      projectedOutlinePattern: [...outlined, vertex, ...image],
      linePattern: strip,
      gradient: strip,
      fill: [c0, shade0],
      kernel: [c0, shade0],
      // The color of the interior, if the outline has none.
      outline: [c1, s1, vertex],
      line: [c0, shade0, c1, s1],
      dash: strip,
      // Any color, if the circles have no stroke.
      point: [c0, shade0, c1, s1, c2, s2],
      label: [record, paint],
    }[kind] as GPUBuffer[];
    return this.#group(kind, 1, buffers);
  }

  #group(kind: Kind, group: number, buffers: GPUBuffer[]) {
    return this.#device.createBindGroup({
      layout: this.#pipelines[kind].getBindGroupLayout(group),
      entries: buffers.map((buffer, binding) => ({ binding, resource: { buffer } })),
    });
  }

  #grow(sheet: Mesh, sizes: Record<SheetBuffer, number>) {
    const encoder = this.#device.createCommandEncoder();
    const old: GPUBuffer[] = [];
    for (const name of ['quads', 'texels'] as const) {
      const from = sheet.buffers[name]!;
      if (from.size === sizes[name]) continue;
      const to = this.#buffer(sizes[name], SHEET);
      encoder.copyBufferToBuffer(from, 0, to, 0, from.size);
      sheet.buffers[name] = to;
      old.push(from);
    }
    this.#device.queue.submit([encoder.finish()]);
    old.forEach(buffer => buffer.destroy());
    sheet.binds = {};
  }

  #create(c: Header['creates'][number]) {
    if ('vertices' in c) {
      this.#meshes.set(c.mesh, { buffers: { vertex: this.#buffer(c.vertices, GPUBufferUsage.VERTEX | GPUBufferUsage.STORAGE) }, binds: {} });
      return;
    }
    if ('sheet' in c) {
      const { quads, texels } = c.sheet;
      this.#meshes.set(c.mesh, { buffers: { quads: this.#buffer(quads, SHEET), texels: this.#buffer(texels, SHEET) }, binds: {} });
      return;
    }
    if ('label' in c) {
      const { instance, record, paint } = c.label;
      this.#meshes.set(c.mesh, { binds: {}, buffers: {
        instance: this.#buffer(instance, GPUBufferUsage.VERTEX),
        record: this.#buffer(record, GPUBufferUsage.STORAGE),
        paint: this.#buffer(paint, GPUBufferUsage.STORAGE),
      } });
      return;
    }
    const buffers: Mesh['buffers'] = {
      vertex: this.#buffer(Math.max(c.vertex, 4), GPUBufferUsage.VERTEX | GPUBufferUsage.STORAGE),
      ...(c.index > 0 ? { index: this.#buffer(c.index, GPUBufferUsage.INDEX) } : {}),
    };
    const modes = c.modes ?? c.shades.map(() => 0);
    c.shades.forEach((size, i) => {
      const channel = i as 0 | 1 | 2;
      if (modes[i] === 0) buffers[`class${channel}`] = this.#buffer(Math.max(c.class, 4), GPUBufferUsage.STORAGE);
      buffers[`shade${channel}`] = this.#buffer(size, GPUBufferUsage.STORAGE);
    });
    this.#meshes.set(c.mesh, { buffers, binds: {}, indexFormat: c.index16 ? 'uint16' : 'uint32', modes, packed: c.packed });
  }

  #coverTexture(width: number, height: number) {
    return this.#device.createTexture({ size: [width, height], format: 'r16uint',
      usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING });
  }

  #ownerBind(mask: Ownership, views: GPUBuffer) {
    if (mask.views !== views) {
      mask.bind = this.#viewGroup(views, mask.view);
      mask.views = views;
    }
    return mask.bind!;
  }

  /** Reserve unchanged masks first, so a pan cannot overwrite one needed later in the same frame. */
  #cover(encoder: GPUCommandEncoder, covers: Header['covers'], width: number, height: number, views: GPUBuffer, perPart: number) {
    const kept: TileMask[] = [], spare: TileMask[] = [];
    for (const mask of this.#covers) {
      if (mask.texture.width !== width || mask.texture.height !== height) {
        mask.texture.destroy();
        mask.places.destroy();
      } else if (covers.some(tiles => sameInputs(mask.tiles, tiles))) kept.push(mask);
      else spare.push(mask);
    }
    this.#covers = kept;
    const binds = covers.map((tiles, i) => {
      if (!Array.isArray(tiles)) return this.#ownerBind(this.#projectedCovers.get(i % perPart)!, views);
      let mask = kept.find(m => sameInputs(m.tiles, tiles));
      if (mask) return this.#ownerBind(mask, views);

      const globe = !!tiles[0]?.[2];
      const words = tiles.length * (globe ? 64 : 18);
      const buffer = () => this.#buffer(Math.max(256, words * 4), GPUBufferUsage.UNIFORM | GPUBufferUsage.VERTEX);
      mask = spare.pop();
      if (!mask) {
        const texture = this.#coverTexture(width, height);
        mask = { texture, view: texture.createView(), places: buffer(), tiles };
      } else {
        mask.tiles = tiles;
        if (mask.places.size < words * 4) {
          mask.places.destroy();
          mask.places = buffer();
          mask.globeBind = undefined;
        }
      }
      kept.push(mask);
      if (words > this.#coverData.length) this.#coverData = new Float32Array(words);
      const pass = encoder.beginRenderPass({ colorAttachments: [
        { view: mask.view, clearValue: [0, 0, 0, 0], loadOp: 'clear', storeOp: 'store' }] });
      if (globe) this.#coverGlobe(pass, mask, width, height);
      else if (words) this.#coverFlat(pass, mask, width, height);
      pass.end();
      return this.#ownerBind(mask, views);
    });
    for (const { texture, places } of spare) {
      texture.destroy();
      places.destroy();
    }
    return binds;
  }

  #coverFlat(pass: GPURenderPassEncoder, { tiles, places }: TileMask, width: number, height: number) {
    const rows = this.#coverData;
    let at = 0;
    for (const [tile, corners] of tiles) {
      for (const i of QUAD) {
        const [x, y] = corners[i]!;
        rows[at++] = x / width * 2 - 1;
        rows[at++] = 1 - y / height * 2;
        rows[at++] = tile;
      }
    }
    this.#device.queue.writeBuffer(places, 0, rows, 0, at);
    pass.setPipeline(this.#coverPipeline ??= this.#coverPass());
    pass.setVertexBuffer(0, places);
    pass.draw(tiles.length * 6);
  }

  /** The cells that the shapes and pictures of each tile have, so that no edge differs. */
  #coverGlobe(pass: GPURenderPassEncoder, mask: TileMask, width: number, height: number) {
    const { tiles, places } = mask;
    const data = this.#coverData;
    data.fill(0, 0, tiles.length * 64);
    tiles.forEach(([tile, , globe, turn, place], i) => {
      const at = i * 64;
      const [sx, sy, tx, ty] = place!;
      putClip(data, at, sx, sy, tx, ty, width, height);
      data[at + 6] = width;
      data[at + 7] = height;
      data.set(turn!, at + 14);
      data[at + 24] = tile;
      data.set(globe!, at + 28);
    });
    this.#device.queue.writeBuffer(places, 0, data, 0, tiles.length * 64);
    if (!this.#globeCoverPipeline) {
      const module = this.#device.createShaderModule({ code: GLOBE_COVER });
      this.#globeCoverPipeline = this.#device.createRenderPipeline({
        layout: this.#device.createPipelineLayout({ bindGroupLayouts: [this.#pipelines.fill.getBindGroupLayout(0)] }),
        vertex: { module }, fragment: { module, targets: [{ format: 'r16uint' }] },
      });
    }
    pass.setPipeline(this.#globeCoverPipeline);
    const bind = mask.globeBind ??= this.#viewGroup(places, this.#noCover);
    tiles.forEach(([, , globe], i) => {
      this.#bindView(pass, bind, i);
      pass.draw(cellCorners(globe!));
    });
  }

  /** Add up the kernels before each heatmap. The key is the heatmap's index. */
  #heat(encoder: GPUCommandEncoder, draws: Header['draws'], views: GPUBindGroup, width: number, height: number, parts: Region[], part: number) {
    const out = new Map<number, Image>();
    const { map, pixelRatio } = this.#shown!.header;
    const start = part * draws.length;
    const count = draws.filter(d => d.kind === 'heatmap').length;
    let first = 0;
    draws.forEach(({ kind }, i) => {
      if (kind !== 'heatmap') {
        if (kind !== 'kernel') first = i + 1;
        return;
      }
      const size: [number, number] = [Math.floor(width / 4), Math.floor(height / 4)];
      const slot = part * count + out.size;
      let image = this.#densities[slot];
      if (image?.texture.width !== size[0] || image.texture.height !== size[1]) {
        image?.texture.destroy();
        const texture = this.#device.createTexture({ size, format: 'r16float',
          usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING });
        image = this.#densities[slot] = { texture, view: texture.createView(),
          kernels: new Set(), spanMesh: 0 };
      }
      // Even with unchanged buffers, uniforms, piece ranges and the order
      // of the additions affect the sum. Include the full viewport before truncation.
      const kernels = draws.slice(first, i);
      const inputs = [width, height, pixelRatio, parts[part], map?.margin, kernels, draws[i]];
      out.set(i, image);
      first = i + 1;
      if (sameInputs(image.inputs, inputs)) return;
      const { mesh, spans } = draws[i]!;
      image.inputs = inputs;
      image.kernels = new Set(kernels.map(k => k.mesh));
      image.spanMesh = mesh;
      this.densityPasses++;
      const pass = encoder.beginRenderPass({ colorAttachments: [
        { view: image.view, clearValue: [0, 0, 0, 0], loadOp: 'clear', storeOp: 'store' }] });
      pass.setPipeline(this.#pipelines.kernel);
      for (let j = i - kernels.length; j < i; j++) {
        const mesh = this.#meshes.get(draws[j]!.mesh)!;
        this.#bindView(pass, views, start + j);
        pass.setBindGroup(1, mesh.binds.kernel ??= this.#bind('kernel', mesh.buffers));
        pass.setVertexBuffer(0, mesh.buffers.vertex!);
        for (const [first, count] of draws[j]!.pieces) pass.draw(draws[j]!.globe ? SQUARES : 6, count, 0, first);
      }
      if (spans) {
        pass.setPipeline(this.#heatSpans);
        this.#bindView(pass, views, start + i);
        pass.setVertexBuffer(0, this.#meshes.get(mesh)!.buffers.vertex!, SPAN_OFFSET);
        for (const [first, count] of draws[i]!.pieces) pass.draw(6, count, 0, first);
      }
      pass.end();
    });
    for (const { texture } of this.#densities.splice(parts.length * count)) texture.destroy();
    return out;
  }

  #coverPass() {
    const module = this.#device.createShaderModule({ code: COVER });
    return this.#device.createRenderPipeline({
      layout: 'auto',
      vertex: { module, buffers: [{ arrayStride: 12, attributes: [
        { shaderLocation: 0, offset: 0, format: 'float32x2' }, { shaderLocation: 1, offset: 8, format: 'float32' }] }] },
      fragment: { module, targets: [{ format: 'r16uint' }] },
    });
  }

  #viewGroup(buffer: GPUBuffer, cover: GPUTextureView) {
    return this.#device.createBindGroup({
      layout: this.#pipelines.fill.getBindGroupLayout(0),
      entries: [{ binding: 0, resource: { buffer, size: 256 } }, { binding: 1, resource: cover }],
    });
  }

  #view(count: number) {
    const size = Math.max(count, 16) * 256;
    if (!this.#views || this.#views.buffer.size < size) {
      this.#views?.buffer.destroy();
      const buffer = this.#device.createBuffer({ size, usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST });
      this.#views = {
        buffer,
        bind: this.#viewGroup(buffer, this.#noCover),
      };
    }
    return this.#views;
  }
}
