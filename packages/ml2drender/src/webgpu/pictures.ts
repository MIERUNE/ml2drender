// Shaders of layers that show textures: raster tiles, images and elevations, and of heatmaps. They follow the
// CPU's formulas in crates/core/src/render/{raster_layer,dem,heatmap}.rs.

const PI = 'const PI = 3.14159265358979;';

/** Triangles in output pixels or in units of a tile, or a whole tile on a globe, with one texture. `view` is the common prefix, which this extends. */
const picture = (view: string, globe: boolean) => `${view}
${PI}
@group(1) @binding(0) var<storage, read> numbers: array<f32>;
@group(1) @binding(1) var image: texture_2d<f32>;
@group(1) @binding(3) var nearestSampler: sampler;
@group(1) @binding(4) var linearSampler: sampler;
struct Out { @builtin(position) position: vec4f, @location(0) uvq: vec3f }
${globe ? `@vertex fn vertex(@builtin(vertex_index) i: u32) -> Out {
  let p = cellCorner(i);
  return Out(project(p), vec3f(clamp(p / 8192, vec2f(0), vec2f(1)), 1));
}` : `@vertex fn vertex(@location(0) p: vec2f, @location(1) uvq: vec3f) -> Out {
  return Out(project(p), uvq);
}`}
fn pictureUV(in: Out) -> vec2f {
  if (view.dash.w != 0) { return unpack2x16unorm(textureLoad(owners, vec2i(in.position.xy), 0).y); }
  return in.uvq.xy / in.uvq.z;
}
fn sampled(uv: vec2f) -> vec4f {
  if (view.dash.x != 0) { return textureSampleLevel(image, nearestSampler, uv, 0.0); }
  return textureSampleLevel(image, linearSampler, uv, 0.0);
}
fn color4(i: u32) -> vec4f { return vec4f(numbers[i], numbers[i + 1], numbers[i + 2], numbers[i + 3]); }
`;

