// Draws the prototype's private frame format (see crates/core/src/gpu.rs) with WebGPU.
import type { Frame, Hits } from './core.ts';

interface Write { mesh: number; buffer: 'vertex' | 'index' | 'class' | 'color'; offset: number; start: number; length: number }
interface Header {
  width: number;
  height: number;
  clear: [number, number, number, number];
  creates: { mesh: number; vertex: number; index: number; class: number; color: number }[];
  /** New color buffers, whose contents follow in the writes. */
  resizes: { mesh: number; color: number }[];
  writes: Write[];
  draws: { mesh: number; count: number; clip: [number, number, number, number]; toScreen: [number, number, number, number] }[];
  drops: number[];
}
interface Mesh { vertex: GPUBuffer; index: GPUBuffer; class: GPUBuffer; color: GPUBuffer; bind: GPUBindGroup }

const SHADER = `
struct View { scale: vec2f, shift: vec2f }
@group(0) @binding(0) var<uniform> view: View;
@group(1) @binding(0) var<storage, read> classes: array<u32>;
@group(1) @binding(1) var<storage, read> colors: array<vec4f>;
struct Out { @builtin(position) position: vec4f, @location(0) @interpolate(flat) color: vec4f }
@vertex fn vertex(@location(0) p: vec2f, @location(1) slot: u32) -> Out {
  return Out(vec4f(p * view.scale + view.shift, 0, 1), colors[classes[slot]]);
}
@fragment fn fragment(in: Out) -> @location(0) vec4f { return in.color; }`;

function parse(bytes: Uint8Array<ArrayBuffer>): [Header, Uint8Array<ArrayBuffer>] {
  const n = new DataView(bytes.buffer, bytes.byteOffset).getUint32(0, true);
  return [JSON.parse(new TextDecoder().decode(bytes.subarray(4, 4 + n))) as Header, bytes.subarray(4 + n)];
}

export class Executor {
  readonly #device: GPUDevice;
  readonly #context: GPUCanvasContext;
  readonly #pipeline: GPURenderPipeline;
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
    const module = device.createShaderModule({ code: SHADER });
    const layout = (...buffers: GPUBufferBindingLayout[]) => device.createBindGroupLayout({
      entries: buffers.map((buffer, binding) => ({ binding, visibility: GPUShaderStage.VERTEX, buffer })),
    });
    this.#pipeline = device.createRenderPipeline({
      layout: device.createPipelineLayout({
        bindGroupLayouts: [
          layout({ type: 'uniform', hasDynamicOffset: true }),
          layout({ type: 'read-only-storage' }, { type: 'read-only-storage' }),
        ],
      }),
      vertex: {
        module,
        buffers: [{
          arrayStride: 12,
          attributes: [
            { shaderLocation: 0, offset: 0, format: 'float32x2' },
            { shaderLocation: 1, offset: 8, format: 'uint32' },
          ],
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
      for (const { mesh: id, color } of header.resizes) {
        const mesh = this.#meshes.get(id)!;
        mesh.color.destroy();
        mesh.color = this.#buffer(color, GPUBufferUsage.STORAGE);
        mesh.bind = this.#bind(mesh.class, mesh.color);
      }
      for (const w of header.writes) {
        this.#device.queue.writeBuffer(this.#meshes.get(w.mesh)![w.buffer], w.offset, payload, w.start, w.length);
      }
      this.uploaded += payload.byteLength;
      drops.push(...header.drops);
      this.#shown?.hits.free();
      this.#shown = { header, hits };
    }
    this.#pending = [];
    this.redraw();
    for (const id of drops) {
      const mesh = this.#meshes.get(id)!;
      for (const buffer of [mesh.vertex, mesh.index, mesh.class, mesh.color]) buffer.destroy();
      this.#meshes.delete(id);
    }
  }

  /** Draw the presented frame again, for example after the canvas was cleared. */
  redraw() {
    const { width, height, clear, draws } = this.#shown!.header;
    const canvas = this.#context.canvas;
    if (canvas.width !== width || canvas.height !== height) Object.assign(canvas, { width, height });
    const views = this.#view(draws.length);
    const data = new Float32Array(draws.length * 64);
    draws.forEach(({ toScreen: [sx, sy, tx, ty] }, i) =>
      data.set([2 * sx / width, -2 * sy / height, 2 * tx / width - 1, 1 - 2 * ty / height], i * 64));
    this.#device.queue.writeBuffer(views.buffer, 0, data);
    const encoder = this.#device.createCommandEncoder();
    const [r, g, b, a] = clear.map(v => v / 255) as Header['clear'];
    const pass = encoder.beginRenderPass({
      colorAttachments: [{
        view: this.#context.getCurrentTexture().createView(),
        clearValue: { r, g, b, a }, loadOp: 'clear', storeOp: 'store',
      }],
    });
    pass.setPipeline(this.#pipeline);
    draws.forEach(({ mesh: id, count, clip: [x0, y0, x1, y1] }, i) => {
      const mesh = this.#meshes.get(id)!;
      pass.setScissorRect(x0, y0, x1 - x0, y1 - y0);
      pass.setBindGroup(0, views.bind, [i * 256]);
      pass.setBindGroup(1, mesh.bind);
      pass.setVertexBuffer(0, mesh.vertex);
      pass.setIndexBuffer(mesh.index, 'uint32');
      pass.drawIndexed(count);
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

  idle() { return this.#device.queue.onSubmittedWorkDone(); }

  #buffer(size: number, usage: number) {
    return this.#device.createBuffer({ size, usage: usage | GPUBufferUsage.COPY_DST });
  }

  #bind(...buffers: GPUBuffer[]) {
    return this.#device.createBindGroup({
      layout: this.#pipeline.getBindGroupLayout(1),
      entries: buffers.map((buffer, binding) => ({ binding, resource: { buffer } })),
    });
  }

  #create(c: Header['creates'][number]) {
    const classes = this.#buffer(c.class, GPUBufferUsage.STORAGE);
    const color = this.#buffer(c.color, GPUBufferUsage.STORAGE);
    this.#meshes.set(c.mesh, {
      vertex: this.#buffer(c.vertex, GPUBufferUsage.VERTEX),
      index: this.#buffer(c.index, GPUBufferUsage.INDEX),
      class: classes, color, bind: this.#bind(classes, color),
    });
  }

  #view(count: number) {
    const size = Math.max(count, 16) * 256;
    if (!this.#views || this.#views.buffer.size < size) {
      this.#views?.buffer.destroy();
      const buffer = this.#device.createBuffer({ size, usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST });
      this.#views = {
        buffer,
        bind: this.#device.createBindGroup({
          layout: this.#pipeline.getBindGroupLayout(0),
          entries: [{ binding: 0, resource: { buffer, size: 16 } }],
        }),
      };
    }
    return this.#views;
  }
}
