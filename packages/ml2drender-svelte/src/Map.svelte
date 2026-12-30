<script lang="ts">
  import {
    attachMapCanvas, createOverlayCollector,
    type MapCanvasSession, type SubmitOutcome, type View, type ViewportSize,
  } from '@ml2drender/wasm';
  import { createBrowserSession } from '@ml2drender/wasm/browser';
  import { flushSync, untrack } from 'svelte';
  import { createPresentedState, setMapContext, trackReactive, trackStyle, type MapProps } from './context.svelte.ts';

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
    createSession,
    class: className,
    canvasStyle = '',
    children,
  }: MapProps = $props();

  function logRejection(outcome: SubmitOutcome) {
    if (outcome.status === 'rejected') console.error('Map update rejected', outcome.diagnostics);
  }

  const collector = createOverlayCollector();
  const presented = createPresentedState();
  setMapContext({ collector, presented });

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
      const session = (createSession ?? (() => createBrowserSession()))();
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
          ? session.submit({
            style, sourceVersions, slots, images, globalState, featureState,
            overlays: collector.getSnapshot(),
            view: nextView,
          })
          : session.submitView(nextView);
        declare = false;
        void submission.then(outcome => {
          if (outcome.status === 'applied') accepted = true;
          // Without a valid declaration to move, report what is wrong with this one again.
          else if (outcome.status === 'rejected' && !accepted) declare = true;
          if (outcome.status !== 'disposed') (onSubmit ?? logRejection)(outcome);
        });
      };

      let retry: ReturnType<typeof setTimeout> | undefined;
      const drawn: MapCanvasSession = {
        ...session,
        async render(nowMs, hints) {
          clearTimeout(retry);
          const frame = await session.render(nowMs, hints);
          clearTimeout(retry);
          if (frame?.isLoading && submit === current) {
            retry = setTimeout(() => controller.scheduleDraw(), LOADING_REDRAW_MS);
          }
          return frame;
        },
      };
      const controller = attachMapCanvas(drawn, canvas, {
        projection: () => projection,
        getView: fullView,
        onViewChange: onViewChange
          ? ({ center, zoom, bearing }) => {
              flushSync(() => onViewChange?.({ center, zoom, bearing }));
            }
          : undefined,
        onResize(next) {
          size = next;
          schedule(true);
        },
      });
      const disconnect = presented.connect(session);
      const unsubscribe = collector.subscribe(() => schedule());
      schedule();

      return () => {
        submit = undefined;
        clearTimeout(retry);
        unsubscribe();
        disconnect();
        controller.dispose();
        session.dispose();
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
    tabindex={onViewChange ? 0 : undefined}
    style="display: block; width: 100%; height: 100%; {onViewChange ? 'touch-action: none;' : ''} {canvasStyle}"
  ></canvas>
  {@render children?.()}
</div>
