import type { StyleSpecification } from 'maplibre-gl';

// Tiled label placement already handles edges. Circles need adjacent source tiles
// when their centers fall just outside the view. Heatmaps also need room for blur.
export function tileMargin(style: StyleSpecification) {
  if (style.layers.some(layer => layer.type === 'heatmap')) return 64;
  return style.layers.some(layer => layer.type === 'circle') ? 8 : 0;
}
