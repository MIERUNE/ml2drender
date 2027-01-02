/// <reference path="./webgpu.d.ts" />
import { PassState } from './pass-state.ts';
import { sameInputs } from './frame-inputs.ts';
import { ProjectedBoundary } from './output.ts';
// Draws the prototype's private frame format (see crates/core/src/gpu.rs) with WebGPU.
import { Mips } from './mips.ts';
import { SceneMSAA } from './msaa.ts';
import { Composites } from './composite.ts';
import { GroundEffects } from './ground-effects.ts';
import { GroundMaps, MOST, regions, type Region } from './ground-maps.ts';
import * as pictures from './pictures.ts';
import * as repeats from './repeats.ts';
import {
  type PreparedFrame, type FrameHits, type SheetBuffer, type Header, type Cover, type Kind,
  type Flat, type Picture, type Textured, TEXTURED, type Image, type Ownership, type TileMask, SPAN_OFFSET, type Density,
  type Mesh, type Payload, parse,
} from './frame.ts';
import {
  PLACE, VIEW, COLOR_VIEW, FILL, edges, EDGES, OUTLINE, LINE, fillShader, lineShader, outlineShader, COVER, GLOBE_COVER, GLOBE, AIR, SKY, BACKGROUND,
} from './map-shaders.ts';
import {
  PLANE, BUILDING, PATTERNED_BUILDING, GLOBE_BUILDING, PATTERNED_GLOBE_BUILDING, DRAPE,
  GLOBE_TERRAIN,
} from './terrain-shaders.ts';
import {
  circle, CIRCLE, SHAPE, point, POINT, label, LABEL,
} from './symbol-shaders.ts';

/** The color of a ground that the host has set. */
const GROUND = [202 / 255, 219 / 255, 184 / 255, 1];
const opaque = ({ base }: Header['draws'][number]) => !base || base[3]! >= 1;

/** The position, the extrusion, the distance along the line, how much longer an offset makes it, and the slot. */
const STRIP: [GPUVertexFormat, number][] = [['float32x2', 0], ['sint8x4', 8], ['float32', 12], ['float32', 16], ['uint32', 20]];
/** With the progress and the row of the gradient. */
const GRADED: [GPUVertexFormat, number][] = [...STRIP.slice(0, 4), ['float32', 20], ['uint32', 24], ['uint32', 28]];

const FULL_VIEW = { x: 0, y: 0, scale: 1 };
const QUAD = [0, 1, 2, 0, 2, 3];
const SQUARES = 96;
/** The same of a kernel on a globe. */
const KERNEL = 54;
function putClip(data: Float32Array, at: number, sx: number, sy: number, tx: number, ty: number, width: number, height: number) {
  data[at] = 2 * sx / width;
  data[at + 1] = -2 * sy / height;
  data[at + 2] = 2 * tx / width - 1;
  data[at + 3] = 1 - 2 * ty / height;
}
const cellCorners = (globe: number[]) => globe[24]! * (globe[24]! + (globe[25]! & 1) + (globe[25]! >> 1 & 1)) * 6;

const SHEET = GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_SRC;

export class Executor {
  readonly #device: GPUDevice;
  readonly #context: GPUCanvasContext;
  readonly #pipelines: Record<Kind, GPURenderPipeline>;
  readonly #batchPipeline: (kind: Kind) => GPURenderPipeline;
  readonly #heatSpans: GPURenderPipeline;
  readonly #meshes = new Map<number, Mesh>();
  #stencil?: GPUTexture;
  #stencilView?: GPUTextureView;
  #depth?: GPUTexture;
  #depthView?: GPUTextureView;
  /** The distance of the ground without buildings, for circles that it may hide. */
  #distances?: GPUTexture;
  readonly #liftedPipelines: Partial<Record<string, GPURenderPipeline>> = {};
  readonly #liftedPipeline: (samples: 1 | 4, bent: boolean, hides: boolean) => GPURenderPipeline;
  /** The distance of the far sides of buildings, for the marks that they hide. */
  #farSides?: GPUTexture;
  readonly #farSidesLayout: GPUBindGroupLayout;
  readonly #facesLayout: GPUBindGroupLayout;
  readonly #patternsLayout: GPUBindGroupLayout;
  readonly #patternedPipeline: (samples: 1 | 4, globe: boolean) => GPURenderPipeline;
  readonly #patterned: Record<string, GPURenderPipeline> = {};
  readonly #farSidesPipeline: (globe: boolean) => GPURenderPipeline;
  readonly #farSidesPipelines: GPURenderPipeline[] = [];
  readonly #hidingPipeline: (kind: 'label' | 'point' | 'circle') => GPURenderPipeline;
  readonly #hidingPipelines: Partial<Record<Kind, GPURenderPipeline>> = {};
  /** Header.bent. */
  #bent?: GPUBuffer;
  readonly #bentPipeline: (samples: 1 | 4, mode: 'depth' | 'opaque' | 'shade', far: boolean) => GPURenderPipeline;
  #samples: 1 | 4 = 1;
  #msaa?: SceneMSAA;
  readonly #terrainPipeline: (samples: 1 | 4, mode: 'depth' | 'opaque' | 'shade', draped: boolean) => GPURenderPipeline;

  /** Change coverage sampling for terrain and buildings on the next draw. */
  setSceneSamples(samples: 1 | 4) {
    if (samples !== 1 && samples !== 4) throw new RangeError('Scene samples must be 1 or 4');
    this.#samples = samples;
  }

