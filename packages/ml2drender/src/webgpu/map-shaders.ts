import * as repeats from './repeats.ts';

export const SINES = `
/** sin and sinh. Those of a GPU can lose most digits of a small angle, which moves what is in a tile by a pixel. */
fn sine(x: f32) -> f32 {
  let y = x * x;
  return select(sin(x), x * (1 - y / 6 * (1 - y / 20 * (1 - y / 42))), abs(x) < 0.25);
}
fn hyperbolicSine(x: f32) -> f32 {
  let y = x * x;
  return select(sinh(x), x * (1 + y / 6 * (1 + y / 20 * (1 + y / 42))), abs(x) < 0.25);
}`;
export const PLACE = `${SINES}
struct View { scale: vec2f, shift: vec2f, pixel: vec2f, size: vec2f, dash: vec4f, ratio: f32, owner: u32, turn: vec2f,
  offset: vec4f, color: vec4f, along: f32, modes: u32,
  /** How many times smaller the output is than the shapes. */
  smaller: f32,
  /** GlobeCamera::numbers in crates/core/src/render/globe.rs. All are zero on a flat map. */
  globe: array<vec4f, 9> }
@group(0) @binding(0) var<uniform> view: View;
/** Which tile owns each pixel, for tiles that do not own a rectangle. */
@group(0) @binding(1) var owners: texture_2d<u32>;
/** The sine and cosine of the roll. */
fn roll() -> vec2f {
  let t = view.globe[6].z;
  let half = vec2f(2 * t, 1 - t * t) / (1 + t * t);
  return vec2f(2 * half.x * half.y, half.y * half.y - half.x * half.x);
}
/** Turn a position in clip space, whose y goes up, by the roll. */
fn rolled(p: vec4f) -> vec4f {
  if (view.globe[6].z == 0) { return p; }
  let r = roll();
  let wide = view.size.x / view.size.y;
  return vec4f(p.x * r.y - p.y * r.x / wide, p.y * r.y + p.x * r.x * wide, p.zw);
}
/** Undo the roll of a position in pixels from the middle of the view, whose y goes up. */
fn upright(p: vec2f) -> vec2f {
  let r = roll();
  return vec2f(p.x * r.y + p.y * r.x, p.y * r.y - p.x * r.x);
}
fn turned(p: vec2f) -> vec2f { return vec2f(p.x * view.turn.x - p.y * view.turn.y, p.x * view.turn.y + p.y * view.turn.x); }
fn place(p: vec2f) -> vec2f { return turned(p) * view.scale + view.shift; }
/** How many tile units a point is from the anchor of the tile, which is its middle or close to what shows of a large tile. */
fn apart(p: vec2f) -> vec2f { return p - 4096 + view.globe[5].zw; }
/** How far north of the anchor a point is, in radians of the map, before any translation. Lines there have their width. */
fn northward(p: vec2f) -> f32 {
  let g = view.globe;
  // The translation is nothing in a tile that is so large that its anchor is elsewhere.
  return (4096 - p.y - select(0, g[5].w, (i32(g[6].y) & 4) != 0)) * g[4].x / 2;
}
/** The difference on the globe from the anchor of the tile, without the cancellation of large numbers. */
fn globePoint(d: vec2f) -> vec3f {
  let g = view.globe;
  let a = d.x * g[4].x / 2;
  let b = -d.y * g[4].x / 2;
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
  // A piece of a line can be an eighth longer than a cell.
  if (beyond > g[7].z * 1.125 || (g[7].w != 0 && abs(p.y) >= 30000)) { return vec4f(0, 0, -1e6, 1); }
  // A pole of the flat map is its edge.
  var at = vec3f(0, sign(-p.y) - g[4].y, -g[4].z);
  var q = vec2f(select(p.x, g[7].x, beyond > 0), p.y);
  if (abs(p.y) >= 30000) { q.y = select(0.0, 8192.0, p.y > 0); } else {
    // The width of a line is that in the middle of the view, whatever the latitude.
    let d = apart(q);
    let here = northward(p);
    let wide = select(g[5].x * (cosh(2 * here) + g[4].y * sinh(2 * here)) / g[4].z, 1, all(shift == vec2f(0)));
    let by = shift * g[5].y * mix(1, wide, g[4].w);
    at = globePoint(d + by);
    q += by;
  }
  return blended(q, at);
}
/** The same place as an x of the tile, if the tile is the whole world. Lines beside its edge are there twice. */
fn worldX(p: vec2f, shift: vec2f) -> f32 {
  let g = view.globe;
  if (g[6].w != 2) { return 4096; }
  let here = northward(p);
  let wide = g[5].x * (cosh(2 * here) + g[4].y * sinh(2 * here)) / g[4].z;
  return p.x + shift.x * g[5].y * mix(1, wide, g[4].w);
}
/** The point of the globe that is 'at' from the anchor of the tile, or in a transition between it and the flat 'q'. */
fn blended(q: vec2f, at: vec3f) -> vec4f {
  let g = view.globe;
  let part = g[4].w;
  let v = vec4f(at, 1);
  let round = vec4f(dot(g[0], v), dot(g[1], v), dot(g[2], v), dot(g[3], v));
  if (part == 1) { return rolled(round); }
  // place has the translation already.
  // The camera is one and a half times as far away as the output is high.
  let f = place(q);
  let xyw = mix(vec3f(f.x, f.y * g[8].x, 1 + f.y * g[8].y / 3), round.xyw, part);
  // The far plane cuts a flat map where it ends, somewhat below the horizon.
  let flat = xyw.z + 0.05 * (xyw.z / g[7].x - 1);
  return rolled(vec4f(xyw.xy, select(select(0.5 * xyw.z, flat, part == 0), min(round.z, xyw.z), part > 0.2), xyw.z));
}
/** Whether the ray through a pixel meets the sphere. This is exact, unlike the outline of the cells. */
fn onSphere(p: vec2f) -> bool {
  let tilt = view.globe[8];
  let ray = vec3f(upright(vec2f(p.x - view.size.x / 2, view.size.y / 2 - p.y)), 1.5 * view.size.y);
  let near = (tilt.z + tilt.x) * ray.z - tilt.y * ray.y;
  return near > 0 && near * near >= dot(ray, ray) * tilt.z * (tilt.z + 2 * tilt.x);
}
fn project(p: vec2f) -> vec4f { return moved(p, vec2f(0)); }
/** A point of the ground on a globe that is 'offset' CSS pixels from the point p, whatever the latitude. */
fn aside(p: vec2f, offset: vec2f) -> vec4f {
  let g = view.globe;
  let at = globePoint(apart(p));
  let v = at + vec3f(0, g[4].yz);
  let east = normalize(vec3f(v.z, 0, -v.x));
  let south = vec3f(-east.z * v.y, east.z * v.x - east.x * v.z, east.x * v.y);
  let angle = tan(offset * g[4].x * g[5].y * g[5].x);
  let t = east * angle.x + south * angle.y;
  let n = sqrt(1 + dot(t, t));
  return blended(p + offset * g[5].y, at + t / n - v * (dot(t, t) / (n * (n + 1))));
}
/**
 * A vertex of a fill, a line or the ground. WebGPU gives a row of pixels whose centers are on an edge to the triangle
 * below it, but GL and the CPU to that above it. Moving such an edge down by the smallest step of a rasterizer, 1/256 of
 * a pixel, decides it in the same way. All other vertices stay.
 */
fn settled(p: vec4f) -> vec4f {
  let steps = round((0.5 - p.y / p.w / 2) * view.size.y * 256);
  if (p.w <= 0 || steps - floor(steps / 256) * 256 != 128) { return p; }
  return vec4f(p.x, p.y - p.w / (128 * view.size.y), p.zw);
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
  let at = vec2i(vec2u(i / 6 % n, i / 6 / n) + corner) - vec2i(0, i32(view.globe[6].y) & 1);
  let y = select(select(f32(at.y) * 8192 / f32(n), 32768, at.y > i32(n)), -32768, at.y < 0);
  return vec2f(f32(at.x) * 8192 / f32(n), y);
}
/** Corner i of all that a globe shows. If 'along' is less than zero, that is so many tiles side by side, and 4096 times as many as there are rows. */
fn worldCorner(i: u32) -> vec2f {
  let n = max(-view.along, 4097);
  return cellCorner(i) * vec2f(n % 4096, floor(n / 4096));
}
fn foreign(p: vec4f) -> bool { return view.owner != 0 && textureLoad(owners, vec2i(p.xy), 0).x != view.owner; }`;
const VIEW_CLASSES = `${PLACE}
@group(1) @binding(0) var<storage, read> classes: array<u32>;
fn pick0(slot: u32) -> u32 {
  let m = view.modes & 3u;
  if (m == 1u) { return 0u; }
  if (m == 2u) { return slot; }
  return classes[slot];
}`;
export const VIEW = `${VIEW_CLASSES}
@group(1) @binding(1) var<storage, read> colors: array<vec4f>;`;
export const COLOR_VIEW = `${VIEW_CLASSES}
@group(1) @binding(1) var<storage, read> colors: array<u32>;
fn color0(slot: u32) -> vec4f {
  let i = pick0(slot);
  if ((view.modes & 64u) != 0u) { return unpack4x8unorm(colors[i]); }
  let at = 4u * i;
  return bitcast<vec4f>(vec4u(colors[at], colors[at + 1u], colors[at + 2u], colors[at + 3u]));
}`;

