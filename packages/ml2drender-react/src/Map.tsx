import {
  attachMapCanvas, createOverlayCollector,
  type MapCanvasSession, type MapSnapshot, type SubmitOutcome, type View, type ViewportSize,
} from '@ml2drender/wasm';
import { createBrowserSession, type BrowserSession } from '@ml2drender/wasm/browser';
import { useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type ReactNode } from 'react';
import { flushSync } from 'react-dom';
import { createPresentedStore, MapContext, type MapContextValue } from './context.ts';

/** The camera an application owns. `<Map>` adds the measured size. */
export type Camera = Pick<View, 'center' | 'zoom' | 'bearing'>;

export interface MapProps extends Omit<MapSnapshot, 'view' | 'overlays'> {
  view: Camera;
  /** Omit to disable gestures. Apply the view synchronously with `setState`: it is flushed
   * before the next input event, so successive gestures build on each other. */
  onViewChange?: (view: Camera) => void;
  /** Receives every settled submission. By default a rejection is logged. */
  onSubmit?: (outcome: SubmitOutcome) => void;
  /** Read once per mount. StrictMode mounts twice, so return a new session from each call.
   * Inputs from React are immutable. Enable `immutable` to benefit from it. */
  createSession?: () => BrowserSession;
  className?: string;
  canvasStyle?: CSSProperties;
  children?: ReactNode;
}

/** A failed download is only requested again by a later draw, which a map at rest never makes. */
const LOADING_REDRAW_MS = 5000;

const defaultSession = () => createBrowserSession({ immutable: true });

function logRejection(outcome: SubmitOutcome) {
  if (outcome.status === 'rejected') console.error('Map update rejected', outcome.diagnostics);
}

export function Map(props: MapProps) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const latest = useRef(props);
  // Never disposed: StrictMode and <Activity> keep this state while they rerun effects.
  const [host] = useState(() => createHost());

  // Runs after the layout effects of the <Overlay>s in the same commit.
  useLayoutEffect(() => {
    latest.current = props;
    host.schedule();
  });

  // A passive effect, unlike a layout effect, survives a Suspense boundary hiding the map again.
  useEffect(() => host.mount(canvas.current!, () => latest.current), [host]);

  return (
    <MapContext value={host.context}>
      <div className={props.className} style={{ position: 'relative', overflow: 'hidden' }}>
        <canvas ref={canvas} tabIndex={0}
          style={{ display: 'block', width: '100%', height: '100%', touchAction: 'none', ...props.canvasStyle }} />
        {props.children}
      </div>
    </MapContext>
  );
}

function createHost() {
  const collector = createOverlayCollector();
  const presented = createPresentedStore();
  const context: MapContextValue = { collector, presented };
  let submit: (() => void) | undefined;
  let scheduled = false;

  /** Collect the base style, view and overlays of one React commit into one submission. */
  function schedule() {
    if (scheduled) return;
    scheduled = true;
    queueMicrotask(() => {
      scheduled = false;
      submit?.();
    });
  }

  function mount(canvas: HTMLCanvasElement, props: () => MapProps) {
    const session = (props().createSession ?? defaultSession)();
    let size: ViewportSize | undefined;
    const fullView = (): View | undefined => {
      if (!size) return undefined;
      const { center, zoom, bearing } = props().view;
      return { center, zoom, bearing, ...size };
    };

    const current = submit = () => {
      const view = fullView();
      if (!view) return;
      const { style, sourceVersions, slots, images, globalState, featureState } = props();
      void session.submit({
        style, sourceVersions, slots, images, globalState, featureState, overlays: collector.getSnapshot(), view,
      }).then(outcome => {
        if (outcome.status !== 'disposed') (props().onSubmit ?? logRejection)(outcome);
      });
    };

    let retry: ReturnType<typeof setTimeout> | undefined;
    const drawn: MapCanvasSession = {
      ...session,
      async render(nowMs, hints) {
        clearTimeout(retry);
        const frame = await session.render(nowMs, hints);
        clearTimeout(retry);
        if (frame?.isLoading && submit === current) retry = setTimeout(() => controller.scheduleDraw(), LOADING_REDRAW_MS);
        return frame;
      },
    };
    const controller = attachMapCanvas(drawn, canvas, {
      getView: fullView,
      onViewChange({ center, zoom, bearing }) {
        // Without the flush, a second event in the same frame starts from the old view.
        flushSync(() => props().onViewChange?.({ center, zoom, bearing }));
      },
      onResize(next) {
        size = next;
        schedule();
      },
    });
    const disconnect = presented.connect(session);
    const unsubscribe = collector.subscribe(schedule);

    return () => {
      submit = undefined;
      clearTimeout(retry);
      unsubscribe();
      disconnect();
      controller.dispose();
      session.dispose();
    };
  }

  return { context, schedule, mount };
}
