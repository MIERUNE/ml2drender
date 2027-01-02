import type { Payload } from './frame.ts';

// One point per partially covered pixel. Read the surface before smoothing
// any neighbors, just like Warp::apply_boundary_aa.
const boundary = `
@group(0) @binding(0) var surface: texture_2d<f32>;
struct Edge {
  @builtin(position) position: vec4f,
  @location(0) @interpolate(flat) neighbor: vec2u,
  @location(1) @interpolate(flat) coverage: f32,
}
@vertex fn vertex(@location(0) data: vec3u) -> Edge {
  let size = textureDimensions(surface);
  let xy = vec2u(data.x % size.x, data.x / size.x);
  let neighbor = vec2u(data.y % size.x, data.y / size.x);
  let p = (vec2f(xy) + 0.5) / vec2f(size);
  return Edge(vec4f(p * vec2f(2, -2) + vec2f(-1, 1), 0, 1), neighbor, f32(data.z) / 16);
}
@fragment fn fragment(in: Edge) -> @location(0) vec4f {
  let fg = textureLoad(surface, vec2i(in.position.xy), 0);
  let bg = textureLoad(surface, in.neighbor, 0);
  let alpha = max(fg.a, bg.a) * in.coverage;
  var color = fg;
  if (fg.a > alpha) { color *= alpha / fg.a; }
  else if (fg.a < alpha && bg.a > 0) { color += bg * ((alpha - fg.a) / bg.a); }
  return floor(color * 255 + 0.5) / 255;
}`;

export class ProjectedBoundary {
  readonly #device: GPUDevice;
  #edgePipeline?: GPURenderPipeline;
  #edgeBuffer?: GPUBuffer;
  #snapshot?: GPUTexture;
  #edgeCount = 0;

  constructor(device: GPUDevice) { this.#device = device; }

  prepare(out: { boundary?: [number, number] | null }, payload: Payload) {
    this.#edgeCount = out.boundary?.[1] ?? 0;
    if (out.boundary) {
      const size = this.#edgeCount * 12;
      if (!this.#edgeBuffer || this.#edgeBuffer.size < size) {
        this.#edgeBuffer?.destroy();
        this.#edgeBuffer = this.#device.createBuffer({ size, usage: GPUBufferUsage.VERTEX | GPUBufferUsage.COPY_DST });
      }
      this.#device.queue.writeBuffer(this.#edgeBuffer, 0, payload.subarray(out.boundary[0], out.boundary[0] + size));
    } else {
      this.#snapshot?.destroy();
      this.#snapshot = undefined;
    }
  }

  smooth(encoder: GPUCommandEncoder, target: GPUTexture) {
    if (!this.#edgeCount) return;
    if (!this.#edgePipeline) {
      const module = this.#device.createShaderModule({ code: boundary });
      this.#edgePipeline = this.#device.createRenderPipeline({
        layout: 'auto', primitive: { topology: 'point-list' },
        vertex: { module, buffers: [{ arrayStride: 12, attributes: [{ shaderLocation: 0, offset: 0, format: 'uint32x3' }] }] },
        fragment: { module, targets: [{ format: 'rgba8unorm' }] },
      });
    }
    const { width, height } = target;
    if (this.#snapshot?.width !== width || this.#snapshot.height !== height) {
      this.#snapshot?.destroy();
      this.#snapshot = this.#device.createTexture({ size: [width, height], format: 'rgba8unorm',
        usage: GPUTextureUsage.COPY_DST | GPUTextureUsage.TEXTURE_BINDING });
    }
    encoder.copyTextureToTexture({ texture: target }, { texture: this.#snapshot }, [width, height]);
    const pass = encoder.beginRenderPass({ colorAttachments: [{ view: target.createView(), loadOp: 'load', storeOp: 'store' }] });
    pass.setPipeline(this.#edgePipeline);
    pass.setBindGroup(0, this.#device.createBindGroup({ layout: this.#edgePipeline.getBindGroupLayout(0),
      entries: [{ binding: 0, resource: this.#snapshot.createView() }] }));
    pass.setVertexBuffer(0, this.#edgeBuffer!);
    pass.draw(this.#edgeCount);
    pass.end();
  }
}