export const raster = (view: string, globe = false) => `${picture(view, globe)}
/** What shows below a tile that is new: \`view.offset\` has the scale and the corner of its part, and how much of the tile shows. */
@group(1) @binding(2) var parent: texture_2d<f32>;
fn bilinear(tex: texture_2d<f32>, uv: vec2f) -> vec4f {
  let size = vec2i(textureDimensions(tex));
  let p = clamp(uv * vec2f(size) - 0.5, vec2f(0), vec2f(size - 1));
  let a = vec2i(p);
  let b = min(a + 1, size - 1);
  let f = fract(p);
  let top = mix(textureLoad(tex, a, 0), textureLoad(tex, vec2i(b.x, a.y), 0), f.x);
  let bottom = mix(textureLoad(tex, vec2i(a.x, b.y), 0), textureLoad(tex, b, 0), f.x);
  return mix(top, bottom, f.y);
}
fn belowAt(uv: vec2f) -> vec4f {
  if (view.color.x != 0) { return textureSampleLevel(parent, nearestSampler, uv, 0.0); }
  if (view.color.y != 0) { return bilinear(parent, uv); }
  return textureSampleLevel(parent, linearSampler, uv, 0.0);
}
/** Like the CPU and GL JS, choose the level of a texture for each pixel, and average along the longer side of its
 * footprint on a tilted map. See sample_anisotropic in crates/core/src/render/raster_layer/sampling.rs. */
fn fitting(tex: texture_2d<f32>, nearest: bool, uv: vec2f, dx: vec2f, dy: vec2f) -> vec4f {
  let size = vec2f(textureDimensions(tex));
  let tx = dx * size;
  let ty = dy * size;
  let major = max(dot(tx, tx), dot(ty, ty));
  let area = abs(tx.x * ty.y - tx.y * ty.x);
  const SIN20 = 0.3420201;
  let tilted = view.globe[6].w != 0 && view.globe[8].y > SIN20;
  let ratio = select(1.0, clamp(major / area, 1, 16), tilted && area > 0 && major > 1);
  let rho = major / (ratio * ratio);
  if (rho <= 1 && nearest && ratio < 1.5) { return textureSampleLevel(tex, nearestSampler, uv, 0.0); }
  let level = clamp(ceil(log2(max(rho, 1e-9)) / 2 - 0.5), 0, f32(textureNumLevels(tex) - 1));
  let count = round(ratio);
  let along = select(dy, dx, dot(tx, tx) >= dot(ty, ty));
  var sum = vec4f();
  for (var i = 0.0; i < count; i += 1) { sum += textureSampleLevel(tex, linearSampler, uv + along * ((i + 0.5) / count - 0.5), level); }
  return sum / count;
}
@fragment fn fragment(in: Out) -> @location(0) vec4f {
  let smooth_ = in.uvq.xy / in.uvq.z;
  let dx = dpdx(smooth_);
  let dy = dpdy(smooth_);
  if (foreign(in.position)) { discard; }
  let uv = pictureUV(in);
  var t: vec4f;
  if (textureNumLevels(image) > 1) { t = fitting(image, view.dash.x != 0, uv, dx, dy); }
  else if (view.color.y != 0 && view.dash.x == 0) { t = bilinear(image, uv); }
  else { t = sampled(uv); }
  if (view.offset.w < 1) {
    let at = view.offset.yz + uv * view.offset.x;
    var below: vec4f;
    if (textureNumLevels(parent) > 1) { below = fitting(parent, view.color.x != 0, at, dx * view.offset.x, dy * view.offset.x); }
    else { below = belowAt(at); }
    t = mix(below, t, view.offset.w);
  }
  let c = select(t.rgb, t.rgb / t.a, t.a > 0);
  let alpha = t.a * numbers[0];
  let w = vec3f(numbers[5], numbers[6], numbers[7]);
  var rgb = vec3f(dot(c, w), dot(c, w.zxy), dot(c, w.yzx));
  rgb += ((c.r + c.g + c.b) / 3 - rgb) * numbers[3];
  rgb = (rgb - 0.5) * numbers[4] + 0.5;
  return vec4f((numbers[1] + numbers[2] * rgb) * alpha, alpha);
}`;

export const hillshade = (view: string, globe = false) => `${picture(view, globe)}
struct Light { ray: vec4f, shadow: vec4f, highlight: vec4f }
fn light(i: u32) -> Light {
  let at = 10 + i * 12;
  return Light(color4(at), color4(at + 4), color4(at + 8));
}
fn aspect(d: vec2f) -> f32 {
  if (d.x != 0) { return atan2(d.y, -d.x); }
  return PI / 2 * select(-1.0, 1.0, d.y > 0);
}
fn wrap(x: f32) -> f32 { return x - 2 * floor(x / 2); }
/** How much steeper the slopes in a texture are than the ground, as a power of two: more at low zooms. */
fn gain(zoom: f32) -> f32 {
  return min(zoom - 15, 0) * select(select(0.3, 0.35, zoom < 4.5), 0.4, zoom < 2);
}
/** The cosine of the angle between the light and the ground. */
fn facing(d: vec2f, ray: vec4f, normalLength: f32) -> f32 {
  return clamp((ray.x - (d.y * ray.z * ray.y - d.x * ray.w * ray.y)) / normalLength, 0, 1);
}
fn lit(shade: f32, l: Light) -> vec4f {
  return select(l.shadow, l.highlight, shade > 0.5) * abs(2 * shade - 1);
}
@fragment fn fragment(in: Out) -> @location(0) vec4f {
  if (foreign(in.position)) { discard; }
  // The texture has one texel more on each side than the tile.
  let size = vec2f(textureDimensions(image));
  let uv = pictureUV(in);
  var slope = (sampled((uv * (size - 2) + 1) / size).xy - 128.0 / 255) * 8;
  // How long a Mercator unit is on the ground.
  if (view.dash.z > 0) {
    slope *= cosh(PI * (1 - 2 * (view.dash.y + uv.y * view.dash.z)));
    let middle = numbers[10 + 12 * u32(numbers[5])];
    if (middle >= 0) { slope *= exp2(gain(round(-log2(view.dash.z))) - gain(middle)); }
  }
  let strength = numbers[1];
  let method = i32(numbers[0]);
  let boosted = slope * strength * 2;
  // Only the directional methods need a normal. All lights share its length.
  if (method == 1 || method == 3 || method == 4) {
    let normalLength = sqrt(1 + dot(boosted, boosted));
    if (method == 3) {
      let count = u32(numbers[5]);
      var sum = vec4f();
      for (var i = 0u; i < count; i++) {
        let l = light(i);
        sum += lit(facing(boosted, l.ray, normalLength), l) / f32(count);
      }
      return sum;
    }
    let first = light(0);
    let shade = facing(boosted, first.ray, normalLength);
    if (method == 4) { return lit(shade, first); }
    let c = acos(shade);
    let s = atan(length(boosted)) * 4 / PI / PI;
    return first.shadow * c * s + first.highlight * (PI / 2 - c) * s;
  }
  let first = light(0);
  let turned = abs(wrap((aspect(slope) + numbers[2]) / PI + 0.5) - 1);
  if (method == 2) {
    let s = atan(length(boosted)) * 2 / PI;
    return first.shadow * s * (1 - turned) + first.highlight * s * turned;
  }
  var angle = atan(0.625 * length(slope));
  if (strength != 0.5) { angle = (pow(numbers[3], angle) - 1) / numbers[4] * PI / 2; }
  let k = clamp(strength * 2, 0, 1);
  let accent = color4(6) * (1 - cos(angle)) * k;
  let shade = mix(first.shadow, first.highlight, turned) * sin(angle) * k;
  return accent * (1 - shade.a) + shade;
}`;

