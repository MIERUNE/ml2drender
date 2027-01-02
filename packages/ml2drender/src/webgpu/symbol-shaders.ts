import { PLACE, VIEW } from './map-shaders.ts';
import { BENT } from './terrain-shaders.ts';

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
export const circle = (hides = false) => `${DISK}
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
export const CIRCLE = circle();

/** Convex shapes of four corners in pixels. The same coverage as `draw_convex` in crates/core/src/custom_layer.rs: the
 * product of two strips, each between opposite edges, from distances that are linear on the screen. */
export const SHAPE = `
struct View { transform: vec4f, pixel: vec2f, size: vec2f }
@group(0) @binding(0) var<uniform> view: View;
struct Quad {
  @builtin(position) position: vec4f,
  /** Distances inside the edges, plus one half. */
  @location(0) @interpolate(linear) inside: vec4f,
  @location(1) @interpolate(flat) color: vec4f,
}
/** In the pixels of the output, which can be smaller than those of the corners. */
fn own(p: vec2f) -> vec2f { return ((p * view.transform.xy + view.transform.zw) * vec2f(1, -1) + 1) / 2 * view.size; }
@vertex fn vs(@builtin(vertex_index) i: u32, @location(0) ab: vec4f, @location(1) cd: vec4f, @location(2) color: vec4f) -> Quad {
  let q = array(own(ab.xy), own(ab.zw), own(cd.xy), own(cd.zw));
  let m = q[2] - q[0];
  let n = q[3] - q[1];
  let area = m.x * n.y - m.y * n.x;
  if (area == 0) { return Quad(vec4f(0, 0, 0, 1), vec4f(), vec4f()); }
  let corner = vec2f(vec2u(0x32u >> i, 0x2cu >> i) & vec2u(1));
  let at = mix(min(min(q[0], q[1]), min(q[2], q[3])) - 1, max(max(q[0], q[1]), max(q[2], q[3])) + 1, corner);
  var inside: vec4f;
  for (var k = 0u; k < 4; k++) {
    let d = q[(k + 1) % 4] - q[k];
    let length = length(d);
    let p = at - q[k];
    inside[k] = select(1.0, 0.5 + (d.x * p.y - d.y * p.x) * sign(area) / max(length, 1e-9), length > 1e-4);
  }
  return Quad(vec4f((at / view.size * 2 - 1) * vec2f(1, -1), 0, 1), inside, color);
}
@fragment fn fs(q: Quad) -> @location(0) vec4f {
  let d = saturate(q.inside);
  return q.color * (max(d.x + d.z - 1, 0) * max(d.y + d.w - 1, 0));
}
`;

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
export const point = (depth = '', bent = false, hides = false) => `${DISK}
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
export const POINT = point();

// Upright glyphs use the CPU's pixel-center rules. Rotated ones interpolate
// texture coordinates on the triangles used by the CPU's symbol renderer.
export const label = (hides = false) => `${PLACE}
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
    let r = vec2f(c.x * v.x - c.y * v.y, c.y * v.x + c.x * v.y);
    // The axes of labels that follow a rolled viewport.
    let axes = view.offset;
    out.position = moved(record.at, select(r, r.x * axes.xy + r.y * axes.zw, any(axes != vec4f())));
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
export const LABEL = label();
