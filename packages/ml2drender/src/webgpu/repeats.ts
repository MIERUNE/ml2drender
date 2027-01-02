// Shaders for what repeats: patterns, dashes and gradients. Their pixels are in the sheet that labels use too. They
// follow the CPU's formulas in crates/core/src/render/{pattern.rs,line/strip.rs,line/atlas.rs}.

/**
 * Where an image is, its width + 4096 * its height, its pixel ratio (negative for an SDF) and its opacity. The sheet
 * has a transparent border around it, for which this reads the opposite edge instead.
 */
const ink = (group: number, binding = 0) => `
@group(${group}) @binding(${binding}) var<storage, read> texels: array<u32>;
fn sizeOf(image: vec4f) -> vec2f { return vec2f(image.y % 4096, floor(image.y / 4096)); }
fn wrapEdge(p: vec2i, size: vec2i) -> vec2i { return select(select(p, size, p == vec2i(0)), vec2i(1), p > size); }
/** p is in pixels, with the border. */
fn inkAt(at: u32, size: vec2i, p: vec2f) -> vec4f {
  let corner = floor(p - 0.5);
  let f = p - 0.5 - corner;
  let wa = wrapEdge(clamp(vec2i(corner), vec2i(0), size + 1), size);
  let wb = wrapEdge(clamp(vec2i(corner) + 1, vec2i(0), size + 1), size);
  let stride = u32(size.x + 2);
  let rowA = at + u32(wa.y) * stride;
  let rowB = at + u32(wb.y) * stride;
  let c00 = unpack4x8unorm(texels[rowA + u32(wa.x)]);
  let c10 = unpack4x8unorm(texels[rowA + u32(wb.x)]);
  let c01 = unpack4x8unorm(texels[rowB + u32(wa.x)]);
  let c11 = unpack4x8unorm(texels[rowB + u32(wb.x)]);
  return mix(mix(c00, c10, f.x), mix(c01, c11, f.x), f.y);
}
/** Scalar alpha-only sample for SDF derivative evaluation. */
fn alphaAt(at: u32, size: vec2i, p: vec2f) -> f32 {
  let corner = floor(p - 0.5);
  let f = p - 0.5 - corner;
  let wa = wrapEdge(clamp(vec2i(corner), vec2i(0), size + 1), size);
  let wb = wrapEdge(clamp(vec2i(corner) + 1, vec2i(0), size + 1), size);
  let stride = u32(size.x + 2);
  let rowA = at + u32(wa.y) * stride;
  let rowB = at + u32(wb.y) * stride;
  let a00 = f32(texels[rowA + u32(wa.x)] >> 24u);
  let a10 = f32(texels[rowA + u32(wb.x)] >> 24u);
  let a01 = f32(texels[rowB + u32(wa.x)] >> 24u);
  let a11 = f32(texels[rowB + u32(wb.x)] >> 24u);
  return mix(mix(a00, a10, f.x), mix(a01, a11, f.x), f.y) * (1.0 / 255.0);
}`;

/** Images that repeat. `corner` and `along` are those of TilePattern in the CPU's code. */
const repeating = (group: number, binding = 0) => `${ink(group, binding)}
fn gmod(x: vec2f, y: vec2f) -> vec2f { return x - y * floor(x / y); }
/** The position in repeats. */
fn repeatsFrom(image: vec4f, p: vec2f, corner: vec4f, along: f32) -> vec2f {
  let size = sizeOf(image) / abs(image.z);
  let offset = gmod(gmod(gmod(corner.xy, size) * 256, size) * 256 + corner.zw, size);
  return (along * p + offset) / size;
}
fn cell(image: vec4f, v: vec2f) -> vec4f {
  let size = sizeOf(image);
  return inkAt(u32(image.x), vec2i(size), 1.0 + fract(v) * size);
}`;