// For a projected batch, subtract the integer anchor before converting to f32.
// Split it across two pairs of exactly representable 16-bit values in View.offset.
const LOCAL = `
fn local(at: vec2i) -> vec2f {
  return vec2f(at - (vec2i(view.offset.xy) * 65536 + vec2i(view.offset.zw)));
}`;
const input = (batch: boolean) => batch ? 'at: vec2i' : 'p: vec2f';
const position = (batch: boolean) => batch ? 'let p = local(at);' : '';

export const fillShader = (batch: boolean) => `${COLOR_VIEW}
${batch ? LOCAL : ''}
struct Out { @builtin(position) position: vec4f, @location(0) @interpolate(flat) color: vec4f }
@vertex fn vertex(@location(0) ${input(batch)}, @location(1) slot: u32) -> Out {
  ${position(batch)}
  var color = color0(slot & 0x3fffffff);
  // Solid interiors have full coverage. Keep the RGBA8 blend input used by
  // opaque palettes, even when a translucent entry promotes the buffer.
  // Outlines and lines still multiply coverage before rounding.
  if ((view.modes & 64u) == 0u) { color = unpack4x8unorm(pack4x8unorm(color)); }
  if (color.a == 0.0) { return Out(vec4f(0, 0, 0, 1), vec4f()); }
  return Out(settled(project(p)), color);
}
@fragment fn fragment(in: Out) -> @location(0) vec4f {
  if (foreign(in.position)) { discard; }
  return in.color;
}`;

