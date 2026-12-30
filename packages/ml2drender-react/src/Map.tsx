import {
  attachMapCanvas, createOverlayCollector,
  type MapCanvasProjection, type MapCanvasSession, type MapSnapshot, type SubmitOutcome, type View, type ViewportSize,
} from '@ml2drender/wasm';
import { createBrowserSession, type BrowserSession } from '@ml2drender/wasm/browser';
import { useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type ReactNode } from 'react';
import { flushSync } from 'react-dom';
import { createPresentedStore, MapContext, type MapContextValue } from './context.ts';

/** The camera an application owns. `<Map>` adds the measured size. */
export type Camera = Pick<View, 'center' | 'zoom' | 'bearing'>;

export interface MapProps extends Omit<MapSnapshot, 'view' | 'overlays'> {
  view: Camera;
  /** Camera projection for gestures and motion. Give the style the same `projection`. Default `'mercator'`. */
  projection?: MapCanvasProjection;
  /** Omit to disable gestures, which is decided when the map mounts. Apply the view synchronously with `setState`: it is flushed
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

type Declaration = Omit<MapSnapshot, 'view'>;

function sameEntries(a: object | undefined, b: object | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  const left = Object.entries(a), right = b as Record<string, unknown>;
  return left.length === Object.keys(b).length && left.every(([key, value]) => Object.hasOwn(b, key) && right[key] === value);
}

/** Whether only the view can differ. Small records are often written inline in JSX, so compare their entries. */
function sameDeclaration(a: Declaration, b: Declaration): boolean {
  return a.style === b.style && a.overlays === b.overlays && a.featureState === b.featureState
    && sameEntries(a.sourceVersions, b.sourceVersions) && sameEntries(a.slots, b.slots)
    && sameEntries(a.images, b.images) && sameEntries(a.globalState, b.globalState);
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
        <canvas ref={canvas} tabIndex={props.onViewChange && 0}
          style={{
            display: 'block', width: '100%', height: '100%', touchAction: props.onViewChange && 'none', ...props.canvasStyle,
          }} />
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
    // The last declaration sent. While it stays the same, a camera update never reads the sources.
    let declared: Declaration | undefined;
    let accepted = false;
    const fullView = (): View | undefined => {
      if (!size) return undefined;
      const { center, zoom, bearing } = props().view;
      return { center, zoom, bearing, ...size };
    };

    const current = submit = () => {
      const view = fullView();
      if (!view) return;
      const { style, sourceVersions, slots, images, globalState, featureState } = props();
      const next = { style, sourceVersions, slots, images, globalState, featureState, overlays: collector.getSnapshot() };
      const submission = declared && sameDeclaration(declared, next)
        ? session.submitView(view)
        : session.submit({ ...next, view });
      declared = next;
      void submission.then(outcome => {
        if (outcome.status === 'applied') accepted = true;
        // Without a valid declaration to move, report what is wrong with this one again.
        else if (outcome.status === 'rejected' && !accepted) declared = undefined;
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
      projection: () => props().projection ?? 'mercator',
      getView: fullView,
      onViewChange: props().onViewChange && (({ center, zoom, bearing }) => {
        // Without the flush, a second event in the same frame starts from the old view.
        flushSync(() => props().onViewChange?.({ center, zoom, bearing }));
      }),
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