  #ground?: GroundMaps;
  /** Number of times this executor repainted its flat map texture. */
  groundPasses = 0;
  #effects?: GroundEffects;
  get effectPasses() { return this.#effects?.passes ?? 0; }
  get effectRestores() { return this.#effects?.cachedPasses ?? 0; }
  readonly #noDarkness: GPUTextureView;
  readonly #composites: Composites;
  #groundLighting = 0;

  /** Apply slope lighting to the composed ground on the next draw. */
  setGroundLighting(mix: number) {
    if (!(mix >= 0 && mix <= 1)) throw new RangeError('Ground lighting must be between 0 and 1');
    this.#groundLighting = mix;
  }
  readonly #buildingPipelines: (samples: 1 | 4, globe: boolean) => GPURenderPipeline[];
  readonly #building: Partial<Record<string, GPURenderPipeline[]>> = {};
  readonly #fogPipeline: (samples: 1 | 4) => GPURenderPipeline;
  readonly #fogPipelines: Partial<Record<1 | 4, GPURenderPipeline>> = {};
  readonly #noCover: GPUTextureView;
  readonly #zeroClass: GPUBuffer;
  readonly #nearestSampler: GPUSampler;
  readonly #linearSampler: GPUSampler;
  #images = new Map<number, Image>();
  #mips?: Mips;
  /** The sums of the kernels of each heatmap of the frame. */
  #densities: Density[] = [];
  /** Number of density passes actually encoded, across all heatmap layers. */
  densityPasses = 0;
  #coverPipeline?: GPURenderPipeline;
  #globeCoverPipeline?: GPURenderPipeline;
  /** Of pictures on a globe, which need no vertices. */
  readonly #globePictures: Partial<Record<Kind, GPURenderPipeline>>;
  /** By size and tiles. */
  readonly #boundary: ProjectedBoundary;
  #projectedCovers = new Map<number, Ownership>();
  #covers: TileMask[] = [];
  #coverData = new Float32Array(0);
  #views?: { buffer: GPUBuffer; bind: GPUBindGroup };
  #viewData = new Float32Array(16 * 64);
  #viewWords = new Uint32Array(this.#viewData.buffer);
  #bentData = new Float32Array(0);
  readonly #offset = new Uint32Array(1);
  /** Prepared but not presented. The buffers still hold what is on screen. */
  #pending: PreparedFrame[] = [];
  #shown?: { header: Header; hits?: FrameHits };
  uploaded = 0;

  private constructor(device: GPUDevice, canvas: HTMLCanvasElement | OffscreenCanvas) {
    this.#device = device;
    this.#boundary = new ProjectedBoundary(device);
    this.#composites = new Composites(device, 'rgba8unorm');
    const context = canvas.getContext('webgpu');
    if (!context || !('configure' in context)) throw new Error('WebGPU canvas is unavailable');
    this.#context = context;
    this.#context.configure({
      device, format: 'rgba8unorm', alphaMode: 'premultiplied',
      usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.COPY_SRC,
    });
    const layout = (...buffers: GPUBufferBindingLayout[]) => device.createBindGroupLayout({
      entries: buffers.map((buffer, binding) => ({ binding, visibility: GPUShaderStage.VERTEX | GPUShaderStage.FRAGMENT, buffer })),
    });
    const both = GPUShaderStage.VERTEX | GPUShaderStage.FRAGMENT;
    const view = device.createBindGroupLayout({ entries: [
      { binding: 0, visibility: both, buffer: { type: 'uniform', hasDynamicOffset: true } },
      { binding: 1, visibility: GPUShaderStage.FRAGMENT, texture: { sampleType: 'uint' } },
    ] });
    const faces = this.#facesLayout = device.createBindGroupLayout({ entries: [
      { binding: 0, visibility: GPUShaderStage.VERTEX, buffer: { type: 'read-only-storage' } }] });
    const farSides = this.#farSidesLayout = device.createBindGroupLayout({ entries: [
      { binding: 0, visibility: GPUShaderStage.VERTEX, texture: { sampleType: 'depth' } }] });
    this.#noCover = this.#coverTexture(1, 1).createView();
    this.#zeroClass = this.#buffer(4, GPUBufferUsage.STORAGE);
    this.#nearestSampler = device.createSampler({ minFilter: 'nearest', magFilter: 'nearest', addressModeU: 'clamp-to-edge', addressModeV: 'clamp-to-edge' });
    this.#linearSampler = device.createSampler({ minFilter: 'linear', magFilter: 'linear', addressModeU: 'clamp-to-edge', addressModeV: 'clamp-to-edge' });
    this.#noDarkness = device.createTexture({ size: [1, 1], format: 'r8unorm', usage: GPUTextureUsage.TEXTURE_BINDING }).createView();
    const patterns = this.#patternsLayout = device.createBindGroupLayout({ entries: [
      { binding: 0, visibility: GPUShaderStage.VERTEX, buffer: { type: 'read-only-storage' } },
      { binding: 1, visibility: GPUShaderStage.FRAGMENT, buffer: { type: 'read-only-storage' } },
    ] });
    const shadowLayout = device.createBindGroupLayout({ entries: [
      { binding: 0, visibility: GPUShaderStage.FRAGMENT, texture: {} },
    ] });
    const pipeline = (code: string, storages: number, formats: [GPUVertexFormat, number][], stencil: GPUStencilFaceState,
      { source = 'one', over = 'one-minus-src-alpha', mode = 'shade', count = 1, textured = false, sheet = 0, stencilMask = 0xff, distances, bent = false, entryPoint, hides = false, above = false }: { source?: GPUBlendFactor; over?: GPUBlendFactor; mode?: 'shade' | 'depth' | 'opaque'; count?: number; textured?: boolean; sheet?: number; stencilMask?: number; distances?: 1 | 4; bent?: boolean; hides?: boolean; above?: boolean; entryPoint?: string } = {}) => {
      const module = device.createShaderModule({ code });
      const readOnly = { type: 'read-only-storage' as const };
      const storage = Array.from({ length: storages }, () => readOnly);
      const groups = [view];
      if (textured) groups.push(device.createBindGroupLayout({ entries: [
        { binding: 0, visibility: GPUShaderStage.FRAGMENT, buffer: readOnly },
        { binding: 1, visibility: GPUShaderStage.FRAGMENT, texture: {} },
        { binding: 2, visibility: GPUShaderStage.FRAGMENT, texture: {} },
        { binding: 3, visibility: GPUShaderStage.FRAGMENT, sampler: {} },
        { binding: 4, visibility: GPUShaderStage.FRAGMENT, sampler: {} },
      ] }));
      if (storages) groups.push(layout(...storage));
      if (sheet) groups.push(layout(...Array.from({ length: sheet }, () => readOnly)));
      const flatBuilding = code === BUILDING || code === PATTERNED_BUILDING;
      const separateDepth = flatBuilding || code === PLANE;
      const depthOnly = separateDepth && mode === 'depth';
      if (flatBuilding) groups.push(faces);
      if (flatBuilding && !depthOnly) groups.push(shadowLayout);
      if (code === PATTERNED_BUILDING || code === PATTERNED_GLOBE_BUILDING) groups.push(patterns);
      if (distances) groups.push(device.createBindGroupLayout({ entries: [
        ...[0, 1].map(binding => ({ binding, visibility: GPUShaderStage.VERTEX, buffer: readOnly })),
        { binding: 2, visibility: GPUShaderStage.VERTEX, texture: { sampleType: 'depth', multisampled: distances === 4 } },
        ...(bent ? [{ binding: 3, visibility: GPUShaderStage.VERTEX, buffer: { type: 'uniform' as const } }] : []),
      ] }));
      if (hides) groups.push(farSides);
      if (code === DRAPE || code === GLOBE_TERRAIN) groups.push(device.createBindGroupLayout({ entries: [
        ...Array.from({ length: MOST }, (_, binding) => ({ binding, visibility: GPUShaderStage.FRAGMENT, texture: {} })),
        { binding: MOST, visibility: GPUShaderStage.FRAGMENT, sampler: {} },
        ...Array.from({ length: MOST }, (_, i) => ({ binding: MOST + 1 + i, visibility: GPUShaderStage.FRAGMENT, texture: {} })),
      ] }));
      if (code === GLOBE_TERRAIN) groups.push(layout({ type: 'uniform' }));
      return device.createRenderPipeline({
        layout: device.createPipelineLayout({ bindGroupLayouts: groups }),
        vertex: {
          module, entryPoint: separateDepth ? depthOnly ? 'depthVs' : 'vs' : entryPoint,
          buffers: formats.length ? [{
            arrayStride: formats[0]![0] === 'uint32x2' ? 8 : formats.at(-1)![1] + (textured ? 12 : formats.at(-1)![0] === 'float32x2' ? 8 : 4),
            stepMode: formats[0]![0] === 'uint32x2' || code === CIRCLE || code === SHAPE || code === POINT || distances || hides ? 'instance' : 'vertex',
            attributes: formats.map(([format, offset], shaderLocation) => ({ shaderLocation, offset, format })),
          }] : [],
        },
        multisample: { count },
        // What is drawn above the surfaces that are there.
        depthStencil: above ? {
          format: 'depth24plus-stencil8', depthWriteEnabled: false, depthCompare: 'always',
          stencilReadMask: stencilMask, stencilWriteMask: 0, stencilFront: stencil, stencilBack: stencil,
        } : flatBuilding || code === GLOBE_BUILDING || code === PATTERNED_GLOBE_BUILDING || code === PLANE || code === DRAPE || code === GLOBE_TERRAIN ? {
          format: 'depth24plus-stencil8', depthWriteEnabled: mode !== 'shade',
          depthCompare: mode === 'opaque' ? 'less' : mode === 'depth' ? 'less-equal' : 'equal',
          stencilReadMask: stencilMask, stencilWriteMask: stencilMask, stencilFront: stencil, stencilBack: stencil,
        } : { format: 'stencil8', stencilFront: stencil, stencilBack: stencil },
        fragment: {
          module, entryPoint: separateDepth ? depthOnly ? 'depthFs' : 'fs' : undefined,
          targets: [{
            format: 'rgba8unorm',
            ...(mode === 'depth' ? { writeMask: 0 } : {}),
            blend: {
              color: { srcFactor: source, dstFactor: over },
              alpha: { srcFactor: source, dstFactor: over === 'one-minus-src' ? 'one-minus-src-alpha' : over },
            },
          }],
        },
      });
    };
    // First find the nearest surface, then blend it once even for coincident
    // triangles. Terrain uses stencil bit 0 and each layer of extrusions a number in the others, so both
    // share one merged 3D render pass without clearing stencil between them.
    const formats: [GPUVertexFormat, number][] = [['float32x3', 0], ['uint32', 12]];
    const onGlobe: typeof formats = [['float32x3', 0], ['unorm8x4', 12], ['snorm8x4', 16], ['unorm8x4', 20]];
    const terrain = new Map<string, GPURenderPipeline>();
    this.#terrainPipeline = (samples, mode, draped) => {
      const key = [samples, mode, draped].join('/');
      let result = terrain.get(key);
      if (!result) {
        result = pipeline(draped ? DRAPE : PLANE, 0, formats,
          mode === 'shade' ? { compare: 'not-equal', passOp: 'replace' } : {},
          { mode, count: samples, stencilMask: mode === 'shade' ? 0x01 : 0 });
        terrain.set(key, result);
      }
      return result;
    };
    const points: [GPUVertexFormat, number][] = [['float32x2', 0], ['uint32', 8]];
    const circles: typeof points = [['float32x4', 0], ['unorm8x4', 16], ['unorm8x4', 20], ['float32', 24], ['float32', 28]];
    this.#liftedPipeline = (samples, bent, hides) => this.#liftedPipelines[`${samples}/${bent}/${hides}`] ??= pipeline(
      point(samples === 4 ? 'texture_depth_multisampled_2d' : 'texture_depth_2d', bent, hides), 6,
      points, {}, { distances: samples, bent, hides });
    this.#hidingPipeline = kind => this.#hidingPipelines[kind] ??= kind === 'label' ? pipeline(label(true), 2, [['uint32x2', 0]], {}, { sheet: 2, hides: true })
      : kind === 'point' ? pipeline(point('', false, true), 6, points, {}, { hides: true }) : pipeline(circle(true), 0, circles, {}, { hides: true });
    this.#farSidesPipeline = globe => this.#farSidesPipelines[+globe] ??= (() => {
      const module = device.createShaderModule({ code: globe ? GLOBE_BUILDING : BUILDING });
      const attributes = onGlobe.map(([format, offset], shaderLocation) => ({ format, offset, shaderLocation }));
      return device.createRenderPipeline({
        layout: device.createPipelineLayout({ bindGroupLayouts: globe ? [view] : [view, faces] }),
        vertex: { module, entryPoint: globe ? 'vs' : 'depthVs', buffers: globe ? [{ arrayStride: 24, attributes }] : [] },
        // Only what faces away from the camera.
        primitive: { frontFace: 'cw', cullMode: 'front' },
        depthStencil: { format: 'depth32float', depthWriteEnabled: true, depthCompare: 'less' },
        // Globe fragments clip at the horizon. Flat depth needs no shading or shadow texture.
        ...(globe ? { fragment: { module, targets: [] } } : {}),
      });
    })();
    this.#bentPipeline = (count, mode, far) => {
      const key = ['bent', count, mode, far].join('/');
      let result = terrain.get(key);
      if (!result) {
        result = pipeline(GLOBE_TERRAIN, 0, formats, mode === 'shade' ? { compare: 'not-equal', passOp: 'replace' } : {},
          { mode, count, stencilMask: mode === 'shade' ? 0x01 : 0, entryPoint: far ? 'distant' : 'nearby' });
        terrain.set(key, result);
      }
      return result;
    };
    this.#buildingPipelines = (count, globe) => {
      const code = globe ? GLOBE_BUILDING : BUILDING;
      const vertex = globe ? onGlobe : [];
      return [pipeline(code, 0, vertex, {}, { mode: 'depth', count, stencilMask: 0 }),
        pipeline(code, 0, vertex, { compare: 'not-equal', passOp: 'replace' }, { count, stencilMask: 0xfe })];
    };
    this.#patternedPipeline = (count, globe) => this.#patterned[`${count}/${globe}`] ??=
      pipeline(globe ? PATTERNED_GLOBE_BUILDING : PATTERNED_BUILDING, 0, globe ? onGlobe : [], { compare: 'not-equal', passOp: 'replace' }, { count, stencilMask: 0xfe });
    const textured = (code: string, corners = true) =>
      pipeline(code, 0, corners ? [['float32x2', 0], ['float32x3', 8]] : [], {}, { textured: true });
    const heat = (code: string, layouts: GPUBindGroupLayout[], arrayStride: number, attributes: GPUVertexAttribute[]) => {
      const module = device.createShaderModule({ code });
      const add: GPUBlendComponent = { srcFactor: 'one', dstFactor: 'one' };
      return device.createRenderPipeline({
        layout: device.createPipelineLayout({ bindGroupLayouts: [view, ...layouts] }),
        vertex: { module, buffers: [{ arrayStride, stepMode: 'instance', attributes }] },
        fragment: { module, targets: [{ format: 'r16float', blend: { color: add, alpha: add } }] },
      });
    };
    this.#heatSpans = heat(pictures.heatSpans(PLACE), [], 32, [
      { shaderLocation: 0, offset: 0, format: 'float32x4' }, { shaderLocation: 1, offset: 16, format: 'float32x4' }]);
    const fog = textured(pictures.fog(PLACE), false);
    // Where no building is.
    this.#fogPipeline = count => this.#fogPipelines[count] ??=
      pipeline(pictures.fog(PLACE), 0, [], { compare: 'equal' }, { textured: true, count, stencilMask: 0xfe, above: true });
    this.#globePictures = {
      raster: textured(pictures.raster(PLACE, true), false),
      hillshade: textured(pictures.hillshade(PLACE, true), false),
      relief: textured(pictures.relief(PLACE, true), false),
      fog,
    };
    // Avoid compiling extra pipelines for sessions that only use tiles.
    const batches: Partial<Record<Kind, GPURenderPipeline>> = {};
    this.#batchPipeline = kind => {
      switch (kind) {
        case 'fill': return batches.fill ??= pipeline(fillShader(true), 2, [['sint32x2', 0], ['uint32', 8]], { passOp: 'replace' });
        case 'outline': return batches.outline ??= pipeline(outlineShader(true), 3, [], { compare: 'not-equal' });
        case 'line': return batches.line ??= pipeline(lineShader(true), 4, [['sint32x2', 0], ['sint8x4', 8], ['uint32', 12]], {});
        default: throw new Error(`Invalid projected batch draw ${kind}`);
      }
    };
    this.#pipelines = {
      // Where a transition folds the ground, it shows once.
      globe: pipeline(GLOBE, 0, [], { compare: 'not-equal', passOp: 'replace' }),
      air: pipeline(AIR, 0, [], {}, { over: 'one-minus-src' }),
      // Below what is there.
      sky: pipeline(SKY, 0, [], {}, { source: 'one-minus-dst-alpha', over: 'one' }),
      raster: textured(pictures.raster(PLACE)),
      hillshade: textured(pictures.hillshade(PLACE)),
      relief: textured(pictures.relief(PLACE)),
      fog,
      heatmap: textured(pictures.heatmap(PLACE), false),
      kernel: heat(pictures.kernel(VIEW), [layout({ type: 'read-only-storage' }, { type: 'read-only-storage' })], 12, [
        { shaderLocation: 0, offset: 0, format: 'float32x2' }, { shaderLocation: 1, offset: 8, format: 'uint32' }]),
      background: pipeline(BACKGROUND, 0, [], {}),
      circle: pipeline(CIRCLE, 0, circles, {}),
      quad: pipeline(SHAPE, 0, [['float32x4', 0], ['float32x4', 16], ['unorm8x4', 32]], {}),
      point: pipeline(POINT, 6, points, {}),
      fill: pipeline(FILL, 2, [['float32x2', 0], ['uint32', 8]], { passOp: 'replace' }),
      outline: pipeline(OUTLINE, 3, [], { compare: 'not-equal' }),
      line: pipeline(LINE, 4, [['float32x2', 0], ['sint8x4', 8], ['uint32', 12]], {}),
      dash: pipeline(repeats.strip(COLOR_VIEW, 'dash'), 6, STRIP, {}, { sheet: 1 }),
      linePattern: pipeline(repeats.strip(VIEW, 'linePattern'), 6, STRIP, {}, { sheet: 1 }),
      gradient: pipeline(repeats.strip(VIEW, 'gradient'), 6, GRADED, {}, { sheet: 1 }),
      projectedFillPattern: pipeline(repeats.fillPattern(COLOR_VIEW, true), 4,
        [['float32x2', 0], ['uint32', 8], ['float32x2', 12]], {}, { sheet: 1 }),
      projectedOutlinePattern: pipeline(repeats.outlinePattern(edges(5), true), 5, [], {}, { sheet: 1 }),
      fillPattern: pipeline(repeats.fillPattern(COLOR_VIEW), 4, [['float32x2', 0], ['uint32', 8]], {}, { sheet: 1 }),
      outlinePattern: pipeline(repeats.outlinePattern(EDGES), 5, [], {}, { sheet: 1 }),
      sheets: pipeline(repeats.sheets(PLACE), 0, [], {}, { sheet: 1 }),
      world: pipeline(repeats.world(PLACE), 0, [], {}),
      label: pipeline(LABEL, 2, [['uint32x2', 0]], {}, { sheet: 2 }),
    };
  }

  /** `onError` receives errors that WebGPU reports after a call has returned. By default they are logged. */
  static async create(canvas: HTMLCanvasElement | OffscreenCanvas, onError = (error: GPUError) => console.error(error.message)): Promise<Executor> {
    const adapter = await navigator.gpu?.requestAdapter();
    if (!adapter) throw new Error('WebGPU is unavailable');
    // The buildings of a tile are one storage buffer. Allow it to be as large as any other buffer.
    const { maxStorageBufferBindingSize } = adapter.limits;
    const device = await adapter.requestDevice({ requiredLimits: { maxStorageBufferBindingSize: Math.min(maxStorageBufferBindingSize, 256 << 20) } });
    device.addEventListener('uncapturederror', event => onError(event.error));
    try {
      return new Executor(device, canvas);
    } catch (error) {
      device.destroy();
      throw error;
    }
  }

  /** Whether pictures leave the canvas. Some systems run every command without an error and hand over an empty one. */
  reaches(canvas: OffscreenCanvas): boolean {
    const encoder = this.#device.createCommandEncoder();
    encoder.beginRenderPass({ colorAttachments: [{
      view: this.#context.getCurrentTexture().createView(), clearValue: [1, 0, 1, 1], loadOp: 'clear', storeOp: 'store',
    }] }).end();
    this.#device.queue.submit([encoder.finish()]);
    const bitmap = canvas.transferToImageBitmap();
    const read = new OffscreenCanvas(1, 1).getContext('2d')!;
    read.drawImage(bitmap, 0, 0);
    bitmap.close();
    const [r, g, b, a] = read.getImageData(0, 0, 1, 1).data;
    return r! > 200 && g! < 50 && b! > 200 && a === 255;
  }

  /** Layers that the presented frame leaves out, and why. */
  get skipped() { return this.#shown!.header.skipped; }
  /** Whether another frame should follow, because something is still changing with time. */
  get pending() { return this.#shown!.header.pending; }

  /** Glyphs and icons in the presented frame, counting each pass. */
  get quads() { return this.#shown!.header.draws.reduce((n, d) => d.label ? n + d.pieces[0]![1] : n, 0); }

  /** The greatest width and height of a picture. */
  get maxSize() { return this.#device.limits.maxTextureDimension2D; }
  get lost() { return this.#device.lost; }
  get info() { return this.#device.adapterInfo; }

  /** Accept a frame without touching the screen, its buffers or its hits. */
  prepare(frame: PreparedFrame) { this.#pending.push(frame); }

  /** Show the newest prepared frame. Frames it overtakes still contribute their uploads. */
  present() {
    this.uploaded = 0;
    this.#drain();
    this.redraw();
  }

  /** Present immediately while the source owns the upload buffers. Drain all
   * earlier writes before borrowing, since freeing hits may call back into Wasm. */
  presentFrom(source: {
    uploadGpuFrame(upload: (header: Header, payload: Payload) => void): { header: Header; hits: FrameHits };
  }) {
    this.uploaded = 0;
    this.#drain();
    const frame = source.uploadGpuFrame((header, payload) => this.#upload(header, payload));
    this.#shown?.hits?.free();
    this.#shown = frame;
    this.redraw();
  }

  #drain() {
    const pending = this.#pending;
    this.#pending = [];
    let i = 0;
    try {
      for (; i < pending.length; ++i) {
        const { bytes, hits } = pending[i]!;
        const [header, payload] = parse(bytes);
        this.#upload(header, payload);
        this.#shown?.hits?.free();
        this.#shown = { header, hits };
      }
    } finally {
      for (; i < pending.length; ++i) pending[i]!.hits?.free();
    }
  }

  #upload(header: Header, payload: Payload) {
    // A skipped frame can contain the only write to a road's paint buffer.
    // Keep invalidation until the texture has actually been repainted.
    const cache = this.#ground;
    if (cache && (header.writes.some(w => cache.meshes.has(w.mesh))
        || header.resizes.some(r => cache.meshes.has(r.mesh)))) cache.draws = undefined;
    for (const d of this.#densities) {
      if (header.writes.some(w => d.kernels.has(w.mesh) || (w.mesh === d.spanMesh && w.offset + w.length > SPAN_OFFSET))
          || header.resizes.some(r => d.kernels.has(r.mesh))) d.inputs = undefined;
    }
    // Drops name resources of earlier frames only. Retire them before
    // allocating replacements, including when presenting several frames at once.
    for (const id of header.drops) {
      for (const buffer of Object.values(this.#meshes.get(id)!.buffers)) buffer.destroy();
      this.#meshes.delete(id);
    }
    for (const id of header.unusedImages) {
      this.#images.get(id)!.texture.destroy();
      this.#images.delete(id);
    }
    for (const c of header.creates) this.#create(c);
    for (const { mesh, sheet } of header.grows) this.#grow(this.#meshes.get(mesh)!, sheet);
    for (const { mesh: id, channel, size, classMode, classSize, packed } of header.resizes) {
      const mesh = this.#meshes.get(id)!;
      if (size !== undefined) {
        if (packed !== undefined) mesh.packed![channel] = packed;
        mesh.buffers[`shade${channel}`]!.destroy();
        mesh.buffers[`shade${channel}`] = this.#buffer(size, GPUBufferUsage.STORAGE);
        mesh.binds = {};
      }
      if (classMode !== undefined) {
        mesh.modes![channel] = classMode;
        mesh.buffers[`class${channel}`]?.destroy();
        if (classMode === 0) {
          mesh.buffers[`class${channel}`] = this.#buffer(classSize!, GPUBufferUsage.STORAGE);
        } else {
          delete mesh.buffers[`class${channel}`];
        }
        mesh.binds = {};
      }
    }
    // Each scattered write owns a different vertex buffer for this frame.
    // Submit before the next queued frame can overwrite or drop any of them.
    let scatter: GPUCommandEncoder | undefined;
    const sources: GPUBuffer[] = [];
    for (const w of header.writes) {
      const buffer = this.#meshes.get(w.mesh)!.buffers[w.buffer]!;
      if (w.scatterEnd !== undefined) {
        this.#effects?.invalidate(w.mesh, w.offset, w.scatterEnd - w.offset);
        scatter ??= this.#device.createCommandEncoder();
        const source = this.#buffer(w.length, GPUBufferUsage.STORAGE);
        sources.push(source);
        this.#device.queue.writeBuffer(source, 0, payload.subarray(w.start, w.start + w.length));
        this.#scatter(scatter, source, buffer);
      } else {
        this.#effects?.invalidate(w.mesh, w.offset, w.length);
        this.#device.queue.writeBuffer(buffer, w.offset, payload.subarray(w.start, w.start + w.length));
      }
    }
    if (scatter) {
      this.#device.queue.submit([scatter.finish()]);
      for (const source of sources) source.destroy();
    }
    let shrinking: GPUCommandEncoder | undefined;
    for (const { image, start, width, height, mips } of header.images) {
      const texture = this.#device.createTexture({ size: [width, height], format: 'rgba8unorm',
        mipLevelCount: mips ? Mips.levels(width, height) : 1,
        usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST | (mips ? GPUTextureUsage.RENDER_ATTACHMENT : 0) });
      this.#device.queue.writeTexture({ texture }, payload.subarray(start, start + width * height * 4),
        { bytesPerRow: width * 4 }, [width, height]);
      if (mips) (this.#mips ??= new Mips(this.#device)).fill(shrinking ??= this.#device.createCommandEncoder(), texture);
      this.#images.set(image, { texture, view: texture.createView() });
    }
    if (shrinking) this.#device.queue.submit([shrinking.finish()]);
    // A payload offset can be reused for a different camera. Refresh these
    // textures on every new frame, keeping them for redraws of this frame.
    for (const [i, { texture }] of this.#projectedCovers) {
      const cover = header.covers[i];
      if (!cover || Array.isArray(cover) || texture.width !== header.width || texture.height !== header.height
        || texture.format !== (cover.uv ? 'rg32uint' : 'r16uint')) {
        texture.destroy();
        this.#projectedCovers.delete(i);
      }
    }
    header.covers.forEach((cover, i) => {
      if (Array.isArray(cover)) return;
      const { width, height } = header;
      let texture = this.#projectedCovers.get(i)?.texture;
      if (!texture) {
        texture = this.#device.createTexture({
          size: [width, height], format: cover.uv ? 'rg32uint' : 'r16uint',
          usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST,
        });
        this.#projectedCovers.set(i, { texture, view: texture.createView() });
      }
      if (cache) cache.draws = undefined;
      const bytesPerRow = cover.uv ? width * 8 : Math.ceil(width / 2) * 4;
      this.#device.queue.writeTexture({ texture }, payload.subarray(cover.pixels, cover.pixels + bytesPerRow * height),
        { bytesPerRow }, [width, height]);
    });
    this.#boundary.prepare(header, payload);
    this.uploaded += payload.byteLength;
  }

  /**
   * Edit, prepare and present without returning to the event loop. Nobody can ask for the hits of
   * the old frame in between, so they are given up first instead of being built for nothing.
   *
   * If the edit is rejected, this presents the current state again and throws. If the frame cannot
   * be prepared, the old picture stays without hits, and the host must show another, such as one
   * from the CPU.
   */
  change(core: { gpuFrame(): PreparedFrame }, edit: () => void) {
    this.uploaded = 0;
    // Skipped frames can contain writes needed by the next frame.
    this.#drain();
    // Keep the released handle until a new frame succeeds. Its at() reports
    // a failed presentation, while a frame without queries simply returns [].
    this.#shown?.hits?.free();
    const draw = () => {
      this.prepare(core.gpuFrame());
      this.#drain();
      this.redraw();
    };
    try {
      edit();
    } catch (error) {
      // What went wrong first matters more than that no frame follows.
      try { draw(); } catch { /* The same trouble. */ }
      throw error;
    }
    draw();
  }

  /** Forget everything, so that the frames of another core can follow. */
  reset() {
    for (const { hits } of this.#pending) hits?.free();
    this.#pending = [];
    this.#shown?.hits?.free();
    for (const { buffers } of this.#meshes.values()) for (const buffer of Object.values(buffers)) buffer.destroy();
    for (const { texture } of this.#images.values()) texture.destroy();
    for (const map of [this.#meshes, this.#images]) map.clear();
    for (const { texture, places } of this.#covers) {
      texture.destroy();
      places.destroy();
    }
    this.#covers = [];
    for (const { texture } of this.#projectedCovers.values()) texture.destroy();
    this.#projectedCovers.clear();
    this.#ground?.destroy();
    this.#ground = undefined;
    this.#effects?.release();
    for (const d of this.#densities) d.texture.destroy();
    this.#densities = [];
  }

  #within([sx, sy, tx, ty]: [number, number, number, number], { x, y, scale }: Region): [number, number, number, number] {
    return [sx * scale, sy * scale, (tx - x) * scale, (ty - y) * scale];
  }

  /** Adjust the first two clip-space rows of GlobeCamera::numbers for a ground region. */
  #adjustGlobe(data: number[] | Float32Array, at: number, globe: number[], { x, y, scale }: Region) {
    const { width, height, map } = this.#shown!.header;
    const a = (map?.size[0] ?? width) * scale / width;
    const b = (map?.size[1] ?? height) * scale / height;
    const left = a - 2 * x * scale / width - 1;
    const top = 1 - b + 2 * y * scale / height;
    for (let k = 0; k < 4; k++) {
      data[at + k] = globe[k]! * a + globe[k + 12]! * left;
      data[at + 4 + k] = globe[k + 4]! * b + globe[k + 12]! * top;
    }
  }

  /** The same for a turn around the middle of the picture of the ground, which the shader adds to that of the output. */
  #turnedWithin([c, s, x, y]: [number, number, number, number], region: Region, width: number, height: number) {
    const [mx, my] = this.#shown!.header.map?.margin ?? [0, 0];
    const { scale } = region;
    return [c * scale, s * scale, (x + mx + width / 2 - region.x) * scale - width / 2, (y + my + height / 2 - region.y) * scale - height / 2];
  }

  /** The uniforms of all draws for one picture of the ground, or for the view itself. */
  #place(start: number, region: Region, parts: Region[], ray: number[] | undefined) {
    const { width, height, draws, drape, projectedDrape, map, groups, bent, pixelRatio } = this.#shown!.header;
    const data = this.#viewData, whole = this.#viewWords;
    const ratio = pixelRatio * region.scale;
    // Without a draped ground, the shadow masks are in the tilted view.
    const shadowsTilt = draws.some(d => d.kind === 'effects' && d.tilt);
    const mx = map?.margin[0] ?? 0, my = map?.margin[1] ?? 0;
    // Each draw has a zeroed 256-byte slot. Write the common prefix once, then the
    // fields of View or SurfaceView, without constructing arrays for each draw.
    for (let i = 0; i < draws.length; i++) {
      const at = start + i * 64;
      const d = draws[i]!;
      const { kind, toScreen, upright, globe, label, picture, grid, repeat, rotation, perspective, lift, globeLight } = d;
      if (kind === 'background') {
        data.set(toScreen, at);
        continue;
      }
      if (d.sky) {
        data.set(d.sky, at);
        continue;
      }
      // The rotation of effects already leads into the picture of the region.
      const area = upright || kind === 'terrain' || kind === 'extrusion' || (kind === 'effects' && rotation) ? FULL_VIEW : region;
      const sx = toScreen[0] * area.scale, sy = toScreen[1] * area.scale;
      const tx = (toScreen[2] - area.x) * area.scale, ty = (toScreen[3] - area.y) * area.scale;
      const point = kind === 'point' && !globe;
      if (d.air || lift || point || (label && !globe)) {
        data[at] = sx;
        data[at + 1] = sy;
        data[at + 2] = tx;
        data[at + 3] = ty;
      } else putClip(data, at, sx, sy, tx, ty, width, height);
      data[at + 6] = width;
      data[at + 7] = height;
      if (d.air) {
        data.set(d.air, at + 4);
        data.set(d.tilt!, at + 8);
        continue;
      }
      if (lift) {
        data.set(d.onGround!, at + 8);
        data[at + 12] = ratio;
      } else if (!point) {
        data[at + 4] = 2 * ratio / width;
        data[at + 5] = -2 * ratio / height;
        if (label) {
          data[at + 8] = label.gamma / region.scale;
          data[at + 9] = +label.linear;
          data[at + 10] = +label.halo;
          data[at + 11] = +label.fill;
          data[at + 12] = ratio;
        } else if (perspective) {
          data.set(perspective, at + 8);
        } else if (rotation) {
          data[at + 8] = rotation[0] * region.scale;
          data[at + 9] = rotation[1] * region.scale;
          data[at + 10] = (rotation[2] + mx + width / 2 - region.x) * region.scale - width / 2;
          data[at + 11] = (rotation[3] + my + height / 2 - region.y) * region.scale - height / 2;
          if (d.tilt) data.set(d.tilt, at + 12);
        } else if (grid) {
          data.set(grid.camera, at + 8);
          data[at + 12] = this.#groundLighting;
          data[at + 13] = 2;
          data[at + 14] = grid.focus;
          data[at + 15] = grid.scale;
          data.set(grid.origin, at + 16);
          data.set(grid.x, at + 18);
          data.set(grid.y, at + 20);
        } else if (kind === 'terrain') {
          if (drape) data.set(drape, at + 8);
          data[at + 12] = this.#groundLighting;
          data[at + 13] = projectedDrape ? 3 : 1;
        } else if (globeLight) {
          data.set(globeLight.ambient, at + 8);
          data[at + 12] = +globeLight.explicitAmbient;
        } else {
          data[at + 12] = ratio;
          if (repeat?.soft) {
            data[at + 8] = repeat.along;
            data[at + 9] = repeat.shift!;
            data[at + 10] = repeat.soft;
            data[at + 11] = repeat.dash ? 0 : 1;
          } else if (picture) {
            data[at + 8] = +picture.nearest;
            data.set(picture.place, at + 9);
            data[at + 11] = Number(!!picture.direct);
          } else if (d.spanShift) {
            data[at + 8] = d.spanShift[0] - region.x;
            data[at + 9] = d.spanShift[1] - region.y;
          } else if (d.onGround) data.set(d.onGround, at + 8);
          else data[at + 8] = d.intensity ?? 0;
        }
      }
      if (kind === 'terrain') {
        data.set(d.base ?? GROUND, at + 44);
        for (let k = 0; k < parts.length; k++) {
          const part = parts[k]!, offset = at + 48 + k * 4;
          data[offset] = part.x - mx;
          data[offset + 1] = part.y - my;
          data[offset + 2] = part.scale;
          data[offset + 3] = 1;
        }
      }
      if (kind === 'extrusion' && ray) {
        data.set(ray, at + 60);
        if (d.heights) data[at + 63] = 1 / d.heights[1];
      }
      if (d.pattern?.corner) {
        data.set(d.pattern.corner, at + 16);
        data[at + 20] = d.pattern.along!;
        data[at + 21] = d.pattern.rise!;
      }
      if (d.ao) {
        data[at + 12] = d.shadow!;
        data.set(d.ao, at + 13);
        data[at + 15] = 0;
        data.set(d.sun!, at + 16);
        if (d.tilt) data.set(d.tilt, at + 20);
      }
      if (perspective && rotation) {
        data.set(d.heights!, at + 14);
        data.set(rotation, at + 24);
        const light = d.light;
        if (light) {
          data.set(light.dir, at + 28);
          data.set(light.ambient, at + 32);
          data.set(light.direct, at + 36);
          data[at + 40] = +light.explicitAmbient;
          data[at + 41] = light.gradient;
          data[at + 42] = d.bend ? 2 : 1;
          data[at + 43] = +shadowsTilt;
        }
        if (d.bend) data.set(d.bend, at + 48);
      }
      if (kind === 'heatmap') {
        data[at + 26] = 1 / region.scale;
        if (d.spanTilt) {
          const [sin, cos, focal, x, y, roll] = d.spanTilt;
          data[at + 8] = d.spanShift![0] - x!;
          data[at + 9] = d.spanShift![1] - y!;
          data[at + 16] = sin!;
          data[at + 17] = cos!;
          data[at + 18] = focal!;
          data[at + 54] = roll!;
        }
      }
      if (!d.turn) continue;
      whole[at + 13] = d.owner?.[1] ?? 0;
      data.set(d.turn, at + 14);
      const offset = repeat?.offset ?? repeat?.gradient ?? picture?.under?.place ?? d.label?.axes?.flat();
      if (offset) data.set(offset, at + 16);
      else if (d.anchor) {
        const [x, y] = d.anchor;
        data.set([x >> 16, y >> 16, x & 65535, y & 65535], at + 16);
      }
      else if (picture) data[at + 19] = 1;
      const color = d.color ?? repeat?.dash;
      if (color) data.set(color, at + 20);
      else data[at + 20] = +(picture?.under?.nearest ?? 0);
      data[at + 24] = repeat?.outlined ? -repeat.along : repeat?.along ?? d.disk ?? 0;
      const mesh = this.#meshes.get(d.mesh);
      if (mesh?.modes) whole[at + 25] = this.#modes(kind as Kind, mesh);
      if (globeLight) {
        data.set(globeLight.onGlobe, at + 16);
        data[at + 19] = globeLight.onMap[0]!;
        data.set(globeLight.direct, at + 20);
        data[at + 23] = globeLight.onMap[1]!;
        data[at + 24] = globeLight.onMap[2]!;
      }
      data[at + 26] = 1 / region.scale;
      if (globe) {
        data.set(globe, at + 28);
        if (bent && !globeLight && !upright) this.#adjustGlobe(data, at + 28, globe, region);
      } else if (lift) data.set(lift.numbers, at + 28);
    }
    // A second blend can amplify the device sampler's fractional-weight error.
    for (const group of groups) {
      if (group.blend === 'normal') continue;
      for (let i = group.first; i < group.end; ++i) {
        if (draws[i]!.kind === 'raster') data[start + i * 64 + 21] = 1;
      }
    }
  }

  #imageBind(kind: Kind, image: Image, numbers: GPUBuffer, parent = image.view) {
    if (image.binding?.numbers !== numbers || image.binding.parent !== parent) {
      const bind = this.#device.createBindGroup({ layout: this.#pipelines[kind].getBindGroupLayout(1),
        entries: [{ binding: 0, resource: { buffer: numbers } }, { binding: 1, resource: image.view },
          { binding: 2, resource: parent },
          { binding: 3, resource: this.#nearestSampler }, { binding: 4, resource: this.#linearSampler }] });
      image.binding = { numbers, parent, bind };
    }
    return image.binding.bind;
  }

  #pictured(kind: Kind, { image, numbers, under }: Picture) {
    return this.#imageBind(kind, this.#images.get(image)!, this.#meshes.get(numbers)!.buffers.vertex!,
      under ? this.#images.get(under.image)!.view : undefined);
  }

  #bindView(pass: GPURenderPassEncoder, bind: GPUBindGroup, index: number) {
    this.#offset[0] = index * 256;
    pass.setBindGroup(0, bind, this.#offset, 0, 1);
  }

  /** Draw the presented frame again, for example after the canvas was cleared. */
  redraw() {
    const { width, height, clear, draws, drape, map, covers, groups, bent, hidesMarks } = this.#shown!.header;
    const canvas = this.#context.canvas;
    if (canvas.width !== width || canvas.height !== height) Object.assign(canvas, { width, height });
    const parts = drape ? regions(map, width, height) : [{ x: map?.margin[0] ?? 0, y: map?.margin[1] ?? 0, scale: 1 }];
    const views = this.#view(draws.length * parts.length);
    const words = draws.length * parts.length * 64;
    if (this.#viewData.length < words) {
      this.#viewData = new Float32Array(Math.max(words, this.#viewData.length * 2));
      this.#viewWords = new Uint32Array(this.#viewData.buffer);
    }
    this.#viewData.fill(0, 0, words);
    // For flat Mercator views every tile has the same shadow offset in
    // device pixels per meter. Terrain uses different foundation elevations.
    const effectIndex = draws.findIndex(d => d.kind === 'effects');
    let effectEnd = effectIndex;
    while (draws[effectEnd]?.kind === 'effects') effectEnd++;
    const caster = effectIndex < 0 ? undefined : draws.slice(effectIndex, effectEnd)
      .find(d => d.shadow && d.pieces[0]![1] > 2 * (d.contacts ?? 0));
    let ray: number[] | undefined;
    if (caster && parts.length === 1 && !draws.some(d => d.grid)) {
      const [x, y] = caster.sun!;
      const [c, s] = caster.rotation!;
      ray = [x * c - y * s, x * s + y * c, caster.shadow!, 0];
    }
    for (let i = 0; i < parts.length; i++) this.#place(i * draws.length * 64, parts[i]!, parts, ray);
    this.#device.queue.writeBuffer(views.buffer, 0, this.#viewData, 0, words);
    if (bent) {
      if (bent.length > this.#bentData.length) {
        this.#bent?.destroy();
        this.#bentData = new Float32Array(bent.length);
        this.#bent = this.#buffer(bent.length * 4, GPUBufferUsage.UNIFORM);
      }
      this.#bentData.set(bent);
      this.#device.queue.writeBuffer(this.#bent!, 0, this.#bentData, 0, bent.length);
    }
    // Flat passes always clear and discard stencil. Allocate lazily so pure 3D or
    // cached-ground draped frames never create an unused stencil8 texture.
    const attachment = GPUTextureUsage.RENDER_ATTACHMENT;
    const transientUsage = attachment | (GPUTextureUsage.TRANSIENT_ATTACHMENT ?? 0);
    const stencilView = () => {
      if (this.#stencil?.width !== width || this.#stencil.height !== height) {
        this.#stencil?.destroy();
        this.#stencil = this.#device.createTexture({ size: [width, height], format: 'stencil8', usage: transientUsage });
        this.#stencilView = this.#stencil.createView();
      }
      return this.#stencilView!;
    };
    const encoder = this.#device.createCommandEncoder();
    // Tiles on a globe have no corners here.
    const owned = this.#cover(encoder, parts.flatMap(region =>
      !bent && !region.x && !region.y && region.scale === 1 ? covers :
      covers.map(tiles => !Array.isArray(tiles) ? tiles : tiles.map(([tile, corners, globe, turn, place]): Cover => {
        if (!globe) return [tile, corners.map(([x, y]) => [(x - region.x) * region.scale, (y - region.y) * region.scale])];
        const adjusted = bent ? globe.slice() : globe;
        if (bent) this.#adjustGlobe(adjusted, 0, globe, region);
        return [tile, [], adjusted, turn!, this.#within(place!, region)];
      }))), width, height, views.buffer, covers.length);
    let heats = new Map<number, Image>();
    const [r, g, b, a] = clear.map(v => v / 255) as Header['clear'];
    this.#composites.prepare(groups, width, height);
    // What stands on the ground comes after its picture, and can be a part of a layer.
    const part = (upright: boolean) => !drape ? groups.map((g, at) => ({ ...g, at })) : groups.flatMap((g, at) => {
      const own = draws.flatMap((d, i) => i >= g.first && i < g.end && !!d.upright === upright ? [i] : []);
      return own.length ? [{ ...g, first: own[0]!, end: own.at(-1)! + 1, at }] : [];
    });
    const [flatGroups, viewGroups] = [part(false), part(true)];
    const canvasTexture = this.#context.getCurrentTexture();
    const target = canvasTexture.createView();
    const begin = (loadOp: GPULoadOp) => encoder.beginRenderPass({
      colorAttachments: [{ view: target, clearValue: { r, g, b, a }, loadOp, storeOp: 'store' }],
      depthStencilAttachment: { view: stencilView(), stencilLoadOp: 'clear', stencilStoreOp: 'discard' },
    });
    const samples = this.#samples;
    // Fog leaves the buildings out that are there before it, so that it is drawn among them.
    const firstBuilding = draws.findIndex(d => d.kind === 'extrusion');
    const surface = (i: number) => {
      const kind = draws[i]?.kind;
      return kind === 'extrusion' || kind === 'terrain' || (kind === 'fog' && firstBuilding >= 0 && i > firstBuilding);
    };
    const lastSurface = draws.findLastIndex((_, i) => surface(i));
    if (this.#depth && (this.#depth.width !== width || this.#depth.height !== height ||
        this.#depth.sampleCount !== samples || lastSurface < 0)) {
      this.#depth.destroy();
      this.#depth = undefined;
      this.#depthView = undefined;
      this.#msaa?.release();
    }
    // The layers have independent contact radii and intensities, but
    // all contribute to one max mask, composited once before the buildings.
    if (effectIndex < 0) this.#effects?.release();
    const effectLayers = (part: number) => draws.slice(effectIndex, effectEnd).map((d, i) => ({
      offset: (part * draws.length + effectIndex + i) * 256, vertices: this.#meshes.get(d.mesh)!.buffers.vertex!,
      rows: d.pieces[0]![1], contacts: d.contacts ?? 0, mesh: d.mesh,
      transform: [...this.#within(d.toScreen, parts[part]!), ...this.#turnedWithin(d.rotation!, parts[part]!, width, height)], shadow: d.shadow!, sun: d.sun!, ao: d.ao!,
      place: [parts[part]!.scale, d.tilt],
    }));
    if (effectIndex >= 0) {
      this.#effects ??= new GroundEffects(this.#device, this.#pipelines.fill.getBindGroupLayout(0));
      // Mask generation needs its own passes. Finish them before opening the flat pass.
      if (!drape) this.#effects.renderMask(encoder, width, height, views.bind, effectLayers(0), !!ray);
    }
    // The far sides of all buildings, whatever the order of the layers.
    let hiding: GPUBindGroup | undefined;
    if (!hidesMarks) {
      this.#farSides?.destroy();
      this.#farSides = undefined;
    } else {
      if (this.#farSides?.width !== width || this.#farSides.height !== height) {
        this.#farSides?.destroy();
        this.#farSides = this.#device.createTexture({ size: [width, height], format: 'depth32float',
          usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING });
      }
      const view = this.#farSides.createView();
      const pass = encoder.beginRenderPass({ colorAttachments: [], depthStencilAttachment: { view, depthClearValue: 1, depthLoadOp: 'clear', depthStoreOp: 'store' } });
      draws.forEach((d, j) => {
        if (d.kind !== 'extrusion') return;
        pass.setPipeline(this.#farSidesPipeline(!!d.globe));
        this.#bindView(pass, views.bind, j);
        const mesh = this.#meshes.get(d.mesh)!;
        if (d.globe) pass.setVertexBuffer(0, mesh.buffers.vertex!);
        else pass.setBindGroup(1, this.#faces(mesh));
        // Three rows of a face make six vertices.
        pass.draw(d.pieces[0]![1] * (d.globe ? 1 : 2));
      });
      pass.end();
      hiding = this.#device.createBindGroup({ layout: this.#farSidesLayout, entries: [{ binding: 0, resource: view }] });
    }
    // The same for all circles of a frame.
    let standsOn: GPUBindGroup | undefined;
    let state: PassState | undefined;
    const flat = (pass: GPURenderPassEncoder, i: number, part = 0) => {
      const { mesh: id, kind, mark, pieces, label, sheet, picture, owner, globe, clip: [x0, y0, x1, y1] } = draws[i]!;
      if (kind === 'kernel' || kind === 'extrusion' || kind === 'terrain' || kind === 'effects') return;
      const { lift } = draws[i]!;
      // What lies in the picture of the ground is below the buildings anyway.
      const stands = hiding && (!drape || draws[i]!.upright) && (kind === 'label' || kind === 'point' || kind === 'circle') && kind;
      const { x, y, scale } = draws[i]!.upright ? FULL_VIEW : parts[part]!;
      const left = Math.max(0, Math.round((x0 - x) * scale));
      const right = Math.min(width, Math.round((x1 - x) * scale));
      const top = Math.max(0, Math.round((y0 - y) * scale));
      const bottom = Math.min(height, Math.round((y1 - y) * scale));
      if (left >= right || top >= bottom) return;
      if (state?.pass !== pass) state = new PassState(pass);
      if (stands) state.bind(kind === 'label' || lift ? 3 : kind === 'point' ? 2 : 1, hiding!);
      if (draws[i]!.anchor) state.pipeline(this.#batchPipeline(kind));
      else if (lift) state.pipeline(this.#liftedPipeline(samples, !!bent, !!stands));
      else if (stands) state.pipeline(this.#hidingPipeline(stands));
      else state.pipeline(picture && globe && !pieces[0]![1] ? this.#globePictures[kind]! : this.#pipelines[kind]);
      state.scissor(left, top, right, bottom);
      this.#bindView(pass, owner ? owned[part * covers.length + owner[0]]! : views.bind, part * draws.length + i);
      if (kind === 'background' || kind === 'air' || kind === 'sky') {
        pass.draw(3);
        return;
      }
      if (kind === 'globe') {
        state.stencil(mark);
        const { disk = 0 } = draws[i]!;
        pass.draw(disk > 0 ? 3 : disk < 0 ? cellCorners(globe!) : cellCorners(globe!) / globe![24]! * (globe![24]! + 1));
        return;
      }
      if (kind === 'world' || kind === 'sheets') {
        if (kind === 'sheets') state.bind(1, this.#texels(sheet));
        pass.draw(globe ? cellCorners(globe) : 6);
        return;
      }
      const mesh = this.#meshes.get(id)!;
      const { vertex, index } = mesh.buffers;
      if (kind === 'circle' || kind === 'quad') {
        state.vertex(vertex!);
        pass.draw(6, pieces[0]![1]);
        return;
      }
      if (picture || kind === 'heatmap') {
        state.bind(1, picture ? this.#pictured(kind, picture) : this.#imageBind(kind, heats.get(i)!, vertex!));
        if (!picture) {
          pass.draw(globe && (draws[i]!.disk ?? 0) <= 0 ? cellCorners(globe) : 3);
          return;
        }
        if (globe && !pieces[0]![1]) {
          pass.draw(cellCorners(globe));
          return;
        }
        state.vertex(vertex!);
        for (const [first, count] of pieces) pass.draw(count, 1, first);
        return;
      }
      if (TEXTURED.includes(kind)) return;
      state.bind(1, mesh.binds[kind] ??= this.#bind(kind as Exclude<typeof kind, Textured>, mesh.buffers));
      state.stencil(mark);
      if (label) {
        const sheet = this.#meshes.get(label.sheet)!;
        state.bind(2, sheet.binds.label ??= this.#group(kind, 2, [sheet.buffers.quads!, sheet.buffers.texels!]));
        state.vertex(mesh.buffers.instance!);
        for (const [first, count] of pieces) pass.draw(6, count, 0, first);
        return;
      }
      if (kind === 'point') {
        state.vertex(vertex!);
        if (lift) {
          const ground = (id: number) => ({ buffer: this.#meshes.get(id)!.buffers.vertex! });
          state.bind(2, standsOn ??= this.#device.createBindGroup({
            layout: this.#liftedPipeline(samples, !!bent, !!hiding).getBindGroupLayout(2), entries: [
              { binding: 0, resource: ground(lift.near) }, { binding: 1, resource: ground(lift.far ?? lift.near) },
              { binding: 2, resource: this.#distances!.createView({ aspect: 'depth-only' }) },
              ...(bent ? [{ binding: 3, resource: { buffer: this.#bent! } }] : [])] }));
        }
        for (const [first, count] of pieces) pass.draw(draws[i]!.onGround?.[0] ? SQUARES : 6, count, 0, first);
        return;
      }
      if (sheet !== undefined) state.bind(2, this.#texels(sheet));
      if (kind === 'outline' || kind === 'outlinePattern' || kind === 'projectedOutlinePattern') {
        for (const [first, count] of pieces) pass.draw(count * 6, 1, first * 6);
        return;
      }
      if (!pieces.length) return;
      state.vertex(vertex!);
      pass.setIndexBuffer(index!, mesh.indexFormat ?? 'uint32');
      for (const [first, count] of pieces) pass.drawIndexed(count, 1, first);
    };
    // A layer that is composited as a whole has a pass of its own.
    const enter = (pass: GPURenderPassEncoder, i: number, groups = viewGroups) => {
      if (!groups.some(g => g.first === i)) return pass;
      pass.end();
      return this.#composites.begin(encoder, stencilView());
    };
    const leave = (pass: GPURenderPassEncoder, i: number, texture: GPUTexture, resume: (loadOp: GPULoadOp) => GPURenderPassEncoder, groups = viewGroups) => {
      const group = groups.find(g => g.end === i + 1);
      if (!group) return pass;
      pass.end();
      this.#composites.finish(encoder, texture, group, group.at);
      return resume('load');
    };
    // Render the ordinary fill, outline, line and dash draws in style order.
    // The transparent texture covers the same extent as the flat hit index.
    const kept = this.#ground;
    if (kept && (!drape || kept.width !== width || kept.height !== height || kept.textures.length !== parts.length)) {
      kept.destroy();
      this.#ground = undefined;
    }
    if (drape) {
      const ground = this.#ground ??= new GroundMaps(this.#device, this.#mips ??= new Mips(this.#device),
        this.#terrainPipeline(samples, 'opaque', true).getBindGroupLayout(1), parts.length, width, height);
      ground.darken(parts.map((_, part) => effectIndex < 0 ? this.#noDarkness
        : this.#effects!.renderMask(encoder, width, height, views.bind, effectLayers(part), !!ray, part)));
      // Transforms, clips, dashes and draw order can change without a mesh
      // write. Compare only the small draw descriptors, never vertex data.
      // Exclude `effects` so shadow/AO/building edits do not repaint the 2D ground map.
      const onMap = draws.filter(d => d.kind !== 'terrain' && d.kind !== 'extrusion' && d.kind !== 'effects' && !d.upright);
      const signature = [this.#shown!.header.pixelRatio, onMap, covers, flatGroups, parts, map?.size, !!bent];
      if (!sameInputs(signature, ground.draws)) {
        ground.views.forEach((view, part) => {
          heats = this.#heat(encoder, draws, views.bind, width, height, parts, part);
          const resume = (loadOp: GPULoadOp) => encoder.beginRenderPass({
            label: 'ground map',
            colorAttachments: [{ view, clearValue: [0, 0, 0, 0], loadOp, storeOp: 'store' }],
            depthStencilAttachment: { view: stencilView(), stencilLoadOp: 'clear', stencilStoreOp: 'discard' },
          });
          let pass = resume('clear');
          draws.forEach((draw, i) => {
            if (draw.upright) return;
            pass = enter(pass, i, flatGroups);
            flat(pass, i, part);
            pass = leave(pass, i, ground.textures[part]!, resume, flatGroups);
          });
          pass.end();
        });
        ground.shrink(encoder);
        ground.draws = signature;
        ground.meshes = new Set(onMap.map(d => d.mesh));
        // Glyph and icon texels can change without changing label instances.
        for (const draw of onMap) {
          if (draw.label) ground.meshes.add(draw.label.sheet);
          if (draw.sheet != null) ground.meshes.add(draw.sheet);
          if (draw.picture) ground.meshes.add(draw.picture.numbers);
        }
        this.groundPasses++;
      }
    } else heats = this.#heat(encoder, draws, views.bind, width, height, parts, 0);
    // The ground draws in a draped view have already gone into the map
    // texture. Only terrain, extrusions and what stands there remain in the main pass.
    const next = (i: number) => {
      if (drape) while (i < draws.length && !surface(i) && !draws[i]!.upright) i++;
      return i;
    };
    let pass: GPURenderPassEncoder | undefined;
    let hasDepth = false, haveRoofs = false, painted = false, begun = false;
    let shadowBind: GPUBindGroup | undefined, bentBind: GPUBindGroup | undefined;
    for (let i = next(0); i < draws.length;) {
      if (!surface(i)) {
        pass ??= begin(painted ? 'load' : 'clear');
        painted = true;
        if (draws[i]!.kind === 'effects') {
          this.#effects!.composite(pass);
          state?.afterComposite();
          i = effectEnd;
          continue;
        } else {
          pass = enter(pass, i);
          flat(pass, i);
          pass = leave(pass, i, canvasTexture, begin);
        }
        i = next(i + 1);
        continue;
      }
      pass?.end();
      pass = undefined;
      const aa = samples === 4 ? this.#msaa ??= new SceneMSAA(this.#device) : undefined;
      // Merge consecutive terrain and extrusion draws into a single render pass
      // so 4x MSAA color and depth stay on-chip in TBDR tile memory.
      let runEnd = i;
      // Circles on the terrain need its distances before buildings are in front.
      const keep = !hasDepth && draws[i]!.kind === 'terrain' && draws.some(d => d.lift);
      while (keep ? draws[runEnd]?.kind === 'terrain' : surface(runEnd)) runEnd = next(runEnd + 1);
      const moreSurface = runEnd <= lastSurface;
      if (!hasDepth) {
        const usage = keep ? attachment | GPUTextureUsage.COPY_SRC : moreSurface ? attachment : transientUsage;
        if (this.#depth?.usage !== usage) {
          this.#depth?.destroy();
          this.#depth = this.#device.createTexture({ size: [width, height], sampleCount: samples,
            format: 'depth24plus-stencil8', usage });
          this.#depthView = this.#depth.createView();
        }
      }
      // The samples stay if buildings follow at once.
      const goesOn = keep && surface(runEnd);
      const resolve = Boolean(aa && !painted) && !goesOn;
      // Only a single clear-and-resolve pass can discard its samples immediately.
      // Runs split by a distance copy or a 2D layer need stored or sampled color.
      const transient = !hasDepth && !painted && !moreSurface;
      const scene = encoder.beginRenderPass({
        label: 'terrain and buildings',
        colorAttachments: [{
          view: aa?.view(width, height, transient) ?? target, resolveTarget: resolve ? target : undefined,
          loadOp: !begun && (aa || !painted) ? 'clear' : 'load',
          clearValue: painted ? [0, 0, 0, 0] : { r, g, b, a }, storeOp: resolve ? 'discard' : 'store',
        }],
        depthStencilAttachment: { view: this.#depthView!, depthClearValue: 1,
          depthLoadOp: hasDepth ? 'load' : 'clear', depthStoreOp: moreSurface || keep ? 'store' : 'discard',
          stencilLoadOp: haveRoofs ? 'load' : 'clear', stencilStoreOp: moreSurface || keep ? 'store' : 'discard' },
      });
      const surfaceState = new PassState(scene);
      const draw = (j: number, own?: GPURenderPipeline, step = 1) => {
        const d = draws[j]!;
        // The second mesh of a bent ground is that of the distance.
        const far = draws[j - 1]?.kind === 'terrain';
        if (d.bent) surfaceState.bind(2, bentBind ??= this.#device.createBindGroup({ layout: this.#bentPipeline(samples, 'opaque', false).getBindGroupLayout(2),
          entries: [{ binding: 0, resource: { buffer: this.#bent! } }] }));
        // The prepass is that of plain buildings.
        const pattern = step === 0 ? undefined : d.pattern;
        const pipeline = pattern ? this.#patternedPipeline(samples, !!d.globe) : d.bent ? this.#bentPipeline(samples, step === 0 ? 'depth' : opaque(d) ? 'opaque' : 'shade', far) : own ?? (this.#building[`${samples}/${!!d.globe}`] ??= this.#buildingPipelines(samples, !!d.globe))[step]!;
        surfaceState.pipeline(pipeline);
        if (step !== 0 && !own && !d.globe && !d.bent) {
          shadowBind ??= this.#device.createBindGroup({ layout: pipeline.getBindGroupLayout(2),
            entries: [{ binding: 0, resource: this.#effects?.heights ?? this.#noDarkness }] });
          surfaceState.bind(2, shadowBind);
        }
        const mesh = this.#meshes.get(d.mesh)!;
        const buffers = mesh.buffers;
        this.#bindView(scene, views.bind, j);
        if (pattern) surfaceState.bind(d.globe ? 1 : 3, this.#patterns(this.#meshes.get(pattern.mesh)!, d.sheet!));
        if (d.kind === 'extrusion' && !d.globe) {
          surfaceState.bind(1, this.#faces(mesh));
          scene.draw(d.pieces[0]![1] * 2);
          return;
        }
        surfaceState.vertex(buffers.vertex!);
        if (d.grid || d.bent) {
          scene.setIndexBuffer(buffers.index!, mesh.indexFormat ?? 'uint32');
          for (const [first, count] of d.pieces) scene.drawIndexed(count, 1, first);
        } else scene.draw(d.pieces[0]![1]);
      };
      while (i < runEnd) {
        if (draws[i]!.kind === 'fog') {
          const { picture, globe } = draws[i]!;
          surfaceState.pipeline(this.#fogPipeline(samples));
          surfaceState.stencil(0);
          surfaceState.bind(1, this.#pictured('fog', picture!));
          this.#bindView(scene, views.bind, i);
          scene.draw(cellCorners(globe!));
          i = next(i + 1);
          continue;
        }
        const terrain = draws[i]!.kind === 'terrain';
        let end = next(i + 1);
        // One layer at a time, so that a building shows through those of a later layer, and the later of two in the same place wins.
        if (!terrain) while (end < runEnd && draws[end]?.kind === 'extrusion' && draws[end]!.mark === draws[i]!.mark) end = next(end + 1);
        // The indexed grid is opaque even under a transparent map texture.
        // Shade the closest sample in one pass. Transparent planes and
        // buildings still need the depth prepass to avoid blending twice.
        const grid = (draws[i]!.grid || draws[i]!.bent) && opaque(draws[i]!);
        // Bent terrain reads the ground picture in the depth pass too, even
        // with color writes disabled (transparent style backgrounds).
        if (terrain && this.#ground) surfaceState.bind(1, this.#ground.bind);
        if (!terrain) {
          for (let j = i; j < end; j = next(j + 1)) draw(j, undefined, 0);
          haveRoofs = true;
        } else if (!haveRoofs && !grid) {
          draws.forEach((d, j) => { if (d.kind === 'terrain') draw(j, this.#terrainPipeline(samples, 'depth', false), 0); });
        }
        hasDepth = true;
        const how = grid ? 'opaque' : 'shade';
        const ground = !terrain ? undefined : draws[i]!.bent ? this.#bentPipeline(samples, how, false) : this.#terrainPipeline(samples, how, !!this.#ground);
        if (!terrain) surfaceState.stencil(draws[i]!.mark);
        else if (!grid) surfaceState.stencil(1);
        for (; i < end; i = next(i + 1)) draw(i, ground);
      }
      scene.end();
      if (keep) {
        const kept = this.#distances;
        if (kept?.width !== width || kept.height !== height || kept.sampleCount !== samples) {
          kept?.destroy();
          this.#distances = this.#device.createTexture({ size: [width, height], sampleCount: samples, format: 'depth24plus-stencil8',
            usage: GPUTextureUsage.COPY_DST | GPUTextureUsage.TEXTURE_BINDING | (samples === 4 ? GPUTextureUsage.RENDER_ATTACHMENT : 0) });
        }
        encoder.copyTextureToTexture({ texture: this.#depth! }, { texture: this.#distances! }, [width, height]);
      }
      begun = goesOn;
      if (begun) continue;
      if (aa && painted) aa.composite(encoder, target);
      painted = true;
    }
    if (!painted) pass = begin('clear');
    pass?.end();
    this.#boundary.smooth(encoder, canvasTexture);
    this.#device.queue.submit([encoder.finish()]);
  }

  /** Feature IDs under a point of the presented frame, topmost first. */
  hits(x: number, y: number) { return this.#shown!.hits?.at(x, y) ?? []; }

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
    for (const { hits } of this.#pending) hits?.free();
    this.#shown?.hits?.free();
    this.#device.destroy();
  }

  idle() { return this.#device.queue.onSubmittedWorkDone(); }

  #scatterPipeline?: GPUComputePipeline;
  #scatter(encoder: GPUCommandEncoder, source: GPUBuffer, target: GPUBuffer) {
    const pipeline = this.#scatterPipeline ??= this.#device.createComputePipeline({
      layout: 'auto',
      compute: { module: this.#device.createShaderModule({ code: `
        @group(0) @binding(0) var<storage, read> pairs: array<vec2u>;
        @group(0) @binding(1) var<storage, read_write> vertices: array<u32>;
        @compute @workgroup_size(64)
        fn update(@builtin(global_invocation_id) id: vec3u) {
          if (id.x >= arrayLength(&pairs)) { return; }
          let pair = pairs[id.x];
          vertices[pair.x] = pair.y;
        }
      ` }) },
    });
    const pass = encoder.beginComputePass({ label: 'update surface words' });
    pass.setPipeline(pipeline);
    pass.setBindGroup(0, this.#device.createBindGroup({
      layout: pipeline.getBindGroupLayout(0),
      entries: [source, target].map((buffer, binding) => ({ binding, resource: { buffer } })),
    }));
    pass.dispatchWorkgroups(Math.ceil(source.size / (8 * 64)));
    pass.end();
  }

  #faces({ buffers, binds }: Mesh) {
    return binds.faces ??= this.#device.createBindGroup({ layout: this.#facesLayout, entries: [{ binding: 0, resource: { buffer: buffers.vertex! } }] });
  }

  /** The records of a tile, and the pixels of the sheet, whose buffer a larger one can replace. */
  #patterns(mesh: Mesh, sheet: number) {
    const texels = this.#meshes.get(sheet)!.buffers.texels!;
    if (mesh.texels !== texels) {
      mesh.texels = texels;
      mesh.binds.patterns = this.#device.createBindGroup({ layout: this.#patternsLayout,
        entries: [mesh.buffers.vertex!, texels].map((buffer, binding) => ({ binding, resource: { buffer } })) });
    }
    return mesh.binds.patterns!;
  }

  #buffer(size: number, usage: number) {
    return this.#device.createBuffer({ size, usage: usage | GPUBufferUsage.COPY_DST });
  }

  #empty?: GPUBindGroup;
  /** The pixels of the sheet. Without one, the shader reads none, but a buffer must be bound. */
  #texels(id?: number | null) {
    if (id == null) return this.#empty ??= this.#group('dash', 2, [this.#buffer(4, GPUBufferUsage.STORAGE)]);
    const sheet = this.#meshes.get(id)!;
    return sheet.binds.dash ??= this.#group('dash', 2, [sheet.buffers.texels!]);
  }

  #modes(kind: Kind, { buffers, modes, packed }: Mesh): number {
    if (!modes) return 0;
    const m0 = modes[0] ?? 0;
    const m1 = buffers.shade1 ? (modes[1] ?? 0) : m0;
    const m2 = buffers.shade2 ? (modes[2] ?? 0) : m0;
    // Bits 0..5 select the classes. Bit 6 describes the first bound shade.
    const outline = (kind === 'outline' && buffers.shade1) || (kind === 'outlinePattern' && buffers.shade2);
    const format = packed?.[outline ? 1 : 0] ? 64 : 0;
    switch (kind) {
      case 'outline': return format | m1;
      case 'projectedFillPattern':
      case 'fillPattern': return format | m0 | ((buffers.shade2 ? m2 : m1) << 2);
      case 'projectedOutlinePattern':
      case 'outlinePattern': return format | (buffers.shade2 ? m1 : m0) | ((buffers.shade2 ? m2 : m1) << 2);
      default: return format | m0 | (m1 << 2) | (m2 << 4);
    }
  }

  #bind(kind: Exclude<Kind, Flat | Textured>, { vertex, class0, shade0, class1, shade1, class2, shade2, record, paint }: Mesh['buffers']) {
    const c0 = class0 ?? this.#zeroClass;
    const c1 = shade1 ? (class1 ?? this.#zeroClass) : c0;
    const s1 = shade1 ?? shade0;
    const c2 = shade2 ? (class2 ?? this.#zeroClass) : c0;
    const s2 = shade2 ?? shade0;
    const strip = [c0, shade0, c1, s1, c2, s2];
    // An outline without a color of its own has that of the interior.
    const outlined = shade2 ? [c1, s1] : [c0, shade0];
    const image = shade2 ? [c2, s2] : [c1, s1];
    const buffers = {
      fillPattern: [c0, shade0, ...image],
      projectedFillPattern: [c0, shade0, ...image],
      outlinePattern: [...outlined, vertex, ...image],
      projectedOutlinePattern: [...outlined, vertex, ...image],
      linePattern: strip,
      gradient: strip,
      fill: [c0, shade0],
      kernel: [c0, shade0],
      // The color of the interior, if the outline has none.
      outline: [c1, s1, vertex],
      line: [c0, shade0, c1, s1],
      dash: strip,
      // Any color, if the circles have no stroke.
      point: [c0, shade0, c1, s1, c2, s2],
      label: [record, paint],
    }[kind] as GPUBuffer[];
    return this.#group(kind, 1, buffers);
  }

  #group(kind: Kind, group: number, buffers: GPUBuffer[]) {
    return this.#device.createBindGroup({
      layout: this.#pipelines[kind].getBindGroupLayout(group),
      entries: buffers.map((buffer, binding) => ({ binding, resource: { buffer } })),
    });
  }

  #grow(sheet: Mesh, sizes: Record<SheetBuffer, number>) {
    const encoder = this.#device.createCommandEncoder();
    const old: GPUBuffer[] = [];
    for (const name of ['quads', 'texels'] as const) {
      const from = sheet.buffers[name]!;
      if (from.size === sizes[name]) continue;
      const to = this.#buffer(sizes[name], SHEET);
      encoder.copyBufferToBuffer(from, 0, to, 0, from.size);
      sheet.buffers[name] = to;
      old.push(from);
    }
    this.#device.queue.submit([encoder.finish()]);
    old.forEach(buffer => buffer.destroy());
    sheet.binds = {};
  }

  #create(c: Header['creates'][number]) {
    if ('vertices' in c) {
      this.#meshes.set(c.mesh, { buffers: { vertex: this.#buffer(c.vertices, GPUBufferUsage.VERTEX | GPUBufferUsage.STORAGE) }, binds: {} });
      return;
    }
    if ('sheet' in c) {
      const { quads, texels } = c.sheet;
      this.#meshes.set(c.mesh, { buffers: { quads: this.#buffer(quads, SHEET), texels: this.#buffer(texels, SHEET) }, binds: {} });
      return;
    }
    if ('label' in c) {
      const { instance, record, paint } = c.label;
      this.#meshes.set(c.mesh, { binds: {}, buffers: {
        instance: this.#buffer(instance, GPUBufferUsage.VERTEX),
        record: this.#buffer(record, GPUBufferUsage.STORAGE),
        paint: this.#buffer(paint, GPUBufferUsage.STORAGE),
      } });
      return;
    }
    const buffers: Mesh['buffers'] = {
      vertex: this.#buffer(Math.max(c.vertex, 4), GPUBufferUsage.VERTEX | GPUBufferUsage.STORAGE),
      ...(c.index > 0 ? { index: this.#buffer(c.index, GPUBufferUsage.INDEX) } : {}),
    };
    const modes = c.modes ?? c.shades.map(() => 0);
    c.shades.forEach((size, i) => {
      const channel = i as 0 | 1 | 2;
      if (modes[i] === 0) buffers[`class${channel}`] = this.#buffer(Math.max(c.class, 4), GPUBufferUsage.STORAGE);
      buffers[`shade${channel}`] = this.#buffer(size, GPUBufferUsage.STORAGE);
    });
    this.#meshes.set(c.mesh, { buffers, binds: {}, indexFormat: c.index16 ? 'uint16' : 'uint32', modes, packed: c.packed });
  }

  #coverTexture(width: number, height: number) {
    return this.#device.createTexture({ size: [width, height], format: 'r16uint',
      usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING });
  }

  #ownerBind(mask: Ownership, views: GPUBuffer) {
    if (mask.views !== views) {
      mask.bind = this.#viewGroup(views, mask.view);
      mask.views = views;
    }
    return mask.bind!;
  }

  /** Reserve unchanged masks first, so a pan cannot overwrite one needed later in the same frame. */
  #cover(encoder: GPUCommandEncoder, covers: Header['covers'], width: number, height: number, views: GPUBuffer, perPart: number) {
    const kept: TileMask[] = [], spare: TileMask[] = [];
    for (const mask of this.#covers) {
      if (mask.texture.width !== width || mask.texture.height !== height) {
        mask.texture.destroy();
        mask.places.destroy();
      } else if (covers.some(tiles => sameInputs(mask.tiles, tiles))) kept.push(mask);
      else spare.push(mask);
    }
    this.#covers = kept;
    const binds = covers.map((tiles, i) => {
      if (!Array.isArray(tiles)) return this.#ownerBind(this.#projectedCovers.get(i % perPart)!, views);
      let mask = kept.find(m => sameInputs(m.tiles, tiles));
      if (mask) return this.#ownerBind(mask, views);

      const globe = !!tiles[0]?.[2];
      const words = tiles.length * (globe ? 64 : 18);
      const buffer = () => this.#buffer(Math.max(256, words * 4), GPUBufferUsage.UNIFORM | GPUBufferUsage.VERTEX);
      mask = spare.pop();
      if (!mask) {
        const texture = this.#coverTexture(width, height);
        mask = { texture, view: texture.createView(), places: buffer(), tiles };
      } else {
        mask.tiles = tiles;
        if (mask.places.size < words * 4) {
          mask.places.destroy();
          mask.places = buffer();
          mask.globeBind = undefined;
        }
      }
      kept.push(mask);
      if (words > this.#coverData.length) this.#coverData = new Float32Array(words);
      const pass = encoder.beginRenderPass({ colorAttachments: [
        { view: mask.view, clearValue: [0, 0, 0, 0], loadOp: 'clear', storeOp: 'store' }] });
      if (globe) this.#coverGlobe(pass, mask, width, height);
      else if (words) this.#coverFlat(pass, mask, width, height);
      pass.end();
      return this.#ownerBind(mask, views);
    });
    for (const { texture, places } of spare) {
      texture.destroy();
      places.destroy();
    }
    return binds;
  }

  #coverFlat(pass: GPURenderPassEncoder, { tiles, places }: TileMask, width: number, height: number) {
    const rows = this.#coverData;
    let at = 0;
    for (const [tile, corners] of tiles) {
      for (const i of QUAD) {
        const [x, y] = corners[i]!;
        rows[at++] = x / width * 2 - 1;
        rows[at++] = 1 - y / height * 2;
        rows[at++] = tile;
      }
    }
    this.#device.queue.writeBuffer(places, 0, rows, 0, at);
    pass.setPipeline(this.#coverPipeline ??= this.#coverPass());
    pass.setVertexBuffer(0, places);
    pass.draw(tiles.length * 6);
  }

  /** The cells that the shapes and pictures of each tile have, so that no edge differs. */
  #coverGlobe(pass: GPURenderPassEncoder, mask: TileMask, width: number, height: number) {
    const { tiles, places } = mask;
    const data = this.#coverData;
    data.fill(0, 0, tiles.length * 64);
    tiles.forEach(([tile, , globe, turn, place], i) => {
      const at = i * 64;
      const [sx, sy, tx, ty] = place!;
      putClip(data, at, sx, sy, tx, ty, width, height);
      data[at + 6] = width;
      data[at + 7] = height;
      data.set(turn!, at + 14);
      data[at + 24] = tile;
      data.set(globe!, at + 28);
    });
    this.#device.queue.writeBuffer(places, 0, data, 0, tiles.length * 64);
    if (!this.#globeCoverPipeline) {
      const module = this.#device.createShaderModule({ code: GLOBE_COVER });
      this.#globeCoverPipeline = this.#device.createRenderPipeline({
        layout: this.#device.createPipelineLayout({ bindGroupLayouts: [this.#pipelines.fill.getBindGroupLayout(0)] }),
        vertex: { module }, fragment: { module, targets: [{ format: 'r16uint' }] },
      });
    }
    pass.setPipeline(this.#globeCoverPipeline);
    const bind = mask.globeBind ??= this.#viewGroup(places, this.#noCover);
    tiles.forEach(([, , globe], i) => {
      this.#bindView(pass, bind, i);
      pass.draw(cellCorners(globe!));
    });
  }

  /** Add up the kernels before each heatmap. The key is the heatmap's index. */
  #heat(encoder: GPUCommandEncoder, draws: Header['draws'], views: GPUBindGroup, width: number, height: number, parts: Region[], part: number) {
    const out = new Map<number, Image>();
    const { map, pixelRatio } = this.#shown!.header;
    const start = part * draws.length;
    const count = draws.filter(d => d.kind === 'heatmap').length;
    let first = 0;
    draws.forEach(({ kind }, i) => {
      if (kind !== 'heatmap') {
        if (kind !== 'kernel') first = i + 1;
        return;
      }
      const size: [number, number] = [Math.floor(width / 4), Math.floor(height / 4)];
      const slot = part * count + out.size;
      let image = this.#densities[slot];
      if (image?.texture.width !== size[0] || image.texture.height !== size[1]) {
        image?.texture.destroy();
        const texture = this.#device.createTexture({ size, format: 'r16float',
          usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING });
        image = this.#densities[slot] = { texture, view: texture.createView(),
          kernels: new Set(), spanMesh: 0 };
      }
      // Even with unchanged buffers, uniforms, piece ranges and the order
      // of the additions affect the sum. Include the full viewport before truncation.
      const kernels = draws.slice(first, i);
      const inputs = [width, height, pixelRatio, parts[part], map?.margin, kernels, draws[i]];
      out.set(i, image);
      first = i + 1;
      if (sameInputs(image.inputs, inputs)) return;
      const { mesh, spans } = draws[i]!;
      image.inputs = inputs;
      image.kernels = new Set(kernels.map(k => k.mesh));
      image.spanMesh = mesh;
      this.densityPasses++;
      const pass = encoder.beginRenderPass({ colorAttachments: [
        { view: image.view, clearValue: [0, 0, 0, 0], loadOp: 'clear', storeOp: 'store' }] });
      pass.setPipeline(this.#pipelines.kernel);
      for (let j = i - kernels.length; j < i; j++) {
        const mesh = this.#meshes.get(draws[j]!.mesh)!;
        this.#bindView(pass, views, start + j);
        pass.setBindGroup(1, mesh.binds.kernel ??= this.#bind('kernel', mesh.buffers));
        pass.setVertexBuffer(0, mesh.buffers.vertex!);
        for (const [first, count] of draws[j]!.pieces) pass.draw(draws[j]!.globe ? KERNEL : 6, count, 0, first);
      }
      if (spans) {
        pass.setPipeline(this.#heatSpans);
        this.#bindView(pass, views, start + i);
        pass.setVertexBuffer(0, this.#meshes.get(mesh)!.buffers.vertex!, SPAN_OFFSET);
        for (const [first, count] of draws[i]!.pieces) pass.draw(6, count, 0, first);
      }
      pass.end();
    });
    for (const { texture } of this.#densities.splice(parts.length * count)) texture.destroy();
    return out;
  }

  #coverPass() {
    const module = this.#device.createShaderModule({ code: COVER });
    return this.#device.createRenderPipeline({
      layout: 'auto',
      vertex: { module, buffers: [{ arrayStride: 12, attributes: [
        { shaderLocation: 0, offset: 0, format: 'float32x2' }, { shaderLocation: 1, offset: 8, format: 'float32' }] }] },
      fragment: { module, targets: [{ format: 'r16uint' }] },
    });
  }

  #viewGroup(buffer: GPUBuffer, cover: GPUTextureView) {
    return this.#device.createBindGroup({
      layout: this.#pipelines.fill.getBindGroupLayout(0),
      entries: [{ binding: 0, resource: { buffer, size: 256 } }, { binding: 1, resource: cover }],
    });
  }

  #view(count: number) {
    const size = Math.max(count, 16) * 256;
    if (!this.#views || this.#views.buffer.size < size) {
      this.#views?.buffer.destroy();
      const buffer = this.#device.createBuffer({ size, usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST });
      this.#views = {
        buffer,
        bind: this.#viewGroup(buffer, this.#noCover),
      };
    }
    return this.#views;
  }
}
