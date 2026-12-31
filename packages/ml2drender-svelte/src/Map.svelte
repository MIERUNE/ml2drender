<script lang="ts">
  import {
    attachMapCanvas, attachMapPicking, createOverlayCollector,
    type MapCanvasController, type MapCanvasSession, type View, type ViewportSize,
  } from '@ml2drender/wasm';
  import { createBrowserSession, type BrowserSession } from '@ml2drender/wasm/browser';
  import { flushSync, untrack } from 'svelte';
  import {
    createInvalidLog, createPresentedState, setMapContext, trackReactive, trackStyle, type MapHandle, type MapProps,
  } from './context.svelte.ts';

  /** A failed download is only requested again by a later draw, which a map at rest never makes. */
  const LOADING_REDRAW_MS = 5000;

  let {
    style,
    view,
    projection = 'mercator',
    sourceVersions,
    slots,
    images,
    globalState,
    featureState,
    onViewChange,
    onSubmit,
    onClick,
    onHover,
    pickLayers,
    sessionOptions,
    createSession,
    class: className,
    canvasStyle = '',
    children,
  }: MapProps = $props();

  const collector = createOverlayCollector();
  const presented = createPresentedState();
  let session: BrowserSession | undefined;
  let controller: MapCanvasController | undefined;

  // Also reachable with `bind:this`.
  export const flyTo: MapHandle['flyTo'] = target => controller?.flyTo(target);
  export const easeTo: MapHandle['easeTo'] = target => controller?.easeTo(target);
  export const getSession: MapHandle['getSession'] = () => session;
  setMapContext({ handle: { flyTo, easeTo, getSession }, collector, presented });

  // Gesture handling is decided when the map mounts, so keep canvas interaction attributes aligned with it.
  const interactive = untrack(() => Boolean(onViewChange));

  let canvasEl: HTMLCanvasElement | undefined = $state();
  let submit: (() => void) | undefined;
  let scheduled = false;
  // Whether anything but the view changed. A camera update then never reads the sources.
  let declare = true;

  /** Coalesce base style, view, and child overlay changes from one Svelte flush into one submission. */
  function schedule(viewOnly = false) {
    if (!viewOnly) declare = true;
    if (scheduled) return;
    scheduled = true;
    queueMicrotask(() => {
      scheduled = false;
      submit?.();
    });
  }

  // Mount session and canvas controller once per canvas lifecycle.
  $effect(() => {
    const canvas = canvasEl;
    if (!canvas) return;
    return untrack(() => {
      const own = session = (createSession ?? (() => createBrowserSession({
        queryable: !!(onClick || onHover), overlayErrorPolicy: 'retain-last-valid', ...sessionOptions,
      })))();
      const logInvalid = createInvalidLog();
      let size: ViewportSize | undefined;
      let accepted = false;
      declare = true;
      const fullView = (): View | undefined => {
        if (!size) return undefined;
        const { center, zoom, bearing } = view;
        return { center: [center[0], center[1]], zoom, bearing, ...size };
      };

      const current = submit = () => {
        const nextView = fullView();
        if (!nextView) return;
        const submission = declare
          ? own.submit({
            style, sourceVersions, slots, images, globalState, featureState,
            overlays: collector.getSnapshot(),
            view: nextView,
          })
          : own.submitView(nextView);
        declare = false;
        void submission.then(outcome => {
          if (outcome.status === 'applied') accepted = true;
          // Without a valid declaration to move, report what is wrong with this one again.
          else if (outcome.status === 'rejected' && !accepted) declare = true;
          if (outcome.status !== 'disposed') (onSubmit ?? logInvalid)(outcome);
        });
      };

      let retry: ReturnType<typeof setTimeout> | undefined;
      const drawn: MapCanvasSession = {
        ...own,
        async render(nowMs, hints) {
          clearTimeout(retry);
          const frame = await own.render(nowMs, hints);
          clearTimeout(retry);
          if (frame?.isLoading && submit === current) {
            retry = setTimeout(() => canvasController.scheduleDraw(), LOADING_REDRAW_MS);
          }
          return frame;
        },
      };
      const canvasController = controller = attachMapCanvas(drawn, canvas, {
        projection: () => projection,
        getView: fullView,
        onViewChange: interactive
          ? ({ center, zoom, bearing }) => {
              flushSync(() => onViewChange?.({ center, zoom, bearing }));
            }
          : undefined,
        onResize(next) {
          size = next;
          schedule(true);
        },
      });
      const disconnect = presented.connect(own);
      const unsubscribe = collector.subscribe(() => schedule());
      const detachPicking = attachMapPicking(own, canvas, {
        get layers() { return pickLayers; },
        get onClick() { return onClick; },
        get onHover() { return onHover; },
        get onError() { return sessionOptions?.onError; },
      });
      schedule();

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
    });
  });

  // Track reactive props (including nested `$state` mutations) and schedule one coalesced submission.
  $effect(() => {
    void view.center[0];
    void view.center[1];
    void view.zoom;
    void view.bearing;
    schedule(true);
  });
  $effect(() => {
    trackStyle(style, sourceVersions);
    trackReactive(slots);
    trackReactive(images);
    trackReactive(globalState);
    trackReactive(featureState);
    if (sourceVersions) trackReactive(sourceVersions);
    schedule();
  });
</script>

<div class={className} style="position: relative; overflow: hidden;">
  <canvas
    bind:this={canvasEl}
    tabindex={interactive ? 0 : undefined}
    style="display: block; width: 100%; height: 100%; {interactive ? 'touch-action: none;' : ''} {canvasStyle}"
  ></canvas>
  {@render children?.()}
</div>