// A line of one pixel, like `gl.LINES`. Backends choose its pixels differently, so this covers more and
// keeps those that the CPU draws (`line_solid` in crates/core/src/render/raster/scan.rs).
export const edges = (stride: number, batch = false) => `${COLOR_VIEW}
${batch ? LOCAL : ''}
/** Position and slot of each vertex. The highest bit of the slot starts an edge to the next vertex. */
@group(1) @binding(2) var<storage, read> vertices: array<u32>;
fn corner(i: u32) -> vec2f {
  let xy = vec2u(vertices[i * ${stride}], vertices[i * ${stride} + 1]);
  return ${batch ? 'local(bitcast<vec2i>(xy))' : 'bitcast<vec2f>(xy)'};
}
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
export const EDGES = edges(3);
export const outlineShader = (batch: boolean) => `${batch ? edges(3, true) : EDGES}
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
export const lineShader = (batch: boolean) => `${COLOR_VIEW}
${batch ? LOCAL : ''}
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
  @location(3) x: f32,
}
@vertex fn vertex(@location(0) ${input(batch)}, @location(1) bytes: vec4i, @location(2) flags: u32) -> Out {
  ${position(batch)}
  let slot = flags & 0x3fffffff;
  let color = color0(slot);
  let stroke = strokes[pickStroke(slot)];
  if (color.a == 0.0 || stroke.x <= 0.0) { return Out(vec4f(0, 0, 0, 1), vec4f(), vec3f(), vec2f(), 0); }
  let side = vec2f(f32((flags >> 30) & 1), select(-1.0, 1.0, flags >> 31 == 1));
  let extrude = vec4f(bytes) / 63;
  // Where the output is smaller, an edge is as soft in its pixels, and a line thinner than one is fainter.
  let soft = stroke.z * view.smaller;
  let grown = (soft - stroke.z) / 2;
  let width = select(2 * stroke.x - stroke.z, stroke.x - stroke.y, stroke.y > 0);
  let faint = select(1.0, clamp(width / soft, 0, 1), view.smaller > 1);
  let reach = stroke.x + grown;
  let edge = lineEdge(p, stroke.w * side.y * extrude.zw, reach * extrude.xy);
  return Out(settled(edge.position), color * faint, vec3f(reach, stroke.y - grown, soft * edge.squeeze), side, edge.x);
}
@fragment fn fragment(in: Out) -> @location(0) vec4f {
  if (in.x < 0 || in.x > 8192 || foreign(in.position)) { discard; }
  let d = length(in.side) * in.stroke.x;
  return in.color * clamp(min(d - (in.stroke.y - in.stroke.z), in.stroke.x - d) / in.stroke.z, 0, 1);
}`;

export const FILL = fillShader(false);
export const LINE = lineShader(false);
export const OUTLINE = outlineShader(false);

