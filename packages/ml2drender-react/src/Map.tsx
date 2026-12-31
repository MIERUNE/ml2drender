import {
  attachMapCanvas, attachMapPicking, createOverlayCollector, type MapCanvasController, type MapCanvasProjection,
  type MapCanvasSession, type MapPickingOptions, type MapPointerEvent, type MapSnapshot, type SubmitOutcome, type View, type ViewportSize,
} from '@ml2drender/wasm';
import { createBrowserSession, type BrowserSession, type BrowserSessionOptions } from '@ml2drender/wasm/browser';
import {
  useEffect, useImperativeHandle, useLayoutEffect, useRef, useState, type CSSProperties, type ReactNode, type Ref,
} from 'react';
import { flushSync } from 'react-dom';
import { createPresentedStore, MapContext, sameEntries, type MapContextValue, type MapHandle } from './context.ts';

/** The camera an application owns. `<Map>` adds the measured size. */
export type Camera = Pick<View, 'center' | 'zoom' | 'bearing'>;

export interface MapProps extends Omit<MapSnapshot, 'view' | 'overlays'> {
  ref?: Ref<MapHandle>;
  view: Camera;
  /** Camera projection for gestures and motion. Give the style the same `projection`. Default `'mercator'`. */
  projection?: MapCanvasProjection;
  /** Omit to disable gestures, which is decided when the map mounts. Apply the view synchronously with `setState`: it is flushed
   * before the next input event, so successive gestures build on each other. */
  onViewChange?: (view: Camera) => void;
  /** Receives every settled submission. By default invalid parts are logged. */
  onSubmit?: (outcome: SubmitOutcome) => void;
  /** A click or tap that was not a drag, with the features there. */
  onClick?: (event: MapPointerEvent) => void;
  /** What the pointer is over. Undefined once it leaves or drags. */
  onHover?: (event: MapPointerEvent | undefined) => void;
  /** Layers that `onClick` and `onHover` look for. Omit for all, or pass `[]` for only the position. */
  pickLayers?: MapPickingOptions['layers'];
  /** Options of the default session, read when the map mounts. `queryable` defaults to whether `onClick` or `onHover`
   * is given, and `overlayErrorPolicy` to `'retain-last-valid'`, so that one overlay cannot stop the others. Inputs
   * from React are immutable, so `immutable` is on */
  sessionOptions?: BrowserSessionOptions;
  /** Create the session yourself instead. Read once per mount. StrictMode mounts twice, so return a new session from each call.
   * Inputs from React are immutable. Enable `immutable` to benefit from it. */
  createSession?: () => BrowserSession;
  className?: string;
  canvasStyle?: CSSProperties;
  children?: ReactNode;
}

/** A failed download is only requested again by a later draw, which a map at rest never makes. */
const LOADING_REDRAW_MS = 5000;

const defaultSession = ({ onClick, onHover, sessionOptions }: MapProps) => createBrowserSession({
  immutable: true, queryable: !!(onClick || onHover), overlayErrorPolicy: 'retain-last-valid', ...sessionOptions,
});

/** Log what is invalid in a declaration once, though each camera update of it reports it again. */
function createInvalidLog(): (outcome: SubmitOutcome) => void {
  let logged = '';
  return outcome => {
    if (!('diagnostics' in outcome)) return;
    const invalid = outcome.status === 'rejected' ? outcome.diagnostics : outcome.diagnostics.filter(({ code }) => code === 'invalid');
    const text = JSON.stringify(invalid);
    if (invalid.length && text !== logged) console.error('Map update has invalid parts', invalid);
    logged = text;
  };
}

type Declaration = Omit<MapSnapshot, 'view'>;

/** Whether only the view can differ. Small records are often written inline in JSX, so compare their entries. */
function sameDeclaration(a: Declaration, b: Declaration): boolean {
  return a.style === b.style && a.overlays === b.overlays && a.featureState === b.featureState
    && sameEntries(a.sourceVersions, b.sourceVersions) && sameEntries(a.slots, b.slots)
    && sameEntries(a.images, b.images) && sameEntries(a.globalState, b.globalState);
}

function sameView(a: View, b: View): boolean {
  return a.center[0] === b.center[0] && a.center[1] === b.center[1]
    && a.zoom === b.zoom && a.bearing === b.bearing
    && a.width === b.width && a.height === b.height && a.pixelRatio === b.pixelRatio;
}

