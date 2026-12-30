// What this app needs and `<Map>` does not offer yet: camera flights, clicks, hover and retries.
import { createMercatorMotion, type RenderedFeature, type View } from '@ml2drender/wasm';
import { createBrowserSession, type BrowserSession } from '@ml2drender/wasm/browser';

type Camera = Pick<View, 'center' | 'zoom' | 'bearing'>;

export function createHost(options: { onError: (error: unknown) => void }) {
  let session: BrowserSession | undefined;
  const motion = createMercatorMotion();
  let frame = 0;
  return {
    createSession() {
      // StrictMode calls this twice. The later session is the one that stays.
      return session = createBrowserSession({
        immutable: true, queryable: true, overlayErrorPolicy: 'retain-last-valid', onError: options.onError,
      });
    },
    presented: () => session?.presented.getSnapshot(),
    subscribe: (listener: () => void) => session?.presented.subscribe(listener) ?? (() => {}),
    retry: () => { void session?.retryFailed(); },
    stopFlight() {
      motion.cancel();
      cancelAnimationFrame(frame);
    },
    flyTo(target: { center: readonly [number, number]; zoom?: number }, move: (camera: Camera) => void) {
      const view = session?.presented.getSnapshot()?.view;
      if (!view) return;
      cancelAnimationFrame(frame);
      const flight = motion.flyTo(view, target, performance.now());
      const step = (now: number) => {
        const sample = flight.sample(now);
        if (!sample) return;
        const { center, zoom, bearing } = sample.view;
        move({ center, zoom, bearing });
        if (!sample.done) frame = requestAnimationFrame(step);
      };
      frame = requestAnimationFrame(step);
    },
  };
}
export type Host = ReturnType<typeof createHost>;

const layers = [
  { scope: 'places', id: 'points' }, { scope: 'places', id: 'clusters' }, 'building',
];

/** Report the feature under the pointer and clicks that are not drags. */
export function bindPicking(stage: HTMLElement, host: Host, on: {
  hover(feature: RenderedFeature | undefined): void;
  click(feature: RenderedFeature | undefined): void;
}): () => void {
  let pointer: readonly [number, number] | undefined, down: readonly [number, number] | undefined;
  let busy = false, stale = false;
  const onMap = (event: MouseEvent) => event.target instanceof HTMLCanvasElement;
  const at = (event: MouseEvent) => [event.offsetX, event.offsetY] as const;
  async function pick(point: readonly [number, number]): Promise<RenderedFeature | undefined> {
    const { features } = await host.presented()!.queryRenderedFeatures(point, { layers });
    return features[0];
  }
  async function hover() {
    if (busy) { stale = true; return; }
    busy = true;
    do {
      stale = false;
      try {
        on.hover(pointer && await pick(pointer));
      } catch { /* The frame was replaced. The next one asks again. */ }
    } while (stale);
    busy = false;
  }
  const move = (event: PointerEvent) => {
    pointer = onMap(event) && !event.buttons ? at(event) : undefined;
    void hover();
  };
  const leave = () => { pointer = undefined; void hover(); };
  const press = (event: PointerEvent) => { down = onMap(event) ? at(event) : undefined; };
  const click = async (event: MouseEvent) => {
    const point = at(event);
    if (!onMap(event) || !down || Math.hypot(point[0] - down[0], point[1] - down[1]) > 3) return;
    on.click(await pick(point));
  };
  stage.addEventListener('pointermove', move);
  stage.addEventListener('pointerleave', leave);
  stage.addEventListener('pointerdown', press);
  stage.addEventListener('click', click);
  const unsubscribe = host.subscribe(() => void hover());
  return () => {
    unsubscribe();
    stage.removeEventListener('pointermove', move);
    stage.removeEventListener('pointerleave', leave);
    stage.removeEventListener('pointerdown', press);
    stage.removeEventListener('click', click);
  };
}
