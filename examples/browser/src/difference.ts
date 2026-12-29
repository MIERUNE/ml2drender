const vertex = `#version 300 es
out vec2 uv;
void main() {
  uv = vec2(gl_VertexID & 1, gl_VertexID >> 1) * 2.0;
  gl_Position = vec4(uv * 2.0 - 1.0, 0, 1);
}`;

// HyAB (Abasi et al. 2020): the lightness difference plus the distance in a*b*. Unlike CIEDE2000 it suits large
// differences, such as a label that only one map has. Black against white is 100.
const fragment = `#version 300 es
precision highp float;
uniform sampler2D a, b;
uniform vec3 backdrop;
in vec2 uv;
out vec4 color;
vec3 lab(sampler2D image) {
  vec4 p = texture(image, uv);
  vec3 c = clamp(p.rgb + (1.0 - p.a) * backdrop, 0.0, 1.0);
  c = mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(0.04045, c));
  // To XYZ relative to D65.
  vec3 t = c * mat3(0.4124564, 0.3575761, 0.1804375, 0.2126729, 0.7151522, 0.0721750, 0.0193339, 0.1191920, 0.9503041)
    / vec3(0.95047, 1.0, 1.08883);
  t = mix(t * (24389.0 / 27.0 / 116.0) + 16.0 / 116.0, pow(t, vec3(1.0 / 3.0)), step(216.0 / 24389.0, t));
  return vec3(116.0 * t.y - 16.0, 500.0 * (t.x - t.y), 200.0 * (t.y - t.z));
}
void main() {
  vec3 d = lab(a) - lab(b);
  float hyab = abs(d.x) + length(d.yz);
  // A square root keeps small differences visible. The legend in main.css has the same stops.
  float t = sqrt(clamp(hyab / 100.0, 0.0, 1.0)) * 4.0;
  vec3 c = mix(vec3(0), vec3(0.318, 0.071, 0.486), clamp(t, 0.0, 1.0));
  c = mix(c, vec3(0.718, 0.216, 0.475), clamp(t - 1.0, 0.0, 1.0));
  c = mix(c, vec3(0.988, 0.537, 0.380), clamp(t - 2.0, 0.0, 1.0));
  c = mix(c, vec3(0.988, 0.992, 0.749), clamp(t - 3.0, 0.0, 1.0));
  color = vec4(c, 1);
}`;

/** Draws how much two pictures differ in color, as they change. */
export class Difference {
  private readonly canvas: HTMLCanvasElement;
  private readonly gl: WebGL2RenderingContext;
  private readonly textures: WebGLTexture[];
  private readonly backdrop: WebGLUniformLocation | null;
  private pending = 0;

  constructor(canvas: HTMLCanvasElement) {
    this.canvas = canvas;
    const gl = canvas.getContext('webgl2', { alpha: false, antialias: false });
    if (!gl) throw new Error('The color difference needs WebGL 2.');
    this.gl = gl;
    const program = gl.createProgram();
    for (const [type, source] of [[gl.VERTEX_SHADER, vertex], [gl.FRAGMENT_SHADER, fragment]] as const) {
      const shader = gl.createShader(type)!;
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      gl.attachShader(program, shader);
    }
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(program) ?? 'WebGL failed');
    gl.useProgram(program);
    gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, true);
    gl.pixelStorei(gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL, true);
    this.backdrop = gl.getUniformLocation(program, 'backdrop');
    this.textures = ['a', 'b'].map((name, unit) => {
      const texture = gl.createTexture();
      gl.activeTexture(gl.TEXTURE0 + unit);
      gl.bindTexture(gl.TEXTURE_2D, texture);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 1, 1, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
      for (const wrap of [gl.TEXTURE_WRAP_S, gl.TEXTURE_WRAP_T]) gl.texParameteri(gl.TEXTURE_2D, wrap, gl.CLAMP_TO_EDGE);
      for (const filter of [gl.TEXTURE_MIN_FILTER, gl.TEXTURE_MAG_FILTER]) gl.texParameteri(gl.TEXTURE_2D, filter, gl.LINEAR);
      gl.uniform1i(gl.getUniformLocation(program, name), unit);
      return texture;
    });
    this.setBackdrop(false);
  }

  /** The page's color behind the maps. Both show it where they are transparent. */
  setBackdrop(globe: boolean) {
    const [r, g, b] = globe ? [20, 36, 65] : [237, 242, 246];
    this.gl.uniform3f(this.backdrop, r / 255, g / 255, b / 255);
  }

  /** Takes the picture of side 0 or 1. A WebGL canvas keeps it only until its frame ends. */
  update(side: 0 | 1, picture: HTMLCanvasElement) {
    if (!picture.width || !picture.height) return;
    const { gl, canvas } = this;
    gl.activeTexture(gl.TEXTURE0 + side);
    gl.bindTexture(gl.TEXTURE_2D, this.textures[side]);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, picture);
    if (canvas.width !== picture.width) canvas.width = picture.width;
    if (canvas.height !== picture.height) canvas.height = picture.height;
    // Both sides often change in one frame.
    this.pending ||= requestAnimationFrame(() => this.draw());
  }

  draw() {
    cancelAnimationFrame(this.pending);
    this.pending = 0;
    this.gl.viewport(0, 0, this.canvas.width, this.canvas.height);
    this.gl.drawArrays(this.gl.TRIANGLES, 0, 3);
  }
}