/** Images that repeat over the ground. */
const ground = (group: number) => `${repeating(group)}
fn repeats(image: vec4f, p: vec2f) -> vec2f { return repeatsFrom(image, p, view.offset, abs(view.along)); }
/** 'tint' has the opacity already. 'dx' and 'dy' are what v changes by to the next pixels. */
fn shade(image: vec4f, tint: vec4f, v: vec2f, dx: vec2f, dy: vec2f) -> vec4f {
  let size = sizeOf(image);
  let at = u32(image.x);
  let isize = vec2i(size);
  let c = inkAt(at, isize, 1.0 + fract(v) * size);
  if (image.z > 0) { return c * image.w; }
  let ax = alphaAt(at, isize, 1.0 + fract(v + dx) * size);
  let ay = alphaAt(at, isize, 1.0 + fract(v + dy) * size);
  let width = abs(ax - c.a) + abs(ay - c.a);
  let gamma = max(width * 0.5, 1.0 / 255 / 16);
  return tint * smoothstep(0.75 - gamma, 0.75 + gamma, c.a);
}`;

const records = (group: number) => `
@group(${group}) @binding(0) var<storage, read> patterns: array<vec4u>;
${repeating(group, 1)}
fn imageOf(record: vec4u) -> vec4f { return vec4f(f32(record.x), f32(record.y & 0xffffff), bitcast<f32>(record.z), 1); }
/** What the tile to the left or above adds, if the pattern of a wall goes on from there. */
fn before(record: vec4u) -> vec2f { return vec2f(vec2u(record.y >> 24, record.y >> 25) & vec2u(1)) * 8192; }`;

/**
 * The patterns of buildings, with a record for each face as in ExtrusionMesh::patterns of the CPU's code. The fields of
 * the view for a grid of terrain have `corner`, `along` and how many units of the tile a meter of a wall is.
 */
export const onBuildings = (group: number) => `${records(group)}
fn onRoof(record: vec4u, p: vec2f) -> vec2f {
  return repeatsFrom(imageOf(record), p, vec4f(view.origin, view.stepX), view.stepY.x);
}
fn onWall(record: vec4u, second: bool, height: f32) -> vec2f {
  let along = f32(select(record.w & 0xffff, record.w >> 16, second)) / 2;
  return onRoof(record, vec2f(along, height * view.stepY.y) - before(record));
}`;

/** The same on a globe, with the records of GlobeBuildings::patterns. */
export const onGlobeBuildings = (group: number) => `${records(group)}
/** 'around' has the two bytes of how far around the footprint a vertex of a wall is. */
fn onBuilding(record: vec4u, p: vec3f, around: vec2f) -> vec2f {
  let numbers = bitcast<vec4f>(patterns[1]);
  let along = dot(round(around * 255), vec2f(1, 256)) / 2;
  let wall = vec2f(along, (p.z - bitcast<f32>(record.w)) * numbers.y) - before(record);
  return repeatsFrom(imageOf(record), select(p.xy, wall, (record.y & 0x4000000) != 0), bitcast<vec4f>(patterns[0]), numbers.x);
}`;

const HIDDEN = 'vec4f(0, 0, 0, 1)';

export const fillPattern = (view: string, projected = false) => `${view}
@group(1) @binding(2) var<storage, read> imageClasses: array<u32>;
@group(1) @binding(3) var<storage, read> images: array<vec4f>;
fn pickImage(slot: u32) -> u32 {
  let m = (view.modes >> 2u) & 3u;
  if (m == 1u) { return 0u; }
  if (m == 2u) { return slot; }
  return imageClasses[slot];
}
${ground(2)}
struct Out {
  @builtin(position) position: vec4f,
  @location(0) @interpolate(flat) image: vec4f,
  @location(1) @interpolate(flat) tint: vec4f,
  @location(2) v: vec2f,
}
@vertex fn vertex(@location(0) p: vec2f, @location(1) flags: u32${projected ? ", @location(2) uv: vec2f" : ""}) -> Out {
  let slot = flags & 0x3fffffff;
  let image = images[pickImage(slot)];
  let tint = color0(slot);
  if (image.y == 0 || (image.z > 0 && image.w == 0) || (image.z < 0 && tint.a == 0)) {
    return Out(${HIDDEN}, vec4f(), vec4f(), vec2f());
  }
  return Out(settled(project(p)), image, tint, ${projected ? 'uv' : 'repeats(image, p)'});
}
@fragment fn fragment(in: Out) -> @location(0) vec4f {
  let dx = dpdx(in.v);
  let dy = dpdy(in.v);
  if (foreign(in.position)) { discard; }
  return shade(in.image, in.tint, in.v, dx, dy);
}`;

