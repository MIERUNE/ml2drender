import type { Input } from './point-input.ts';
import { createMapSession, getFrameUpdate, type MapFrame, type QueryPoint } from '../../../../packages/ml2drender/src/index.ts';

export type Point = {
  type: 'Feature';
  id: number;
  geometry: { type: 'Point'; coordinates: [number, number] };
  properties: Record<string, number | string>;
};
export type Change = { features: Point[] } | { replace: Point };
export type Loader = (url: string, signal?: AbortSignal) => Promise<Uint8Array<ArrayBuffer> | null>;
export const width = 800, height = 480;
export const parksURL = 'local://district/parks';

export function createEngine(loadResource: Loader) {
  const session = createMapSession({ immutable: true, progressive: false, queryable: true, loadResource });
  let features: Point[] = [];
  let pending: MapFrame | undefined;
  let last: { token: symbol; sequence: number } | undefined;
  return {
    async draw(change: Change) {
      // The fixture uses dense, stable IDs. Preserve unchanged objects for immutable capture.
      if ('features' in change) features = change.features;
      else {
        const { replace } = change;
        if (features[replace.id]?.id !== replace.id) throw new Error('Unknown point');
        features = features.with(replace.id, replace);
      }
      const start = performance.now();
      const submission = session.submit({
        style: {
          version: 8,
          sources: {
            parks: { type: 'geojson', data: parksURL },
            places: { type: 'geojson', data: { type: 'FeatureCollection', features } },
          },
          layers: [
            { id: 'land', type: 'background', paint: { 'background-color': '#ede8de' } },
            { id: 'parks', type: 'fill', source: 'parks', paint: { 'fill-color': '#bddbc1' } },
            { id: 'points', type: 'circle', source: 'places', paint: {
              'circle-radius': 3,
              'circle-color': ['case', ['==', ['id'], features.length - 1], '#ff532b', '#086e68'],
            } },
          ],
        },
        view: { center: [0, 0], zoom: 10, width, height },
      });
      const returned = performance.now();
      const result = await submission;
      if (result.status === 'rejected') throw new Error(result.diagnostics[0].message);
      const submitted = performance.now();
      pending = await session.render();
      if (!pending) throw new Error('No frame');
      const image = pending.image;
      const update = getFrameUpdate(image);
      // Only the producer can compare the opaque tokens. A skipped frame must still
      // advance the producer's sequence so the consumer can detect a broken chain.
      const base = last && update?.previous === last.token && !update.dx && !update.dy
        ? last.sequence : undefined;
      const sequence = pending.sequence;
      last = update && { token: update.token, sequence };
      const phases = {
        decode: 0, sync: returned - start, settle: submitted - returned, render: performance.now() - submitted,
      };
      return { sequence, data: image.data, base, rects: base === undefined ? undefined : update?.rects, phases };
    },
    shown(sequence: number) {
      if (!pending || pending.sequence !== sequence || !session.present(pending, () => {})) {
        throw new Error('Invalid display acknowledgement');
      }
      pending = undefined;
    },
    pick(sequence: number, point: QueryPoint) {
      const map = session.presented.getSnapshot();
      if (!map || map.sequence !== sequence) throw new Error('Stale pick');
      return map.queryRenderedFeatures(point, { layers: ['points'] }).features.map(f => f.id);
    },
    dispose: () => session.dispose(),
  };
}

export type Engine = ReturnType<typeof createEngine>;
export type Pixels = Awaited<ReturnType<Engine['draw']>>;
export type Hits = ReturnType<Engine['pick']>;
export type Request =
  | { type: 'draw'; patchBase?: number; payload: Input }
  | { type: 'resend' }
  | { type: 'shown'; sequence: number }
  | { type: 'pick'; id: number; sequence: number; point: QueryPoint }
  | { type: 'resource'; id: number; bytes: Uint8Array<ArrayBuffer> | null; error?: string };
export type Reply =
  | { type: 'pixels'; frame: Pixels; packed: boolean }
  | { type: 'hits'; id: number; hits: Hits }
  | { type: 'load'; id: number; url: string }
  | { type: 'cancel'; id: number }
  | { type: 'error'; message: string };