export const relief = (view: string, globe = false) => `${picture(view, globe)}
@fragment fn fragment(in: Out) -> @location(0) vec4f {
  if (foreign(in.position)) { discard; }
  // The texture has two texels more on each side than the tile.
  let size = vec2f(textureDimensions(image));
  let bytes = sampled((pictureUV(in) * (size - 4) + 2) / size).rgb * 255;
  let height = bytes.r * numbers[0] + bytes.g * numbers[1] + bytes.b * numbers[2] - numbers[3];
  let count = u32(numbers[5]);
  var low = 0u;
  var high = count - 1;
  while (high - low > 1) {
    let middle = (low + high) / 2;
    if (height < numbers[6 + middle]) { high = middle; } else { low = middle; }
  }
  let base = numbers[6 + low];
  let gap = numbers[6 + high] - base;
  // Two stops in one place change the color at once. At the place itself, take the first color, like ColorRamp::lookup.
  var t = select(0.0, 1.0, height > base);
  if (gap == 0 && height == base) { low = 0; }
  if (gap != 0) { t = clamp((height - base) / gap, 0, 1); }
  let colors = 6 + count;
  return mix(color4(colors + low * 4), color4(colors + high * 4), t) * numbers[4];
}`;

/** Adds the kernels of points in a target of a quarter of the size. */
export const kernel = (view: string) => `${view}
struct Out { @builtin(position) position: vec4f, @location(0) p: vec2f, @location(1) @interpolate(flat) peak: f32 }
/** Corner i of the squares into which GL JS and the CPU cut a kernel on a globe. */
fn kernelCorner(i: u32) -> vec2f {
  let corner = vec2u(0x32u >> (i % 6), 0x2cu >> (i % 6)) & vec2u(1);
  let at = vec2f(vec2u(i / 6 % 3, i / 18) + corner);
  return sign(at - 1.5) * select(vec2f(3.0 / 7.0), vec2f(1), abs(at - 1.5) > vec2f(1));
}
@vertex fn vertex(@builtin(vertex_index) i: u32, @location(0) center: vec2f, @location(1) flags: u32) -> Out {
  let kernel = colors[pick0(flags & 0x3fffffff)];
  let peak = kernel.x * view.dash.x * 0.3989423;
  const ZERO = 1.0 / 255 / 16;
  if (flags >> 31 == 0 || !(peak > ZERO)) { return Out(vec4f(0, 0, 0, 1), vec2f(), 0); }
  let round = view.globe[6].w != 0;
  let corner = select(vec2f(vec2u(0x32u >> i, 0x2cu >> i) & vec2u(1)) * 2 - 1, kernelCorner(i), round);
  // Up to where the kernel falls to ZERO.
  let p = corner * sqrt(-2 * log(ZERO / peak)) / 3;
  // Of a tile across the end of a flat map, each copy has the points on its side.
  if (round && moved(center, vec2f(0)).z < -1e5) { return Out(vec4f(0, 0, 0, 1), vec2f(), 0); }
  if (round) { return Out(aside(center, p * kernel.y), p, peak); }
  return Out(moved(center, p * kernel.y), p, peak);
}
@fragment fn fragment(in: Out) -> @location(0) vec4f { return vec4f(in.peak * exp(-4.5 * dot(in.p, in.p)), 0, 0, 0); }`;