export function Map(props: MapProps) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const latest = useRef(props);
  // Never disposed: StrictMode and <Activity> keep this state while they rerun effects.
  const [host] = useState(() => createHost());
  // Gesture handling is decided when the map mounts, so keep canvas interaction attributes aligned with it.
  const [interactive] = useState(() => Boolean(props.onViewChange));

  useImperativeHandle(props.ref, () => host.context.handle, [host]);
  // Runs after the layout effects of the <Overlay>s in the same commit.
  useLayoutEffect(() => {
    latest.current = props;
    host.schedule();
  });

  // A passive effect, unlike a layout effect, survives a Suspense boundary hiding the map again.
  useEffect(() => host.mount(canvas.current!, () => latest.current, interactive), [host, interactive]);

  return (
    <MapContext value={host.context}>
      <div className={props.className} style={{ position: 'relative', overflow: 'hidden' }}>
        <canvas ref={canvas} tabIndex={interactive ? 0 : undefined}
          style={{
            display: 'block', width: '100%', height: '100%', touchAction: interactive ? 'none' : undefined, ...props.canvasStyle,
          }} />
        {props.children}
      </div>
    </MapContext>
  );
}

function createHost() {
  const collector = createOverlayCollector();
  const presented = createPresentedStore();
  let session: BrowserSession | undefined;
  let controller: MapCanvasController | undefined;
  const handle: MapHandle = {
    flyTo: target => controller?.flyTo(target),
    easeTo: target => controller?.easeTo(target),
    getSession: () => session,
  };
  const context: MapContextValue = { handle, collector, presented };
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

  function mount(canvas: HTMLCanvasElement, props: () => MapProps, interactive: boolean) {
    const own = session = (props().createSession ?? (() => defaultSession(props())))();
    const logInvalid = createInvalidLog();
    let size: ViewportSize | undefined;
    // The last declaration and view sent. Skip redundant submissions on unrelated parent renders.
    let declared: Declaration | undefined;
    let submittedView: View | undefined;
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
      const unchangedDeclaration = declared !== undefined && sameDeclaration(declared, next);
      if (unchangedDeclaration && submittedView && sameView(submittedView, view)) return;
      const submission = unchangedDeclaration
        ? own.submitView(view)
        : own.submit({ ...next, view });
      declared = next;
      submittedView = view;
      void submission.then(outcome => {
        if (outcome.status === 'applied') accepted = true;
        // Without a valid declaration to move, report what is wrong with this one again.
        else if (outcome.status === 'rejected' && !accepted) {
          declared = undefined;
          submittedView = undefined;
        }
        if (outcome.status !== 'disposed') (props().onSubmit ?? logInvalid)(outcome);
      });
    };

    let retry: ReturnType<typeof setTimeout> | undefined;
    const drawn: MapCanvasSession = {
      ...own,
      async render(nowMs, hints) {
        clearTimeout(retry);
        const frame = await own.render(nowMs, hints);
        clearTimeout(retry);
        if (frame?.isLoading && submit === current) retry = setTimeout(() => canvasController.scheduleDraw(), LOADING_REDRAW_MS);
        return frame;
      },
    };
    const canvasController = controller = attachMapCanvas(drawn, canvas, {
      projection: () => props().projection ?? 'mercator',
      getView: fullView,
      onViewChange: interactive
        ? ({ center, zoom, bearing }) => {
            // Without the flush, a second event in the same frame starts from the old view.
            flushSync(() => props().onViewChange?.({ center, zoom, bearing }));
          }
        : undefined,
      onResize(next) {
        size = next;
        schedule();
      },
    });
    const disconnect = presented.connect(own);
    const unsubscribe = collector.subscribe(schedule);
    const detachPicking = attachMapPicking(own, canvas, {
      get layers() { return props().pickLayers; },
      get onClick() { return props().onClick; },
      get onHover() { return props().onHover; },
      get onError() { return props().sessionOptions?.onError; },
    });

    return () => {
      submit = undefined;
      session = undefined;
      controller = undefined;
      clearTimeout(retry);
      unsubscribe();
      disconnect();
      detachPicking();
      canvasController.dispose();
      own.dispose();
    };
  }

  return { context, schedule, mount };
}
