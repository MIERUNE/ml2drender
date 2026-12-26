import type { Crs, View } from '@ml2drender/wasm';
import type { Map as MapLibreMap } from 'maplibre-gl';
import type { TileWorker } from './worker-client';

/** What to draw instead of the map's own camera. */
export interface Frame { crs?: Crs; center?: [number, number]; zoom?: number }

/** Present the basemap and GeoJSON together. GL JS handles navigation and hit testing. */
export function continuousView(
  map: MapLibreMap, worker: TileWorker, current: () => Frame, pixelRatio: number,
  record: (renderMs: number, started: number) => void, status: (message: string) => void,
  fail: (error: unknown) => void,
) {
  const canvas = document.createElement('canvas');
  canvas.style.cssText = 'position:absolute;left:0;top:0;pointer-events:none';
  const presenter = canvas.getContext('bitmaprenderer');
  const ctx = presenter ? null : canvas.getContext('2d');
  map.getCanvas().before(canvas);
  const controller = new AbortController();
  const { signal } = controller;
  let displayed: View | undefined;
  let displayedCrs: string | undefined;
  let pending = false;
  let busy = false;
  let fading = false;
  let loading = false;
  let dirty = false;
  let animation = 0;

  // Sample the newest camera only when the previous render has finished.
  function schedule() {
    if (animation) cancelAnimationFrame(animation);
    animation = 0;
    if (pending) return;
    pending = true;
    // GL JS already animates on animation frames. Coalesce synchronous camera
    // events without making the worker wait for the next refresh.
    if (!busy) queueMicrotask(draw);
  }

  async function draw() {
    if (signal.aborted) return;
    pending = false;
    // Keep the previous frame at its original
    // scale until the next one is ready, including while zooming.
    const { clientWidth: width, clientHeight: height } = map.getCanvas();
    if (!width || !height) return;
    const { crs, center = map.getCenter().toArray(), zoom = map.getZoom() } = current();
    const view: View = {
      center, zoom, bearing: map.getBearing(), width, height, pixelRatio,
    };
    if (!dirty && !fading && displayed && displayedCrs === crs?.name && displayed.zoom === zoom && displayed.bearing === view.bearing &&
        displayed.width === width && displayed.height === height &&
        displayed.center[0] === view.center[0] && displayed.center[1] === view.center[1]) {
      if (!loading && !map.isMoving()) status(`Done · zoom ${zoom.toFixed(2)}`);
      return;
    }
    dirty = false;
    busy = true;
    status(`Rendering view · zoom ${zoom.toFixed(2)}`);
    const started = performance.now();
    try {
      const { bitmap, renderMs, loading: incomplete, fading: more } = await worker.renderView(view, crs, signal);
      try {
        if (signal.aborted) return;
        if (canvas.width !== bitmap.width) canvas.width = bitmap.width;
        if (canvas.height !== bitmap.height) canvas.height = bitmap.height;
        canvas.style.width = `${width}px`;
        canvas.style.height = `${height}px`;
        if (presenter) presenter.transferFromImageBitmap(bitmap);
        else {
          ctx!.globalCompositeOperation = 'copy';
          ctx!.drawImage(bitmap, 0, 0);
        }
      } finally {
        bitmap.close();
      }
      displayed = view;
      displayedCrs = crs?.name;
      fading = !!more;
      loading = !!incomplete;
      record(renderMs, started);
      if (!pending && !animation && fading) animation = requestAnimationFrame(schedule);
      else if (!pending && loading) status(`Loading · zoom ${zoom.toFixed(2)}`);
      else if (!pending && !animation && !map.isMoving()) status(`Done · zoom ${zoom.toFixed(2)}`);
    } catch (error) {
      if (!signal.aborted) fail(error);
    } finally {
      busy = false;
      // A move already supplied a newer camera. Don't wait another display frame.
      if (pending && !signal.aborted) void draw();
    }
  }

  worker.onInvalidate = () => {
    dirty = true;
    if (!animation) animation = requestAnimationFrame(schedule);
  };
  map.on('move', schedule);
  map.on('moveend', schedule);
  map.on('resize', schedule);
  map.on('style.load', schedule);
  if (map.isStyleLoaded()) schedule();
  return () => {
    worker.onInvalidate = undefined;
    controller.abort();
    if (animation) cancelAnimationFrame(animation);
    map.off('move', schedule);
    map.off('moveend', schedule);
    map.off('resize', schedule);
    map.off('style.load', schedule);
    canvas.remove();
  };
}
