<script lang="ts">
  import {
    createOverlayCollector, type MapCanvasController, type View, type ViewportSize,
  } from '@ml2drender/wasm';
  import {
    createBrowserSession, createInvalidLog, mountFrameworkMapHost,
    type BrowserSession, type FrameworkMapHost,
  } from '@ml2drender/wasm/browser';
  import { flushSync, untrack } from 'svelte';
  import {
    createPresentedState, setMapContext, createChangeDetector, type MapHandle, type MapProps,
  } from './context.svelte.ts';

  let {
    style,
    crs,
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
  let host: FrameworkMapHost | undefined;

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

      const mounted = host = mountFrameworkMapHost({
        canvas,
        session: own,
        collector,
        connectPresented: target => presented.connect(target),
        interactive,
        initialCrs: crs !== undefined,
        projection: () => projection,
        getView: fullView,
        onViewChange({ center, zoom, bearing }) {
          flushSync(() => onViewChange?.({ center, zoom, bearing }));
        },
        onResize(next) {
          size = next;
          schedule(true);
        },
        onCollectorChange: () => schedule(),
        pickLayers: () => pickLayers,
        onClick: () => onClick,
        onHover: () => onHover,
        onError: () => sessionOptions?.onError,
      });
      controller = mounted.controller;

      submit = () => {
        const nextView = fullView();
        if (!nextView) return;
        if (!accepted && crs !== undefined) mounted.markCrsChanged();
        const submission = declare
          ? own.submit({
            style, crs, sourceVersions, slots, images, globalState, featureState,
            overlays: collector.getSnapshot(),
            view: nextView,
          })
          : own.submitView(nextView);
        mounted.trackSubmission(submission);
        declare = false;
        void submission.then(outcome => {
          if (outcome.status === 'applied') accepted = true;
          // Without a valid declaration to move, report what is wrong with this one again.
          else if (outcome.status === 'rejected' && !accepted) declare = true;
          if (outcome.status !== 'disposed') (onSubmit ?? logInvalid)(outcome);
        });
      };
      schedule();

      return () => {
        submit = undefined;
        session = undefined;
        controller = undefined;
        host = undefined;
        mounted.dispose();
      };
    });
  });

  const viewChanged = createChangeDetector();
  const crsChanged = createChangeDetector();
  const declarationChanged = createChangeDetector();
  let crsInitialized = false;
  $effect(() => {
    if (viewChanged(undefined, undefined, view.center[0], view.center[1], view.zoom, view.bearing)) schedule(true);
  });
  $effect(() => {
    if (crsChanged(undefined, undefined, crs)) {
      if (crsInitialized) {
        host?.markCrsChanged();
        schedule();
      }
      crsInitialized = true;
    }
  });
  $effect(() => {
    if (declarationChanged(style, sourceVersions, slots, images, globalState, featureState)) schedule();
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
