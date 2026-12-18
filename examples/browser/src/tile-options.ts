import type { StyleSpecification } from 'maplibre-gl';

// Point labels and icons can reach across a tile edge even when the source
// doesn't buffer their anchors. Keep the original coverage for symbols and blur.
export function tileMargin(style: StyleSpecification) {
  if (style.layers.some(layer => layer.type === 'symbol' || layer.type === 'heatmap')) return 64;
  return style.layers.some(layer => layer.type === 'circle') ? 8 : 0;
}
