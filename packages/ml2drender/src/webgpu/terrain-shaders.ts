import * as repeats from './repeats.ts';
import { PLACE, SINES } from './map-shaders.ts';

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
export const PLANE = TERRAIN + SHADE_SURFACE + DEPTH + `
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
    return BuildingOut(surf.pos, vec4f(0.0), baseColor, vec4f(wn, 0.0, 2.0), vec4f(above, wallH, bitcast<f32>(c.w), 0.0), receiver${onWall});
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
      // wall_gradient in crates/core/src/render/light.rs.
      let foot = max(in.vary.z, 0.0);
      grad = clamp((clamp(above / wallH, 0.0, 1.0) + foot) * sqrt(max(in.vary.z + wallH, 0.0) / 150.0), 0.98 - 0.28 * view.lightDir.w, 1.0);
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
export const BUILDING = building(false);
export const PATTERNED_BUILDING = building(true);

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
  let at = globePoint(apart(p.xy));
  let v = at + vec3f(0, g[4].yz);
  let round = vec4f(at + v * height, 1);
  let xyw = mix(ground, vec3f(dot(g[0], round), dot(g[1], round), dot(g[3], round)), g[4].w);
  let n = normal.xyz;
  let east = normalize(vec3f(v.z, 0, -v.x));
  let south = vec3f(-east.z * v.y, east.z * v.x - east.x * v.z, east.x * v.y);
  let local = vec3f(dot(east, view.offset.xyz), dot(south, view.offset.xyz), dot(v, view.offset.xyz));
  let sun = mix(vec3f(view.offset.w, view.color.w, view.along), local, g[4].w);
  return Out(rolled(vec4f(xyw.xy, xyw.z - 0.01, xyw.z)), color, n, sun, shade.xy,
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
export const GLOBE_BUILDING = globeBuilding(false);
export const PATTERNED_GLOBE_BUILDING = globeBuilding(true);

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
/** The mask has shadows and the occlusion by walls, which add up as in GroundEffects. */
fn dark(mask: vec2f) -> f32 { return min(1., mask.r + mask.g); }
/** The point is in pixels from the corner of the view. */
fn paintAt(xy: vec2f) -> Paint {
  let dx = dpdx(xy) / view.size;
  let dy = dpdy(xy) / view.size;
  // The finest picture that has the point.
  for (var i = 0; i < 3; i++) {
    let map = view.maps[i];
    let uv = (xy - map.xy) * map.z / view.size;
    if (map.w == 0 || any(uv < vec2f(0)) || any(uv >= vec2f(1))) { continue; }
    var d = vec2f();
    if (i == 0) { d = textureSampleLevel(nearDark, smoothly, uv, 0.0).rg; }
    if (i == 1) { d = textureSampleLevel(middleDark, smoothly, uv, 0.0).rg; }
    if (i == 2) { d = textureSampleLevel(wholeDark, smoothly, uv, 0.0).rg; }
    if (i == 0) { return Paint(textureSampleGrad(near, smoothly, uv, dx * map.z, dy * map.z), dark(d)); }
    if (i == 1) { return Paint(textureSampleGrad(middle, smoothly, uv, dx * map.z, dy * map.z), dark(d)); }
    return Paint(textureSampleGrad(whole, smoothly, uv, dx * map.z, dy * map.z), dark(d));
  }
  return Paint(vec4f(), 0.0);
}
`;

// Invert the perspective division at the fragment depth, just like
// Drape::map_point. This also works for triangles clipped at the near plane.
export const DRAPE = TERRAIN + MAPS + `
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
export const BENT = `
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
export const GLOBE_TERRAIN = `${SURFACE}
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
