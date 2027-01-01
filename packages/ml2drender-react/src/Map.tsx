import {
  createOverlayCollector, type MapCanvasController, type MapCanvasProjection,
  type MapPickingOptions, type MapPointerEvent, type MapSnapshot, type SubmitOutcome, type View, type ViewportSize,
} from '@ml2drender/wasm';
import {
  createBrowserSession, createInvalidLog, mountFrameworkMapHost, sameCrs,
  type BrowserSession, type BrowserSessionOptions,
} from '@ml2drender/wasm/browser';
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

const defaultSession = ({ onClick, onHover, sessionOptions }: MapProps) => createBrowserSession({
  immutable: true, queryable: !!(onClick || onHover), overlayErrorPolicy: 'retain-last-valid', ...sessionOptions,
});

type Declaration = Omit<MapSnapshot, 'view'>;

/** Whether only the view can differ. Small records are often written inline in JSX, so compare their entries. */
function sameDeclaration(a: Declaration, b: Declaration): boolean {
  return a.style === b.style && sameCrs(a.crs, b.crs) && a.overlays === b.overlays && a.featureState === b.featureState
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

    const mounted = mountFrameworkMapHost({
      canvas,
      session: own,
      collector,
      connectPresented: target => presented.connect(target),
      interactive,
      initialCrs: props().crs !== undefined,
      projection: () => props().projection ?? 'mercator',
      getView: fullView,
      onViewChange({ center, zoom, bearing }) {
        // Without the flush, a second event in the same frame starts from the old view.
        flushSync(() => props().onViewChange?.({ center, zoom, bearing }));
      },
      onResize(next) {
        size = next;
        schedule();
      },
      onCollectorChange: schedule,
      pickLayers: () => props().pickLayers,
      onClick: () => props().onClick,
      onHover: () => props().onHover,
      onError: () => props().sessionOptions?.onError,
    });
    controller = mounted.controller;

    submit = () => {
      const view = fullView();
      if (!view) return;
      const { style, crs, sourceVersions, slots, images, globalState, featureState } = props();
      const next: Declaration = { style, crs, sourceVersions, slots, images, globalState, featureState, overlays: collector.getSnapshot() };
      const crsChanged = declared !== undefined ? !sameCrs(declared.crs, next.crs) : (!accepted && next.crs !== undefined);
      if (crsChanged) mounted.markCrsChanged();
      const unchangedDeclaration = declared !== undefined && sameDeclaration(declared, next);
      if (unchangedDeclaration && submittedView && sameView(submittedView, view)) return;
      const submission = unchangedDeclaration
        ? own.submitView(view)
        : own.submit({ ...next, view });
      mounted.trackSubmission(submission);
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

    return () => {
      submit = undefined;
      session = undefined;
      controller = undefined;
      mounted.dispose();
    };
  }

  return { context, schedule, mount };
}