/**
 * The fog over the ground of a tilted map, with the formulas of crates/core/src/render/sky.rs, which follow
 * fog.fragment.glsl of GL JS. `numbers` are those of Sky::gpu_fog there.
 */
export const fog = (view: string) => `${view}
@group(1) @binding(0) var<storage, read> numbers: array<f32>;
/** Where the ground is on the globe, seen from the camera in distances of the middle of the view, and how far it is on the flat map. */
struct Out { @builtin(position) position: vec4f, @location(0) at: vec4f }
@vertex fn vertex(@builtin(vertex_index) i: u32) -> Out {
  let g = view.globe;
  let p = cellCorner(i);
  let end = (g[7].x - p.x) * g[7].y > 0;
  let q = vec2f(select(p.x, g[7].x, end), clamp(p.y, 0, 8192));
  var at = globePoint(apart(q));
  if (abs(p.y) >= 30000) { at = vec3f(0, sign(-p.y) - g[4].y, -g[4].z); }
  let v = vec4f(at, 1);
  let round = vec3f(dot(g[0], v) * view.size.x / view.size.y / 3, dot(g[1], v) / 3, dot(g[3], v));
  return Out(project(p), vec4f(round, 1 + place(q).y * g[8].y / 3));
}
fn color4(i: u32) -> vec4f { return vec4f(numbers[i], numbers[i + 1], numbers[i + 2], numbers[i + 3]); }
@fragment fn fragment(in: Out) -> @location(0) vec4f {
  let globeness = view.globe[4].w;
  let ground = numbers[12];
  let flat = numbers[15] * (1 - 1 / in.at.w);
  let far = length(in.at.xyz) * view.globe[8].z / numbers[16];
  let round = (far - 1) / max(far * numbers[17], 1e-12);
  let depth = select(mix(flat, round, globeness), flat, globeness == 0);
  if (depth <= ground) { discard; }
  var late = 0.0;
  if (numbers[13] < 1) { late = smoothstep(numbers[13], 1, depth); }
  var color = pow(mix(color4(0), color4(4), late), vec4f(1 / 2.2));
  if (globeness > 0 && globeness < 1 && flat >= 1) {
    let up = upright(vec2f(in.position.x - view.size.x / 2, view.size.y / 2 - in.position.y)).y;
    let above = (up - numbers[19]) * (1 - globeness);
    if (above > 0) { color = mix(color4(8), color, select(0.0, pow(max(1 - above / numbers[18], 0), 2), numbers[18] > 0)); }
  }
  return color * pow(clamp((depth - ground) / (1 - ground), 0, 1), 2) * numbers[14];
}`;

/** The Gaussian integrated over a line segment or one strip of a polygon.
 * Inputs are device pixels, on a tilted map those of the map from above. Match render/heatmap/geometry.rs. */
