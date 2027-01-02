import { projectedStyle } from '@ml2d/render';
import { addProtocol, Map as MapLibreMap, type StyleSpecification } from 'maplibre-gl';
import { continuousView, type Frame } from './continuous.ts';
import type { Camera } from './crs.ts';
import { workerStyleForMode } from './mode.ts';
import type { Crs } from './projections.ts';
import { tileMargin } from './tile-options.ts';
import { GpuError, TileWorker } from './worker-client.ts';

export type Engine = 'continuous' | 'webgpu' | 'tiles' | 'gl';

export interface Report {
  message: string;
  error?: boolean;
  skipped?: string[];
  /** Why a download failed, until everything the view needs has arrived. */
  missing?: string;
  /** The first complete picture since the pane was last set up. */
  loadedMs?: number;
  frameMs?: number;
}

const TILE_SIZE = matchMedia('(pointer: coarse)').matches ? 256 : 512;
/** The steepest camera of ml2drender, and of GL JS. */
export const MAX_PITCH = 85;
const PIXEL_RATIO = Math.min(devicePixelRatio, 2);
/** What both sides share. */
export interface SharedView {
  /** Draw Chinese, Japanese and Korean characters with the device's fonts. */
  localFonts: boolean;
  /** Load glyphs while other tiles are still loading. */
  overlapGlyphs: boolean;
  globe: boolean;
  /** The other map can drive the camera in the comparison view. */
  peer: MapLibreMap;
  onGpuFailure: (error: GpuError) => void;
  /** The flat map's CRS, or undefined for Web Mercator. */
  crs?: Crs;
  /** The camera for a map that changes its projection. */
  camera: () => Camera;
}

const empty = (): StyleSpecification => ({ version: 8, sources: {}, layers: [] });

/** One side of the comparison: a GL JS map for navigation, and whatever draws the picture. */
export class Pane {
  readonly map: MapLibreMap;
  /** The projection the camera is in. Undefined while it changes. */
  projection?: string;
  /** Receives each new picture, which may only last until the end of the call. */
  onPicture?: (picture: HTMLCanvasElement) => void;
  private crs?: Crs;
  /** Drawn while the parameters of the projection change, until the map has the new one. */
  private override?: Frame;
  private readonly worker = new TileWorker(2);
  private readonly scheme: string;
  private readonly wasm: Promise<WebAssembly.Module>;
  private readonly report: (report: Report) => void;
  private revision = 0;
  private started = 0;
  private loadedMs?: number;
  private frames: number[] = [];
  private stop?: () => void;
  private margin = 0;
  private skipped?: string[];
  private missing?: string;

  constructor(name: string, container: HTMLElement, wasm: Promise<WebAssembly.Module>, report: (report: Report) => void) {
    this.scheme = `ml2d-${name}`;
    this.wasm = wasm;
    this.report = report;
    this.worker.onDownloadError = message => {
      this.missing = message;
      this.update('Loading');
    };
    wasm.then(module => this.worker.setModule(module), () => {});
    this.map = new MapLibreMap({
      container, style: empty(), minZoom: 0, maxZoom: 22, maxPitch: 0, rollEnabled: true,
      attributionControl: false, fadeDuration: matchMedia('(prefers-reduced-motion: reduce)').matches ? 0 : 180,
    });
    this.allowTurns(false);
    this.map.on('error', ({ error }) => { if (!(error instanceof Error && error.name === 'AbortError')) this.fail(error); });
    this.map.on('render', () => { if (!this.stop) this.onPicture?.(this.map.getCanvas()); });
    this.map.on('idle', () => { if (this.started && !this.stop) this.done(); });
    addProtocol(this.scheme, async (request, { signal }) => {
      const [revision, z, x, y] = request.url.split('://')[1].split('/').map(Number);
      if (revision !== this.revision) throw new DOMException('Style changed', 'AbortError');
      const { bitmap, renderMs } = await this.worker.render(
        { z, x, y, tileSize: TILE_SIZE, pixelRatio: PIXEL_RATIO, margin: this.margin }, this.rendererCrs(), signal);
      this.frame(renderMs);
      return { data: bitmap };
    });
    // GL JS draws vector and raster tiles only on their own grid. ml2drender reprojects them for it.
    addProtocol(`${this.scheme}-source`, async (request, { signal }) => {
      const [revision, z, x, y, source] = request.url.split('://')[1].split('/');
      if (Number(revision) !== this.revision) throw new DOMException('Style changed', 'AbortError');
      const { data } = await this.worker.getTile(
        { source: decodeURIComponent(source), z: Number(z), x: Number(x), y: Number(y) }, this.rendererCrs()!, signal);
      return { data };
    });
  }

  /** ml2drender draws maps in a CRS only from above and with the grid upright, so GL JS must not turn them. */
  private allowTurns(allowed: boolean) {
    const { map } = this;
    map.setMaxPitch(allowed ? MAX_PITCH : 0);
    map.dragRotate[allowed ? 'enable' : 'disable']();
    map.touchPitch[allowed ? 'enable' : 'disable']();
    for (const gesture of [map.touchZoomRotate, map.keyboard]) gesture[allowed ? 'enableRotation' : 'disableRotation']();
    if (!allowed) map.jumpTo({ bearing: 0, pitch: 0, roll: 0 });
  }

  /** Reports the current picture again. */
  repeatPicture() {
    if (this.stop) this.onPicture?.(this.frameCanvas());
    else this.map.triggerRepaint();
  }

  /** `continuousView` puts its canvas right before the map's. */
  private frameCanvas() {
    return this.map.getCanvas().previousElementSibling as HTMLCanvasElement;
  }

