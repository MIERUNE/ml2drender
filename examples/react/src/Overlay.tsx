import type { MapOverlay, OverlayRegistration } from '@ml2drender/wasm';
import { memo, useLayoutEffect, useMemo, useRef } from 'react';
import { useMapContext } from './context.ts';

export interface OverlayProps extends Omit<MapOverlay, 'style'> {
  sources?: MapOverlay['style']['sources'];
  layers: MapOverlay['style']['layers'];
  state?: MapOverlay['style']['state'];
  /** Lower draws beneath higher. Within the same order, overlays draw in mount order, which matches
   * JSX order only while they mount together. Set it when overlays come and go. */
  order?: number;
}

const NO_SOURCES: MapOverlay['style']['sources'] = {};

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
  // Update before registering: the first effect is a no-op on mount, the second only runs on mount.
  useLayoutEffect(() => { registration.current?.set(overlay, { order }); }, [overlay, order]);
  useLayoutEffect(() => {
    const handle = registration.current = collector.register(overlay, { order });
    return () => {
      registration.current = undefined;
      handle.dispose();
    };
    // Later changes go through set(), which keeps the drawing position.
  }, [collector]);

  return null;
});