export const heatSpans = (view: string) => `${view}
struct Span {
  @builtin(position) position: vec4f,
  @location(0) @interpolate(flat) frame: vec4f,
  @location(1) @interpolate(flat) data: vec4f,
}
@vertex fn vertex(@builtin(vertex_index) i: u32, @location(0) frame: vec4f, @location(1) data: vec4f) -> Span {
  let corner = vec2f(vec2u(0x32u >> i, 0x2cu >> i) & vec2u(1)) * 2 - 1;
  // A picture of the distant ground is smaller than the view.
  let size = vec4f(data.xyz / view.smaller, data.w);
  let p = corner * (size.xy + 4 * size.z);
  let shifted = vec4f((frame.xy + view.dash.xy) / view.smaller, frame.zw);
  let screen = shifted.xy + p.x * frame.zw + p.y * vec2f(-frame.w, frame.z);
  // On a tilted map, this is a point of the ground from the middle of the view.
  let tilt = view.offset;
  if (tilt.z != 0) {
    return Span(rolled(vec4f(screen * vec2f(1, -tilt.y) / view.size * 2, 0, 1 - screen.y * tilt.x / tilt.z)), shifted, size);
  }
  return Span(vec4f((screen / view.size * 2 - 1) * vec2f(1, -1), 0, 1), shifted, size);
}
fn cdf(x: f32) -> f32 {
  let t = 1 / (1 + 0.2316419 * abs(x));
  let p = ((((1.3302745 * t - 1.821256) * t + 1.7814779) * t - 0.35656378) * t + 0.31938154) * t;
  let tail = 0.3989423 * exp(-0.5 * x * x) * p;
  return select(1 - tail, tail, x < 0);
}
fn integral(x: f32, h: f32) -> f32 {
  if (abs(x) < h - 5) { return 1; }
  return max(cdf(h - abs(x)) - cdf(-h - abs(x)), 0);
}
@fragment fn fragment(in: Span) -> @location(0) vec4f {
  // Evaluate at the texel center. Interpolation from snapped corners shifts
  // a narrow Gaussian across an entire long segment.
  var at = in.position.xy * (view.size / floor(view.size / 4));
  let tilt = view.offset;
  if (tilt.z != 0) {
    at = upright((at - view.size / 2) * vec2f(1, -1)) * vec2f(1, -1);
    let y = at.y / (tilt.y + at.y * tilt.x / tilt.z);
    at = vec2f(at.x * (1 - y * tilt.x / tilt.z), y);
  }
  let d = at - in.frame.xy;
  let along = dot(d, in.frame.zw) / in.data.z;
  let across = dot(d, vec2f(-in.frame.w, in.frame.z)) / in.data.z;
  var row = exp(-0.5 * across * across);
  if (in.data.y > 0) { row = integral(across, in.data.y / in.data.z); }
  return vec4f(quantizeToF16(in.data.w * integral(along, in.data.x / in.data.z) * row), 0, 0, 0);
}`;

export const heatmap = (view: string) => `${view}
@group(1) @binding(0) var<storage, read> numbers: array<f32>;
@group(1) @binding(1) var density: texture_2d<f32>;
@group(1) @binding(4) var linearSampler: sampler;
@vertex fn vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
  if (view.globe[6].w != 0 && view.along <= 0) { return project(worldCorner(i)); }
  return vec4f(vec2f(vec2u(i & 1u, i >> 1u)) * 4.0 - 1.0, 0, 1);
}
fn ramp(i: i32) -> vec4f {
  let at = 1 + clamp(i, 0, 255) * 4;
  return vec4f(numbers[at], numbers[at + 1], numbers[at + 2], numbers[at + 3]);
}
@fragment fn fragment(@builtin(position) position: vec4f) -> @location(0) vec4f {
  if (foreign(position) || (view.along > 0 && !onSphere(position.xy))) { discard; }
  let d = textureSampleLevel(density, linearSampler, position.xy / view.size, 0.0).r;
  let t = min(d, 2) * 256 - 0.5;
  return mix(ramp(i32(floor(t))), ramp(i32(floor(t)) + 1), fract(t)) * numbers[0];
}`;