  private rendererCrs(crs = this.crs) {
    return crs && { name: crs.name, projjson: crs.definition, tileMatrixSet: { origin: crs.origin, extentAtZoom0: crs.extent } };
  }

  /** Sets the style, and moves the camera along when the projection changes. */
  private setStyle(style: StyleSpecification, camera: () => Camera, options = {}) {
    const { type } = style.projection as { type: string };
    if (this.projection !== type) {
      const { revision } = this;
      this.projection = undefined;
      const { lng, lat } = camera();
      this.allowTurns(!this.crs);
      // GL JS cannot take a camera to a CRS that has no point for its center. Go there in Web Mercator first.
      if (this.map.style?._loaded) this.map.setProjection({ type: 'mercator' });
      this.map.jumpTo({ center: [lng, lat] });
      this.map.once('style.load', () => {
        if (revision !== this.revision) return;
        const { zoom, lng, lat, bearing = 0, pitch = 0, roll = 0 } = camera();
        this.map.jumpTo({ center: [lng, lat], zoom, bearing, pitch, roll });
        this.projection = type;
        this.override = undefined;
        this.worker.onInvalidate?.();
      });
    }
    this.map.setStyle(style, { diff: false, ...options });
  }

  /** Draws the camera in `crs` right away. Only for whole frames, not for tiles: false if it cannot. */
  preview(crs: Crs, { lng, lat, zoom }: Camera): boolean {
    if (!this.stop) return false;
    this.override = { crs: this.rendererCrs(crs), center: [lng, lat], zoom };
    this.worker.onInvalidate?.();
    return true;
  }

  /** Like `preview`, and moves the map to `crs`, which must be registered. Keeps everything loaded. */
  adopt(crs: Crs, camera: () => Camera): boolean {
    if (!this.preview(crs, camera())) return false;
    this.crs = crs;
    this.setStyle({ ...empty(), projection: { type: crs.name } }, camera);
    return true;
  }

  private fail(error: unknown) {
    this.report({ message: error instanceof Error ? error.message : String(error), error: true });
  }

  private done() {
    this.loadedMs ??= performance.now() - this.started;
    this.missing = undefined;
    this.update('Ready');
  }

  private frame(ms: number) {
    this.frames.push(ms);
    if (this.frames.length > 60) this.frames.shift();
    this.update('Drawing');
  }

  private update(message: string) {
    const sorted = [...this.frames].sort((a, b) => a - b);
    this.report({ message, skipped: this.skipped, missing: this.missing, loadedMs: this.loadedMs, frameMs: sorted[sorted.length >> 1] });
  }

  clear() {
    this.revision++;
    this.worker.clear();
    this.stop?.();
    this.stop = undefined;
    this.started = 0;
    this.projection = undefined;
    this.map.setStyle(empty(), { diff: false });
  }

  async show(source: StyleSpecification, engine: Engine, { globe, crs, camera, localFonts, overlapGlyphs, peer, onGpuFailure }: SharedView) {
    const revision = ++this.revision;
    const fail = (error: unknown) => {
      if (revision !== this.revision) return;
      if (error instanceof GpuError) onGpuFailure(error);
      else this.fail(error);
    };
    this.stop?.();
    this.stop = undefined;
    this.override = undefined;
    this.frames = [];
    this.skipped = undefined;
    this.missing = undefined;
    this.loadedMs = undefined;
    this.started = 0;
    this.report({ message: 'Loading' });
    const projection = { type: globe ? 'globe' : crs?.name ?? 'mercator' };
    const style = globe ? workerStyleForMode(source, 'globe') : { ...source, projection: { type: 'mercator' } };
    const glyphs = { local: localFonts, overlap: overlapGlyphs };
    try {
      // Only a reprojected GL source goes through the Wasm worker. Native
      // GL sources can start loading while the other pane compiles Wasm.
      const continuous = engine === 'continuous' || engine === 'webgpu';
      if (engine !== 'gl' || crs) {
        this.worker.prepare(continuous);
        await this.wasm;
        if (revision !== this.revision) return;
      }
      const started = performance.now();
      if (engine === 'gl') {
        this.crs = crs;
        if (crs) await this.worker.init(style, false, glyphs);
        else this.worker.clear();
        if (revision !== this.revision) return;
        this.started = started;
        const drawn = crs
          ? projectedStyle(style, crs.name, name => `${this.scheme}-source://${revision}/{z}/{x}/{y}/${encodeURIComponent(name)}`)
          : { ...style, projection: globe ? style.projection : projection };
        this.setStyle(drawn, camera, { localIdeographFontFamily: localFonts ? 'sans-serif' : false });
        return;
      }
      this.margin = tileMargin(style);
      await this.worker.init(style, continuous, glyphs, engine === 'webgpu');
      if (revision !== this.revision) return;
      this.crs = crs;
      this.started = started;
      if (continuous) {
        this.setStyle({ ...empty(), projection }, camera);
        this.stop = continuousView(this.map, this.worker, () => this.override ?? { crs: this.rendererCrs() }, PIXEL_RATIO,
          (ms, _, skipped) => { this.skipped = skipped; this.frame(ms); this.onPicture?.(this.frameCanvas()); },
          message => { if (message.startsWith('Done')) this.done(); }, fail, peer, engine !== 'webgpu');
      } else {
        this.setStyle({
          ...empty(),
          projection,
          sources: { rendered: { type: 'raster', tiles: [`${this.scheme}://${revision}/{z}/{x}/{y}`], tileSize: TILE_SIZE } },
          layers: [{ id: 'rendered', type: 'raster', source: 'rendered', paint: { 'raster-fade-duration': 0 } }],
        }, camera);
      }
    } catch (error) {
      fail(error);
    }
  }
}
