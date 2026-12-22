import type { StyleSpecification } from 'maplibre-gl';

export type RenderMode = 'raster' | 'continuous' | 'globe' | 'gl';

/** Whether the mode draws full-viewport frames via `renderView` instead of tiles. */
export function isContinuousMode(mode: RenderMode): boolean {
  return mode === 'continuous' || mode === 'globe';
}

/** Whether a style declares a globe or vertical-perspective projection. */
export function isGlobeProjection(projection: StyleSpecification['projection'] | undefined): boolean {
  const type = projection?.type;
  if (typeof type === 'string') return type === 'globe' || type === 'vertical-perspective';
  return Array.isArray(type) && JSON.stringify(type).includes('vertical-perspective');
}

/** Globe mode previews the atmosphere without changing the style in the editor. */
export function workerStyleForMode(style: StyleSpecification, mode: RenderMode): StyleSpecification {
  if (mode !== 'globe') return style;
  return {
    ...style,
    projection: mapProjectionForMode(mode, style, undefined),
    // The renderer fades scattering with camera altitude. Keep explicit values, including zero.
    sky: { 'atmosphere-blend': 0.8, ...style.sky },
  };
}

/**
 * Projection passed to MapLibre GL JS for navigation and hit-testing.
 * In `globe` mode (or `continuous` mode with no PROJJSON override), preserve the style's
 * globe/vertical-perspective projection so GL JS dragging, zooming and hover match ml2drender.
 */
export function mapProjectionForMode(
  mode: RenderMode,
  style: StyleSpecification | undefined,
  crsName: string | undefined,
): NonNullable<StyleSpecification['projection']> {
  if (mode === 'globe') {
    return isGlobeProjection(style?.projection) ? style!.projection! : { type: 'globe' };
  }
  if (crsName) return { type: crsName };
  if (mode === 'continuous' && isGlobeProjection(style?.projection)) return style!.projection!;
  return { type: 'mercator' };
}

/** Human-readable projection label shown in the map pane header. */
export function crsLabel(
  mode: RenderMode,
  style: StyleSpecification | undefined,
  crsLabelName: string | undefined,
): string {
  if (mode === 'globe') {
    return style?.projection?.type === 'vertical-perspective' ? 'Vertical Perspective' : 'Globe';
  }
  if (crsLabelName) return crsLabelName;
  if (mode === 'continuous' && isGlobeProjection(style?.projection)) {
    return style!.projection!.type === 'vertical-perspective' ? 'Vertical Perspective' : 'Globe';
  }
  return 'Web Mercator';
}
