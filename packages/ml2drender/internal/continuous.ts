// A renderer that draws one changing camera frame by frame. Applications use `createMapSession` for that.
// The demo needs to read styles leniently, as `MapRenderer` does, and to draw on WebGPU. Benchmarks and tests
// use it to reach the frames under a session. The package does not contain or export this file.
import { BaseMapRenderer, coreBox, coreView, type Crs, projectedGrid, renderedImage, type StyleSpecification, type View } from '../src/api.ts';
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

  /** Command stream for the WebGPU demo, requiring a prototype Wasm build. */
  gpuFrame(view: View, signal: AbortSignal, crs?: Crs) {
    if (!crs) return this.backend.gpuFrame(coreView(view, false), signal);
    const { projjson, cameraBox } = projectedGrid(this.backend, crs);
    return this.backend.gpuFrame(coreBox(projjson, cameraBox(view)), signal);
  }

  /** Use the logical view for unsupported cameras or older Wasm builds. */
  async renderPixelPan(view: View, pan: PixelPan, signal?: AbortSignal) {
    const sample = coreView(view, false);
    const { origin: [lng, lat], dx, dy } = pan;
    if (sample.bearing || sample.margin || !Number.isFinite(lng) || !Number.isFinite(lat)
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