// Writes the numbers of tiles.
export const COVER = `
struct Out { @builtin(position) position: vec4f, @location(0) @interpolate(flat) tile: u32 }
@vertex fn vertex(@location(0) p: vec2f, @location(1) tile: f32) -> Out { return Out(vec4f(p, 0, 1), u32(tile)); }
@fragment fn fragment(in: Out) -> @location(0) u32 { return in.tile; }`;

// The same for tiles on a globe. The number of the tile is in `along`.
export const GLOBE_COVER = `${PLACE}
@vertex fn vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f { return project(cellCorner(i)); }
@fragment fn fragment() -> @location(0) u32 { return u32(view.along); }`;

// The ground of a globe. If it is not in transition, `along` is one, and its outline that of the sphere.
export const GLOBE = `${PLACE}
@vertex fn vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
  // In a transition, the two ends of the flat map are apart behind a pole. The last column is between them.
  if (view.along < 0) { return settled(project(worldCorner(i))); }
  if (view.along == 0) {
    let n = u32(view.globe[6].x);
    let cell = i / 6;
    let last = cell % (n + 1) == n;
    let p = cellCorner(select(cell - cell / (n + 1), cell / (n + 1) * n, last) * 6 + i % 6);
    return settled(project(select(p, vec2f(select(8192.0, 0.0, p.x > 0), p.y), last)));
  }
  return vec4f(vec2f(vec2u(i & 1u, i >> 1u)) * 4.0 - 1.0, 0, 1);
}
@fragment fn fragment(@builtin(position) p: vec4f) -> @location(0) vec4f {
  if (view.along > 0 && !onSphere(p.xy)) { discard; }
  return view.color;
}`;

// The formulas of crates/core/src/render/atmosphere.rs, which follow atmosphere.fragment.glsl of GL JS.
export const AIR = `
struct Air { sun: vec3f, blend: f32, camera: f32, focal: f32, size: vec2f, tilt: vec2f, roll: vec2f }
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
  let at = vec2f(position.x - air.size.x / 2, air.size.y / 2 - position.y);
  let p = vec3f(at.x * air.roll.y + at.y * air.roll.x, at.y * air.roll.y - at.x * air.roll.x, -air.focal);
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

// The formulas of crates/core/src/render/sky.rs, which follow sky.fragment.glsl of GL JS.
export const SKY = `
struct Sky { size: vec2f, roll: vec2f, sky: vec4f, horizon: vec4f,
  /** Towards the center of the globe from the camera in radii, up and backwards, the angle from there to its edge, and its weight. */
  center: vec2f, limb: f32, globeness: f32,
  /** How far up the sky begins and the distance of the middle of the view in CSS pixels, their size, and how many pixels the colors take to blend. */
  start: f32, distance: f32, ratio: f32, blend: f32,
  /** How much shows outside of the air of the globe, and how high that goes in radii. */
  opacity: f32, air: f32 }
@group(0) @binding(0) var<uniform> sky: Sky;
@vertex fn vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
  return vec4f(vec2f(vec2u(i & 1u, i >> 1u)) * 4.0 - 1.0, 0, 1);
}
@fragment fn fragment(@builtin(position) position: vec4f) -> @location(0) vec4f {
  let at = vec2f(position.x - sky.size.x / 2, sky.size.y / 2 - position.y) / sky.ratio;
  let p = vec2f(at.x * sky.roll.y + at.y * sky.roll.x, at.y * sky.roll.y - at.x * sky.roll.x);
  var above = (p.y - sky.start) * sky.ratio;
  var opacity = 1.0;
  if (sky.globeness > 0) {
    let center = vec3f(0, sky.center);
    let ray = normalize(vec3f(p, -sky.distance));
    let along = dot(ray, center);
    let beside = length(cross(ray, center));
    above = mix(above, ((atan2(beside, along) - sky.limb) * sky.distance + 1) * sky.ratio, sky.globeness);
    let lowest = select(length(center), beside, along > 0) - 1;
    opacity = mix(1, sky.opacity * (1 - smoothstep(0, sky.air, lowest)), sky.globeness);
  }
  if (above <= 0) { discard; }
  var color = sky.sky;
  if (above < sky.blend) { color = mix(color, sky.horizon, pow(1 - above / sky.blend, 2)); }
  return color * opacity;
}`;

// A background higher in the stack uses the four transform words as a premultiplied color.
export const BACKGROUND = `
@group(0) @binding(0) var<uniform> color: vec4f;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
  return vec4f(vec2f(vec2u(i & 1u, i >> 1u)) * 4.0 - 1.0, 0, 1);
}
@fragment fn fs() -> @location(0) vec4f { return color; }
`;
