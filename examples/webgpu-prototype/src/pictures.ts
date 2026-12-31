// Shaders of layers that show textures: raster tiles, images and elevations, and of heatmaps. They follow the
// CPU's formulas in crates/core/src/render/{raster_layer,dem,heatmap}.rs.

const PI = 'const PI = 3.14159265358979;';

/** Triangles in output pixels with one texture. `view` is the common prefix, which this extends. */
const picture = (view: string) => `${view}
${PI}
@group(1) @binding(0) var<storage, read> numbers: array<f32>;
@group(1) @binding(1) var image: texture_2d<f32>;
struct Out { @builtin(position) position: vec4f, @location(0) @interpolate(linear) uvq: vec3f }
@vertex fn vertex(@location(0) p: vec2f, @location(1) uvq: vec3f) -> Out {
  return Out(vec4f(p * view.scale + view.shift, 0, 1), uvq);
}
fn texel(p: vec2i) -> vec4f {
  return textureLoad(image, clamp(p, vec2i(0), vec2i(textureDimensions(image)) - 1), 0);
}
/** p is in texels. */
fn sampled(p: vec2f) -> vec4f {
  if (view.dash.x != 0) { return texel(vec2i(floor(p))); }
  let corner = floor(p - 0.5);
  let f = p - 0.5 - corner;
  let i = vec2i(corner);
  return mix(mix(texel(i), texel(i + vec2i(1, 0)), f.x), mix(texel(i + vec2i(0, 1)), texel(i + 1), f.x), f.y);
}
fn color4(i: u32) -> vec4f { return vec4f(numbers[i], numbers[i + 1], numbers[i + 2], numbers[i + 3]); }
`;

export const raster = (view: string) => `${picture(view)}
/** What shows below a tile that is new: \`view.offset\` has the scale and the corner of its part, and how much of the tile shows. */
@group(1) @binding(2) var parent: texture_2d<f32>;
fn below(p: vec2i) -> vec4f {
  return textureLoad(parent, clamp(p, vec2i(0), vec2i(textureDimensions(parent)) - 1), 0);
}
fn belowAt(p: vec2f) -> vec4f {
  if (view.color.x != 0) { return below(vec2i(floor(p))); }
  let corner = floor(p - 0.5);
  let f = p - 0.5 - corner;
  let i = vec2i(corner);
  return mix(mix(below(i), below(i + vec2i(1, 0)), f.x), mix(below(i + vec2i(0, 1)), below(i + 1), f.x), f.y);
}
@fragment fn fragment(in: Out) -> @location(0) vec4f {
  if (foreign(in.position)) { discard; }
  let uv = in.uvq.xy / in.uvq.z;
  var t = sampled(uv * vec2f(textureDimensions(image)));
  if (view.offset.w < 1) {
    t = mix(belowAt((view.offset.yz + uv * view.offset.x) * vec2f(textureDimensions(parent))), t, view.offset.w);
  }
  let c = select(t.rgb, t.rgb / t.a, t.a > 0);
  let alpha = t.a * numbers[0];
  let w = vec3f(numbers[5], numbers[6], numbers[7]);
  var rgb = vec3f(dot(c, w), dot(c, w.zxy), dot(c, w.yzx));
  rgb += ((c.r + c.g + c.b) / 3 - rgb) * numbers[3];
  rgb = (rgb - 0.5) * numbers[4] + 0.5;
  return vec4f((numbers[1] + numbers[2] * rgb) * alpha, alpha);
}`;