/** The outline of a fill with a pattern, or with a color of its own if `along` is negative. `edges` finds its pixels. */
export const outlinePattern = (edges: string, projected = false) => `${edges}
@group(1) @binding(3) var<storage, read> imageClasses: array<u32>;
@group(1) @binding(4) var<storage, read> images: array<vec4f>;
fn pickImage(slot: u32) -> u32 {
  let m = (view.modes >> 2u) & 3u;
  if (m == 1u) { return 0u; }
  if (m == 2u) { return slot; }
  return imageClasses[slot];
}
${ground(2)}
struct Out {
  @builtin(position) position: vec4f,
  @location(0) @interpolate(flat) color: vec4f,
  @location(1) @interpolate(flat) ends: vec4f,
  @location(2) @interpolate(flat) image: vec4f,
  @location(3) @interpolate(flat) v: vec4f,
}
@vertex fn vertex(@builtin(vertex_index) i: u32) -> Out {
  let edge = edgeOf(i);
  let slot = edge.slot & 0x3fffffff;
  let image = images[pickImage(slot)];
  if (!edge.shows || image.y == 0) { return Out(${HIDDEN}, vec4f(), vec4f(), vec4f(), vec4f()); }
  ${projected ? `let k = i / 6 * 5 + 3;
  let v = bitcast<vec4f>(vec4u(vertices[k], vertices[k+1], vertices[k+5], vertices[k+6]));`
    : 'let v = vec4f(repeats(image, corner(i / 6)), repeats(image, corner(i / 6 + 1)));'}
  return Out(edge.position, color0(slot), edge.ends, image, v);
}
@fragment fn fragment(in: Out) -> @location(0) vec4f {
  if (foreign(in.position)) { discard; }
  let line = onLine(in.position.xy, in.ends);
  if (line.x == 0) { discard; }
  if (view.along < 0) { return in.color * line.x; }
  // Like the CPU, without softening the edges of an SDF.
  let c = cell(in.image, mix(in.v.xy, in.v.zw, line.y));
  if (in.image.z > 0) { return c * in.image.w * line.x; }
  let gamma = 1.0 / 255 / 16;
  return in.color * smoothstep(0.75 - gamma, 0.75 + gamma, c.a) * line.x;
}`;

/** A square of ground with a pattern. */
export const sheets = (view: string) => `${view}
${ground(1)}
struct Out { @builtin(position) position: vec4f, @location(0) v: vec2f }
@vertex fn vertex(@builtin(vertex_index) i: u32) -> Out {
  if (view.globe[6].w != 0) {
    let p = cellCorner(i);
    return Out(project(p), repeats(view.color, vec2f(p.x, clamp(p.y, 0, 8192))));
  }
  let p = vec2f(vec2u(0x32u >> i, 0x2cu >> i) & vec2u(1)) * 8192;
  if (view.along < 0) {
    let xy = p * view.size / 8192;
    let rotated = vec2f(dot(view.offset.xy, xy), dot(vec2f(-view.offset.y, view.offset.x), xy));
    let uv = (view.offset.zw - rotated * view.along) * abs(view.color.z) / sizeOf(view.color);
    return Out(vec4f(place(p), 0, 1), uv);
  }
  return Out(vec4f(place(p), 0, 1), repeats(view.color, p));
}
@fragment fn fragment(in: Out) -> @location(0) vec4f { if (foreign(in.position)) { discard; } return cell(view.color, in.v) * view.color.w; }`;

/** A square of ground with one color. */
export const world = (view: string) => `${view}
@vertex fn vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
  return vec4f(place(vec2f(vec2u(0x32u >> i, 0x2cu >> i) & vec2u(1)) * 8192), 0, 1);
}
@fragment fn fragment(@builtin(position) p: vec4f) -> @location(0) vec4f { if (foreign(p)) { discard; } return view.color; }`;

