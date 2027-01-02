import type { Crs, View } from '@ml2d/render';
import { MercatorCoordinate, type Map as MapLibreMap } from 'maplibre-gl';
import type { ContinuousView } from './render-worker';
import type { TileWorker } from './worker-client';

/** What to draw instead of the map's own camera. */
export interface Frame { crs?: Crs; center?: [number, number]; zoom?: number }

// The renderer can scroll by whole output pixels. Keep the grid fixed for the
// gesture so slow moves accumulate even when the worker skips intermediate views.
function pixelPan(origin: View['center'], view: View) {
  const scale = 512 * 2 ** view.zoom * (view.pixelRatio ?? 1);
  const from = MercatorCoordinate.fromLngLat(origin);
  const to = MercatorCoordinate.fromLngLat(view.center);
  const dx = Math.round((to.x - from.x) * scale);
  const dy = Math.round((to.y - from.y) * scale);
  return { origin, dx, dy };
}

function samePosition(previous: ContinuousView, next: ContinuousView) {
  if (next.pan) {
    const { origin, dx, dy } = next.pan;
    const last = previous.pan;
    return last ? last.origin === origin && last.dx === dx && last.dy === dy
      : previous.center === origin && dx === 0 && dy === 0;
  }
  // The logical center can be identical to the last input while its pixels were snapped.
  return !previous.pan && previous.center[0] === next.center[0] && previous.center[1] === next.center[1];
}

/** Present the basemap and GeoJSON together. GL JS handles navigation and hit testing. */
export function continuousView(
  map: MapLibreMap, worker: TileWorker, current: () => Frame, pixelRatio: number,
  record: (renderMs: number, started: number, skipped?: string[]) => void, status: (message: string) => void,
  fail: (error: unknown) => void, peer?: MapLibreMap, snapPan = true,
) {
  const canvas = document.createElement('canvas');
  canvas.style.cssText = 'position:absolute;left:0;top:0;pointer-events:none';
  const presenter = canvas.getContext('bitmaprenderer');
  const ctx = presenter ? null : canvas.getContext('2d');
  map.getCanvas().before(canvas);
  const controller = new AbortController();
  const { signal } = controller;
  let displayed: ContinuousView | undefined;
  let displayedCrs: string | undefined;
  let panOrigin: View['center'] | undefined;
  // A synchronized pane receives a jumpTo (including moveend) on every move.
  const moving = () => map.isMoving() || !!peer?.isMoving();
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
    const view: ContinuousView = {
      center, zoom, bearing: map.getBearing(), pitch: map.getPitch(), roll: map.getRoll(), width, height, pixelRatio,
    };
    const previous = displayed;
    const sameViewport = previous && displayedCrs === crs?.name && previous.zoom === zoom &&
      previous.bearing === view.bearing && previous.pitch === view.pitch && previous.roll === view.roll && previous.width === width && previous.height === height;
    if (snapPan && sameViewport && moving() && !crs && !view.bearing && !view.pitch && !view.roll && map.getProjection()?.type === 'mercator') {
      panOrigin ??= previous.center;
      view.pan = pixelPan(panOrigin, view);
    } else {
      // At rest, submit the exact logical center even if it is a fraction of a pixel away.
      panOrigin = undefined;
    }
    if (!dirty && !fading && sameViewport && samePosition(previous, view)) {
      if (!loading && !moving()) status(`Done · zoom ${zoom.toFixed(2)}`);
      return;
    }
    dirty = false;
    busy = true;
    status(`Rendering view · zoom ${zoom.toFixed(2)}`);
    const started = performance.now();
    try {
      const { bitmap, renderMs, loading: incomplete, fading: more, skipped } = await worker.renderView(view, crs, signal);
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
      record(renderMs, started, skipped);
      if (!pending && !animation && fading) animation = requestAnimationFrame(schedule);
      else if (!pending && loading) status(`Loading · zoom ${zoom.toFixed(2)}`);
      else if (!pending && !animation && !moving()) status(`Done · zoom ${zoom.toFixed(2)}`);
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
    schedule();
  };
  map.on('move', schedule);
  map.on('moveend', schedule);
  peer?.on('moveend', schedule);
  map.on('resize', schedule);
  map.on('style.load', schedule);
  if (map.isStyleLoaded()) schedule();
  return () => {
    worker.onInvalidate = undefined;
    controller.abort();
    if (animation) cancelAnimationFrame(animation);
    map.off('move', schedule);
    map.off('moveend', schedule);
    peer?.off('moveend', schedule);
    map.off('resize', schedule);
    map.off('style.load', schedule);
    canvas.remove();
  };
}
