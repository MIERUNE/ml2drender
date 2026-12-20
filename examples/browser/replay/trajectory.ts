import type { StyleSpecification, View } from '@ml2drender/wasm';

// Intersection of the four Berlin z14 tiles in the render fixtures.
export const center: [number, number] = [
  8803 / 16384 * 360 - 180,
  Math.atan(Math.sinh(Math.PI * (1 - 2 * 5375 / 16384))) * 180 / Math.PI,
];

export function* trajectory(steps = 60, size = 512) {
  let frame = 0;
  for (const phase of ['pan', 'zoom', 'rotate'] as const) {
    for (let i = 0; i < steps; i++) {
      const t = Math.sin(2 * Math.PI * i / steps);
      const view: View = {
        width: size, height: size, pixelRatio: 1,
        center: [center[0] + (phase === 'pan' ? 0.0015 * t : 0), center[1]],
        zoom: 15.25 + (phase === 'zoom' ? 1.15 * t : 0),
        bearing: phase === 'rotate' ? 60 * t : 0,
      };
      yield { phase, view, time: frame++ * 1000 / 60 };
    }
  }
}

export const markers: StyleSpecification = {
  version: 8, sources: {
    points: {type: 'geojson', data: {type: 'MultiPoint', coordinates: [
      center, [center[0] + 0.001, center[1] + 0.0004],
    ]}},
  },
  layers: [
    {id: 'dots', type: 'circle', source: 'points', paint: {'circle-color': 'blue', 'circle-radius': 8}},
    {id: 'icons', type: 'symbol', source: 'points', layout: {'icon-image': 'square', 'icon-allow-overlap': true}},
  ],
};
