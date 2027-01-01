import type { ReactNode } from 'react';
import { usePresentedMap } from './context.ts';

export interface MarkerProps {
  lngLat: readonly [number, number];
  children?: ReactNode;
}

/** HTML centered on a coordinate of the displayed frame, so it never runs ahead of the canvas. */
export function Marker({ lngLat, children }: MarkerProps) {
  const map = usePresentedMap();
  // Longitudes keep their world copy, also after panning around the globe. Use the copy closest to the center.
  const [lng, lat] = lngLat;
  const point = map?.project([lng + 360 * Math.round((map.view.center[0] - lng) / 360), lat]);
  if (!point) return null;
  return (
    <div style={{
      position: 'absolute', left: 0, top: 0, pointerEvents: 'none',
      transform: `translate(${point[0]}px, ${point[1]}px) translate(-50%, -50%)`,
    }}>
      {children}
    </div>
  );
}