export const hillshade = (view: string) => `${picture(view)}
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
/** The cosine of the angle between the light and the ground. */
fn facing(d: vec2f, ray: vec4f) -> f32 {
  return clamp((ray.x - (d.y * ray.z * ray.y - d.x * ray.w * ray.y)) / sqrt(1 + dot(d, d)), 0, 1);
}
fn lit(shade: f32, l: Light) -> vec4f {
  if (shade > 0.5) { return l.highlight * (2 * shade - 1); }
  return l.shadow * (1 - 2 * shade);
}
@fragment fn fragment(in: Out) -> @location(0) vec4f {
  if (foreign(in.position)) { discard; }
  // The texture has one texel more on each side than the tile.
  let size = vec2f(textureDimensions(image));
  var slope = (sampled(in.uvq.xy * (size - 2) + 1).xy - 128.0 / 255) * 8;
  // How long a Mercator unit is on the ground.
  if (view.dash.z > 0) { slope *= cosh(PI * (1 - 2 * (view.dash.y + in.uvq.y * view.dash.z))); }
  let strength = numbers[1];
  let azimuth = numbers[2];
  let first = light(0);
  let turned = abs(wrap((aspect(slope) + azimuth) / PI + 0.5) - 1);
  let boosted = slope * strength * 2;
  switch (i32(numbers[0])) {
    case 1: {
      let c = acos(facing(boosted, first.ray));
      let s = atan(length(boosted)) * 4 / PI / PI;
      return first.shadow * c * s + first.highlight * (PI / 2 - c) * s;
    }
    case 2: {
      let s = atan(length(boosted)) * 2 / PI;
      return first.shadow * s * (1 - turned) + first.highlight * s * turned;
    }
    case 3: {
      let count = u32(numbers[5]);
      var sum = vec4f();
      for (var i = 0u; i < count; i++) {
        let l = light(i);
        sum += lit(facing(boosted, l.ray), l) / f32(count);
      }
      return sum;
    }
    case 4: { return lit(facing(boosted, first.ray), first); }
    default: {
      var angle = atan(0.625 * length(slope));
      if (strength != 0.5) { angle = (pow(numbers[3], angle) - 1) / numbers[4] * PI / 2; }
      let k = clamp(strength * 2, 0, 1);
      let accent = color4(6) * (1 - cos(angle)) * k;
      let shade = mix(first.shadow, first.highlight, turned) * sin(angle) * k;
      return accent * (1 - shade.a) + shade;
    }
  }
}`;

export const relief = (view: string) => `${picture(view)}
@fragment fn fragment(in: Out) -> @location(0) vec4f {
  if (foreign(in.position)) { discard; }
  // The texture has two texels more on each side than the tile.
  let size = vec2f(textureDimensions(image));
  let bytes = sampled(in.uvq.xy * (size - 4) + 2).rgb * 255;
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
  // Two stops in one place change the color at once.
  var t = select(0.0, 1.0, height > base);
  if (gap != 0) { t = clamp((height - base) / gap, 0, 1); }
  let colors = 6 + count;
  return mix(color4(colors + low * 4), color4(colors + high * 4), t) * numbers[4];
}`;

/** Adds the kernels of points in a target of a quarter of the size. */
export const kernel = (view: string) => `${view}
struct Out { @builtin(position) position: vec4f, @location(0) @interpolate(linear) p: vec2f, @location(1) @interpolate(flat) peak: f32 }
@vertex fn vertex(@builtin(vertex_index) i: u32, @location(0) center: vec2f, @location(1) flags: u32) -> Out {
  let kernel = colors[classes[flags & 0x3fffffff]];
  let peak = kernel.x * view.dash.x * 0.3989423;
  const ZERO = 1.0 / 255 / 16;
  if (flags >> 31 == 0 || !(peak > ZERO)) { return Out(vec4f(0, 0, 0, 1), vec2f(), 0); }
  let corner = vec2f(vec2u(0x32u >> i, 0x2cu >> i) & vec2u(1)) * 2 - 1;
  // Up to where the kernel falls to ZERO.
  let p = corner * sqrt(-2 * log(ZERO / peak)) / 3;
  return Out(vec4f(place(center) + turned(p * kernel.y) * view.pixel, 0, 1), p, peak);
}
@fragment fn fragment(in: Out) -> @location(0) vec4f { return vec4f(in.peak * exp(-4.5 * dot(in.p, in.p)), 0, 0, 0); }`;

export const heatmap = (view: string) => `${view}
@group(1) @binding(0) var<storage, read> numbers: array<f32>;
@group(1) @binding(1) var density: texture_2d<f32>;
@vertex fn vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
  return vec4f(vec2f(vec2u(i & 1u, i >> 1u)) * 4.0 - 1.0, 0, 1);
}
fn texel(p: vec2i) -> f32 {
  return textureLoad(density, clamp(p, vec2i(0), vec2i(textureDimensions(density)) - 1), 0).r;
}
fn ramp(i: i32) -> vec4f {
  let at = 1 + clamp(i, 0, 255) * 4;
  return vec4f(numbers[at], numbers[at + 1], numbers[at + 2], numbers[at + 3]);
}
@fragment fn fragment(@builtin(position) position: vec4f) -> @location(0) vec4f {
  let p = position.xy / view.size * vec2f(textureDimensions(density)) - 0.5;
  let i = vec2i(floor(p));
  let f = p - floor(p);
  let d = mix(mix(texel(i), texel(i + vec2i(1, 0)), f.x), mix(texel(i + vec2i(0, 1)), texel(i + 1), f.x), f.y);
  let t = min(d, 2) * 256 - 0.5;
  return mix(ramp(i32(floor(t))), ramp(i32(floor(t)) + 1), fract(t)) * numbers[0];
}`;
