// Draws the prototype's private frame format (see crates/core/src/gpu.rs) with WebGPU.
import type { Frame, Hits } from './core.ts';

type Buffer = 'vertex' | 'index' | 'class0' | 'shade0' | 'class1' | 'shade1';
interface Write { mesh: number; buffer: Buffer; offset: number; start: number; length: number }
interface Header {
  width: number;
  height: number;
  pixelRatio: number;
  clear: [number, number, number, number];
  /** `shades` has the size of one buffer for each channel: the color, and the stroke of a line. */
  creates: { mesh: number; vertex: number; index: number; class: number; shades: number[] }[];
  /** New shade buffers, whose contents follow in the writes. */
  resizes: { mesh: number; channel: 0 | 1; size: number }[];
  writes: Write[];
  /** `pieces` are the first index and the count of each part, in drawing order. */
  draws: { mesh: number; kind: Kind; pieces: [number, number][]; clip: [number, number, number, number]; toScreen: [number, number, number, number] }[];
  drops: number[];
}
type Kind = 'fill' | 'line';
interface Mesh { buffers: Partial<Record<Buffer, GPUBuffer>>; bind: GPUBindGroup }

const VIEW = `
struct View { scale: vec2f, shift: vec2f, pixel: vec2f }
@group(0) @binding(0) var<uniform> view: View;
@group(1) @binding(0) var<storage, read> classes: array<u32>;
@group(1) @binding(1) var<storage, read> colors: array<vec4f>;`;

const FILL = `${VIEW}
struct Out { @builtin(position) position: vec4f, @location(0) @interpolate(flat) color: vec4f }
@vertex fn vertex(@location(0) p: vec2f, @location(1) slot: u32) -> Out {
  return Out(vec4f(p * view.scale + view.shift, 0, 1), colors[classes[slot]]);
}
@fragment fn fragment(in: Out) -> @location(0) vec4f { return in.color; }`;

// The same formulas as the CPU's strips (crates/core/src/render/line/strip.rs).
const LINE = `${VIEW}
@group(1) @binding(2) var<storage, read> strokeClasses: array<u32>;
/** How far a line reaches from its center, how far its gap does, its soft edge, and its offset. */
@group(1) @binding(3) var<storage, read> strokes: array<vec4f>;
struct Out {
  @builtin(position) position: vec4f,
  @location(0) @interpolate(flat) color: vec4f,
  @location(1) @interpolate(flat) stroke: vec3f,
  @location(2) @interpolate(linear) side: vec2f,
}
@vertex fn vertex(@location(0) p: vec2f, @location(1) bytes: vec4i, @location(2) flags: u32) -> Out {
  let slot = flags & 0x3fffffff;
  let side = vec2f(f32((flags >> 30) & 1), select(-1.0, 1.0, flags >> 31 == 1));
  let stroke = strokes[strokeClasses[slot]];
  let extrude = vec4f(bytes) / 63;
  let shift = stroke.w * side.y * extrude.zw + stroke.x * extrude.xy;
  return Out(vec4f(p * view.scale + view.shift + shift * view.pixel, 0, 1), colors[classes[slot]], stroke.xyz, side);
}
@fragment fn fragment(in: Out) -> @location(0) vec4f {
  let d = length(in.side) * in.stroke.x;
  return in.color * clamp(min(d - (in.stroke.y - in.stroke.z), in.stroke.x - d) / in.stroke.z, 0, 1);
}`;

function parse(bytes: Uint8Array<ArrayBuffer>): [Header, Uint8Array<ArrayBuffer>] {
  const n = new DataView(bytes.buffer, bytes.byteOffset).getUint32(0, true);
  return [JSON.parse(new TextDecoder().decode(bytes.subarray(4, 4 + n))) as Header, bytes.subarray(4 + n)];
}

export class Executor {
  readonly #device: GPUDevice;
  readonly #context: GPUCanvasContext;
  readonly #pipelines: Record<Kind, GPURenderPipeline>;
  readonly #meshes = new Map<number, Mesh>();
  #views?: { buffer: GPUBuffer; bind: GPUBindGroup };
  /** Prepared but not presented. The buffers still hold what is on screen. */
  #pending: Frame[] = [];
  #shown?: { header: Header; hits: Hits };
  uploaded = 0;

