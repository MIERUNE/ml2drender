// A renderer that draws one changing camera frame by frame. Applications use `createMapSession` for that.
// The demo needs to read styles leniently, as `MapRenderer` does, and to draw on WebGPU. Benchmarks and tests
// use it to reach the frames under a session. The package does not contain or export this file.
import { BaseMapRenderer, coreBox, coreState, type CoreView, coreView, type Crs, projectedGrid, renderedImage, type RenderOptions, type StyleSpecification, type View } from '../src/api.ts';
import { createBackend } from '../src/create-backend.ts';
import type { InitOptions } from '../src/index.ts';
import type { WasmBackend } from '../src/wasm-backend.ts';
import type { PixelPan } from '../src/wasm-bridge.ts';

export interface ContinuousOptions extends InitOptions {
  /** Fade text and icons between sequential non-tiled views over this many milliseconds.
   * Default: 0 (static). Requires a positive cache TTL. Render again while `isFading` is true. */
  symbolFadeDuration?: number;
  /** Draw non-tiled views with what has loaded. Redraw on notification to pick up loaded resources or
   * receive a background error. Glyphs that arrive close together share a notification. Panning away
   * silences pending tiles unless they overlap a gap at another zoom.
   * A failed download is requested again after a delay that grows from 1 second to 1 minute,
   * with a notification when it is time to draw again.
   * Requires retained tiles and a positive TTL. Use one renderer per camera and draw sequentially. */
  onInvalidate?: () => void;
  /** Receive failed background downloads immediately instead of from the next `renderView()` call. */
  onError?: (error: unknown) => void;
}

/** A camera that can also roll, which `View` does not offer yet. */
export interface RolledView extends View {
  /** Degrees that the screen turns clockwise on the map after the tilt, as in GL JS. */
  roll?: number;
}

function rolledView(view: RolledView): CoreView {
  const { roll = 0 } = view;
  if (!Number.isFinite(roll)) throw new RangeError('roll must be finite');
  return { ...coreView(view, false), roll };
}

export class ContinuousRenderer extends BaseMapRenderer {
  /** Its WASM instance, which tests read. */
  private readonly backend: WasmBackend;

  private constructor(backend: WasmBackend) {
    super(backend);
    this.backend = backend;
  }

  /** Whether the last completed view needs another render to advance symbol or raster fades. */
  get isFading(): boolean { return this.backend.isFading; }

  /** Whether the last rendered view was missing resources. */
  get isLoading(): boolean { return this.backend.isLoading; }

  override async renderView(view: RolledView, options?: RenderOptions) {
    if (view.roll === undefined) return super.renderView(view, options);
    const input = rolledView(view);
    return renderedImage(this.backend, input, await this.backend.render(input, coreState(options), options?.signal));
  }

  /** Command stream for the WebGPU demo, requiring a prototype Wasm build. */
  gpuFrame(view: RolledView, signal: AbortSignal, crs?: Crs) {
    if (!crs) return this.backend.gpuFrame(rolledView(view), signal);
    const { projjson, cameraBox } = projectedGrid(this.backend, crs);
    return this.backend.gpuFrame(coreBox(projjson, cameraBox(view)), signal);
  }

  /** Use the logical view for unsupported cameras or older Wasm builds. */
  async renderPixelPan(view: RolledView, pan: PixelPan, signal?: AbortSignal) {
    const sample = rolledView(view);
    const { origin: [lng, lat], dx, dy } = pan;
    if (sample.bearing || sample.pitch || sample.roll || sample.margin || !Number.isFinite(lng) || !Number.isFinite(lat)
        || dx !== (dx | 0) || dy !== (dy | 0)) return this.renderView(view, { signal });
    // Snapshot the anchor too. Other draws may use the same instance between resource arrivals.
    const input = { ...sample, pan: { origin: [lng, lat] as View['center'], dx, dy } };
    return renderedImage(this.backend, input, await this.backend.render(input, undefined, signal));
  }

  static async init(
    style: StyleSpecification, { symbolFadeDuration, onInvalidate, onError, ...options }: ContinuousOptions = {},
  ): Promise<ContinuousRenderer> {
    return new ContinuousRenderer(await createBackend(style, options, { symbolFadeDuration, onInvalidate, onError }));
  }
}
