import { MapRenderer, type StyleSpecification } from '@ml2drender/wasm';
import { type ContinuousOptions, ContinuousRenderer } from '../../../packages/ml2drender/internal/continuous.ts';
import { markers, center } from './trajectory.ts';

export async function scene(
  wasm: WebAssembly.Module,
  {wait, style = markers}: {wait?: Promise<void>; style?: StyleSpecification} = {},
) {
  const sprite = await MapRenderer.init({version: 8, sources: {}, layers: [
    {id: 'red', type: 'background', paint: {'background-color': 'red'}},
  ]}, {wasm});
  const png = await (await sprite.renderView({center, zoom: 15, width: 10, height: 10})).toPng();
  const metadata = new TextEncoder().encode(JSON.stringify({
    square: {x: 0, y: 0, width: 10, height: 10, pixelRatio: 1},
  }));
  return (options: ContinuousOptions = {}) => ContinuousRenderer.init({...style, sprite: 'local://sprite'}, {
    wasm, ...options, loadResource: async url => {
      await wait;
      return url.endsWith('.png') ? png : metadata;
    },
  });
}