  private constructor(device: GPUDevice, canvas: HTMLCanvasElement) {
    this.#device = device;
    this.#context = canvas.getContext('webgpu') as unknown as GPUCanvasContext;
    this.#context.configure({
      device, format: 'rgba8unorm', alphaMode: 'premultiplied',
      usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.COPY_SRC,
    });
    const layout = (...buffers: GPUBufferBindingLayout[]) => device.createBindGroupLayout({
      entries: buffers.map((buffer, binding) => ({ binding, visibility: GPUShaderStage.VERTEX, buffer })),
    });
    const view = layout({ type: 'uniform', hasDynamicOffset: true });
    const pipeline = (code: string, channels: number, formats: [GPUVertexFormat, number][]) => {
      const module = device.createShaderModule({ code });
      const storage = Array.from({ length: channels * 2 }, () => ({ type: 'read-only-storage' as const }));
      return device.createRenderPipeline({
        layout: device.createPipelineLayout({ bindGroupLayouts: [view, layout(...storage)] }),
        vertex: {
          module,
          buffers: [{
            arrayStride: formats.at(-1)![1] + 4,
            attributes: formats.map(([format, offset], shaderLocation) => ({ shaderLocation, offset, format })),
          }],
        },
        fragment: {
          module,
          targets: [{
            format: 'rgba8unorm',
            blend: {
              color: { srcFactor: 'one', dstFactor: 'one-minus-src-alpha' },
              alpha: { srcFactor: 'one', dstFactor: 'one-minus-src-alpha' },
            },
          }],
        },
      });
    };
    this.#pipelines = {
      fill: pipeline(FILL, 1, [['float32x2', 0], ['uint32', 8]]),
      line: pipeline(LINE, 2, [['float32x2', 0], ['sint8x4', 8], ['uint32', 12]]),
    };
  }

  static async create(canvas: HTMLCanvasElement): Promise<Executor> {
    const adapter = await navigator.gpu?.requestAdapter();
    if (!adapter) throw new Error('WebGPU is unavailable');
    const device = await adapter.requestDevice();
    device.addEventListener('uncapturederror', event => console.error(event.error.message));
    return new Executor(device, canvas);
  }

  get info() { return this.#device.adapterInfo; }

  /** Accept a frame without touching the screen, its buffers or its hits. */
  prepare(frame: Frame) { this.#pending.push(frame); }

  /** Show the newest prepared frame. Frames it overtakes still contribute their uploads. */
  present() {
    const drops: number[] = [];
    this.uploaded = 0;
    for (const { bytes, hits } of this.#pending) {
      const [header, payload] = parse(bytes);
      for (const c of header.creates) this.#create(c);
      for (const { mesh: id, channel, size } of header.resizes) {
        const mesh = this.#meshes.get(id)!;
        mesh.buffers[`shade${channel}`]!.destroy();
        mesh.buffers[`shade${channel}`] = this.#buffer(size, GPUBufferUsage.STORAGE);
        mesh.bind = this.#bind(mesh.buffers);
      }
      for (const w of header.writes) {
        this.#device.queue.writeBuffer(this.#meshes.get(w.mesh)!.buffers[w.buffer]!, w.offset, payload, w.start, w.length);
      }
      this.uploaded += payload.byteLength;
      drops.push(...header.drops);
      this.#shown?.hits.free();
      this.#shown = { header, hits };
    }
    this.#pending = [];
    this.redraw();
    for (const id of drops) {
      for (const buffer of Object.values(this.#meshes.get(id)!.buffers)) buffer.destroy();
      this.#meshes.delete(id);
    }
  }

  /**
   * Edit, prepare and present without returning to the event loop. Nobody can ask for the hits of
   * the old frame in between, so they are given up first instead of being built for nothing.
   *
   * If the edit is rejected, this presents the current state again and throws. If the frame cannot
   * be prepared, the old picture stays without hits, and the host must show another, such as one
   * from the CPU.
   */
  change(core: { gpuFrame(): Frame }, edit: () => void) {
    for (const { hits } of this.#pending) hits.free();
    this.#shown?.hits.free();
    try {
      edit();
    } finally {
      this.prepare(core.gpuFrame());
      this.present();
    }
  }

  /** Draw the presented frame again, for example after the canvas was cleared. */
  redraw() {
    const { width, height, pixelRatio, clear, draws } = this.#shown!.header;
    const canvas = this.#context.canvas;
    if (canvas.width !== width || canvas.height !== height) Object.assign(canvas, { width, height });
    const views = this.#view(draws.length);
    const data = new Float32Array(draws.length * 64);
    draws.forEach(({ toScreen: [sx, sy, tx, ty] }, i) =>
      data.set([2 * sx / width, -2 * sy / height, 2 * tx / width - 1, 1 - 2 * ty / height,
        2 * pixelRatio / width, -2 * pixelRatio / height], i * 64));
    this.#device.queue.writeBuffer(views.buffer, 0, data);
    const encoder = this.#device.createCommandEncoder();
    const [r, g, b, a] = clear.map(v => v / 255) as Header['clear'];
    const pass = encoder.beginRenderPass({
      colorAttachments: [{
        view: this.#context.getCurrentTexture().createView(),
        clearValue: { r, g, b, a }, loadOp: 'clear', storeOp: 'store',
      }],
    });
    draws.forEach(({ mesh: id, kind, pieces, clip: [x0, y0, x1, y1] }, i) => {
      const { buffers, bind } = this.#meshes.get(id)!;
      pass.setPipeline(this.#pipelines[kind]);
      pass.setScissorRect(x0, y0, x1 - x0, y1 - y0);
      pass.setBindGroup(0, views.bind, [i * 256]);
      pass.setBindGroup(1, bind);
      pass.setVertexBuffer(0, buffers.vertex!);
      pass.setIndexBuffer(buffers.index!, 'uint32');
      for (const [first, count] of pieces) pass.drawIndexed(count, 1, first);
    });
    pass.end();
    this.#device.queue.submit([encoder.finish()]);
  }

  /** Feature IDs under a point of the presented frame, topmost first. */
  hits(x: number, y: number) { return this.#shown!.hits.at(x, y); }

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
    for (const { hits } of this.#pending) hits.free();
    this.#shown?.hits.free();
    this.#device.destroy();
  }

  idle() { return this.#device.queue.onSubmittedWorkDone(); }

  #buffer(size: number, usage: number) {
    return this.#device.createBuffer({ size, usage: usage | GPUBufferUsage.COPY_DST });
  }

  #bind({ class0, shade0, class1, shade1 }: Mesh['buffers']) {
    const buffers = class1 ? [class0!, shade0!, class1, shade1!] : [class0!, shade0!];
    return this.#device.createBindGroup({
      layout: this.#pipelines[class1 ? 'line' : 'fill'].getBindGroupLayout(1),
      entries: buffers.map((buffer, binding) => ({ binding, resource: { buffer } })),
    });
  }

  #create(c: Header['creates'][number]) {
    const buffers: Mesh['buffers'] = {
      vertex: this.#buffer(c.vertex, GPUBufferUsage.VERTEX),
      index: this.#buffer(c.index, GPUBufferUsage.INDEX),
    };
    c.shades.forEach((size, i) => {
      const channel = i as 0 | 1;
      buffers[`class${channel}`] = this.#buffer(c.class, GPUBufferUsage.STORAGE);
      buffers[`shade${channel}`] = this.#buffer(size, GPUBufferUsage.STORAGE);
    });
    this.#meshes.set(c.mesh, { buffers, bind: this.#bind(buffers) });
  }

  #view(count: number) {
    const size = Math.max(count, 16) * 256;
    if (!this.#views || this.#views.buffer.size < size) {
      this.#views?.buffer.destroy();
      const buffer = this.#device.createBuffer({ size, usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST });
      this.#views = {
        buffer,
        bind: this.#device.createBindGroup({
          layout: this.#pipelines.fill.getBindGroupLayout(0),
          entries: [{ binding: 0, resource: { buffer, size: 32 } }],
        }),
      };
    }
    return this.#views;
  }
}
