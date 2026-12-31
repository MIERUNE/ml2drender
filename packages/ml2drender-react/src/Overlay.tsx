import type { MapOverlay, OverlayRegistration } from '@ml2drender/wasm';
import { memo, useLayoutEffect, useMemo, useRef } from 'react';
import { sameEntries, useMapContext } from './context.ts';

export interface OverlayProps extends Omit<MapOverlay, 'style'> {
  sources?: MapOverlay['style']['sources'];
  layers: MapOverlay['style']['layers'];
  state?: MapOverlay['style']['state'];
  /** Lower draws beneath higher. Within the same order, overlays draw in mount order, which matches
   * JSX order only while they mount together. Set it when overlays come and go. */
  order?: number;
}

const NO_SOURCES: MapOverlay['style']['sources'] = {};

function sameOverlay(a: MapOverlay, b: MapOverlay): boolean {
  return a.scope === b.scope && a.slot === b.slot && a.beforeId === b.beforeId
    && a.style.sources === b.style.sources && a.style.layers === b.style.layers && a.style.state === b.style.state
    && a.featureState === b.featureState
    && sameEntries(a.sourceVersions, b.sourceVersions)
    && sameEntries(a.baseSources, b.baseSources)
    && sameEntries(a.globalState, b.globalState);
}

/** Sources and layers owned by one component. IDs are local to `scope`. Keep `sources` and `layers`
 * stable with constants or `useMemo` so that unrelated renders do not compare them again. */
export const Overlay = memo(function Overlay({ sources = NO_SOURCES, layers, state, order = 0, ...props }: OverlayProps) {
  const { collector } = useMapContext();
  const { scope, sourceVersions, baseSources, slot, beforeId, globalState, featureState } = props;
  const style = useMemo(() => ({ sources, layers, ...(state && { state }) }), [sources, layers, state]);
  const overlay = useMemo<MapOverlay>(
    () => ({ scope, style, sourceVersions, baseSources, slot, beforeId, globalState, featureState }),
    [scope, style, sourceVersions, baseSources, slot, beforeId, globalState, featureState],
  );

  const registration = useRef<OverlayRegistration>(undefined);
  const latest = useRef({ overlay, order });
  const applied = useRef<{ overlay: MapOverlay; order: number }>(undefined);

  // Update before registering: on mount this stores the latest props and skips set(), then the next effect registers.
  useLayoutEffect(() => {
    latest.current = { overlay, order };
    if (!registration.current) return;
    if (applied.current && applied.current.order === order && sameOverlay(applied.current.overlay, overlay)) return;
    applied.current = { overlay, order };
    registration.current.set(overlay, { order });
  }, [overlay, order]);

  useLayoutEffect(() => {
    const initial = latest.current;
    const handle = registration.current = collector.register(initial.overlay, { order: initial.order });
    applied.current = initial;
    return () => {
      registration.current = undefined;
      applied.current = undefined;
      handle.dispose();
    };
  }, [collector]);

  return null;
});