/** Match project_tilted in line/strip.rs for solid and textured strokes. */
export const lineEdge = `
struct LineEdge { position: vec4f, squeeze: f32, x: f32 }
fn lineEdge(p: vec2f, offset: vec2f, outward: vec2f) -> LineEdge {
  let edge = moved(p, offset + outward);
  let x = worldX(p, offset + outward);
  if (view.globe[6].w == 0 || view.globe[8].y == 0 || edge.w <= 0) { return LineEdge(edge, 1, x); }
  // Measure the clip-space displacement in CSS pixels at the depth of the edge.
  let center = moved(p, offset);
  let seen = length((edge.xy - center.xy) / view.pixel) / edge.w;
  let width = length(outward);
  if (seen > 0 && width > 0) { return LineEdge(edge, width / seen, x); }
  return LineEdge(edge, 1, x);
}`;

/**
 * Lines whose color or coverage varies along them. For `view.dash`: CSS pixels at the integer zoom for each tile unit,
 * tile units for each unit of offset, how soft the ends of dashes are, and whether lines have dashes of their own.
 * `view.color` has the place, the rows and the length of those that all lines have.
 */
export const strip = (view: string, kind: 'dash' | 'linePattern' | 'gradient') => `${view}
${lineEdge}
@group(1) @binding(2) var<storage, read> strokeClasses: array<u32>;
@group(1) @binding(3) var<storage, read> strokes: array<vec4f>;
/** The width at the integer zoom, and the dashes. */
@group(1) @binding(4) var<storage, read> widthClasses: array<u32>;
@group(1) @binding(5) var<storage, read> widths: array<vec4f>;
fn pickStroke(slot: u32) -> u32 {
  let m = (view.modes >> 2u) & 3u;
  if (m == 1u) { return 0u; }
  if (m == 2u) { return slot; }
  return strokeClasses[slot];
}
fn pickWidth(slot: u32) -> u32 {
  let m = (view.modes >> 4u) & 3u;
  if (m == 1u) { return 0u; }
  if (m == 2u) { return slot; }
  return widthClasses[slot];
}
${ink(2)}
struct Out {
  @builtin(position) position: vec4f,
  /** The color, the image of a pattern, or the opacity of a gradient. */
  @location(0) @interpolate(flat) color: vec4f,
  @location(1) stroke: vec4f,
  @location(2) side: vec4f,
  /** Where the dashes are and how many rows they have. */
  @location(3) @interpolate(flat) dash: vec2f,
  @location(4) @interpolate(flat) row: u32,
  @location(5) x: f32,
}
@vertex fn vertex(@location(0) p: vec2f, @location(1) bytes: vec4i, @location(2) along: f32, @location(3) longer: f32,
    ${kind === 'gradient' ? '@location(4) progress: f32, @location(5) row: u32, @location(6) flags: u32' : '@location(4) flags: u32'}) -> Out {
  ${kind === 'gradient' ? '' : 'let progress = 0.0; let row = 0u;'}
  let slot = flags & 0x3fffffff;
  let color = ${kind === 'dash' ? 'color0(slot)' : 'colors[pick0(slot)]'};
  let stroke = strokes[pickStroke(slot)];
  ${kind === 'dash'
    ? `if (color.a == 0.0 || stroke.x <= 0.0) { return Out(${HIDDEN}, vec4f(), vec4f(), vec4f(), vec2f(), 0, 0); }`
    : kind === 'linePattern'
      ? `if (color.y == 0.0 || color.w == 0.0 || stroke.x <= 0.0) { return Out(${HIDDEN}, vec4f(), vec4f(), vec4f(), vec2f(), 0, 0); }`
      : `if (row == 0xffffffffu || color.x == 0.0 || stroke.x <= 0.0) { return Out(${HIDDEN}, vec4f(), vec4f(), vec4f(), vec2f(), 0, 0); }`}
  let side = vec2f(f32((flags >> 30) & 1), select(-1.0, 1.0, flags >> 31 == 1));
  let extrude = vec4f(bytes) / 63;
  let edge = lineEdge(p, stroke.w * side.y * extrude.zw, stroke.x * extrude.xy);
  let own = widths[pickWidth(slot)];
  // A line that grows from nothing uses its current width.
  var width = own.x;
  if (width <= 0) { width = select(2 * stroke.x - 1 / view.ratio, stroke.x - stroke.y, stroke.y > 0); }
  var dash = select(view.color.xyz, own.yzw, view.dash.w != 0);
  var x = 0.0;
  var soft = 0.0;
  ${kind === 'linePattern' ? `
  let size = sizeOf(color);
  x = along * size.y / size.x * view.dash.x / width;` : `
  if (dash.y != 0) {
    if (dash.z <= 0) { return Out(${HIDDEN}, vec4f(), vec4f(), vec4f(), vec2f(), 0, 0); }
    let repeats = view.dash.x / dash.z / width;
    soft = view.dash.z / dash.z / width;
    // Dashes without gaps are a solid line, unless the line is very thin.
    if (dash.y < 0 && soft <= 0.5) { dash.y = 0; }
    x = along * repeats - longer * stroke.w * view.dash.y * repeats;
  }`}
  if (view.dash.y < 0) { x = along; }
  return Out(settled(edge.position), color, vec4f(stroke.xy, stroke.z * edge.squeeze, soft), vec4f(side, x, progress), dash.xy, row, edge.x);
}
fn distanceIn(at: u32, x: f32, y: u32) -> f32 {
  let i0 = u32(i32(floor(x))) & 255u;
  let row = at + y * 64u;
  let lane = i0 & 3u;
  let w0 = texels[row + (i0 >> 2u)];
  let d0 = f32((w0 >> (lane * 8u)) & 255u);
  var d1: f32;
  if (lane == 3u) {
    d1 = f32(texels[row + (((i0 + 1u) & 255u) >> 2u)] & 255u);
  } else {
    d1 = f32((w0 >> ((lane + 1u) * 8u)) & 255u);
  }
  return mix(d0, d1, fract(x));
}
/** The offset of the view has the place of the first row, the width of each, and whether it has steps. */
fn ramp(row: u32, progress: f32) -> vec4f {
  let width = view.offset.y;
  let at = u32(view.offset.x) + row * u32(width);
  let u = clamp(progress, 0, 1) * width;
  if (view.offset.z != 0) { return unpack4x8unorm(texels[at + u32(min(u, width - 1))]); }
  let t = u - 0.5;
  let i = clamp(vec2f(floor(t), floor(t) + 1), vec2f(0), vec2f(width - 1));
  return mix(unpack4x8unorm(texels[at + u32(i.x)]), unpack4x8unorm(texels[at + u32(i.y)]), fract(t));
}
@fragment fn fragment(in: Out) -> @location(0) vec4f {
  if (in.x < 0 || in.x > 8192 || foreign(in.position)) { discard; }
  let d = length(in.side.xy) * in.stroke.x;
  var alpha = clamp(min(d - (in.stroke.y - in.stroke.z), in.stroke.x - d) / in.stroke.z, 0, 1);
  let soft = in.stroke.w;
  if (in.dash.y != 0 && soft > 0) {
    let last = abs(in.dash.y) - 1;
    let y = clamp(last / 2 * (1 - in.side.y), 0, last);
    let x = in.side.z * 256 - 0.5;
    let at = u32(in.dash.x);
    let distance = mix(distanceIn(at, x, u32(y)), distanceIn(at, x, min(u32(y) + 1, u32(last))), fract(y)) / 255;
    alpha *= smoothstep(0.5 - soft, 0.5 + soft, distance);
  }
  ${kind === 'dash' ? 'return in.color * alpha;' : kind === 'gradient' ? `
  if (in.row == 0xffffffffu) { discard; }
  return ramp(in.row, in.side.w) * in.color.x * alpha;` : `
  let size = sizeOf(in.color);
  let p = vec2f(fract(in.side.z), 0.5 * in.side.y + 0.5) * (size + 2.0);
  return inkAt(u32(in.color.x), vec2i(size), p) * in.color.w * alpha;`}
}`;
