import { createMapSession, type MapFrame, type QueryPoint } from '../../../../packages/ml2drender/src/index.ts';
import { snapshot, type CameraInput } from './scene.ts';

type Identity = Pick<MapFrame, 'sequence' | 'revision'>;
type Request =
  | { type: 'render'; view: CameraInput }
  | ({ type: 'shown' } & Identity)
  | ({ type: 'pick'; point: QueryPoint } & Identity)
  | { type: 'close' };
type Reply =
  | { type: 'error'; message: string }
  | ({ type: 'selection'; id?: string | number } & Identity)
  | ({ type: 'pixels'; data: Uint8ClampedArray<ArrayBuffer>; submit: number; render: number } & Identity);

export function createEndpoint(send: (message: Reply, transfer?: Transferable[]) => void) {
  const session = createMapSession({ progressive: false, queryable: true });
  let frame: MapFrame | undefined;
  return async (message: Request) => {
    try {
      if (message.type === 'close') return session.dispose();
      if (message.type === 'shown') {
        if (frame?.sequence !== message.sequence || !session.present(frame, () => {})) {
          throw new Error('Display acknowledgement does not match the prepared frame');
        }
        frame = undefined;
        return;
      }
      if (message.type === 'pick') {
        const map = session.presented.getSnapshot();
        if (map?.sequence === message.sequence && map.revision === message.revision) {
          const id = map.queryRenderedFeatures(message.point).features.find(f => f.scope === 'places')?.id;
          send({ type: 'selection', sequence: map.sequence, revision: map.revision, id });
        }
        return;
      }
      const input = snapshot(message.view);
      const start = performance.now();
      const outcome = await session.submit(input);
      const submitted = performance.now();
      if (outcome.status === 'rejected') throw new Error(outcome.diagnostics[0].message);
      frame = await session.render();
      if (!frame) throw new Error('No frame');
      const { data } = frame.image;
      const { sequence, revision } = frame;
      send({ type: 'pixels', sequence, revision, data, submit: submitted - start,
        render: performance.now() - submitted }, [data.buffer]);
    } catch (error) {
      send({ type: 'error', message: String(error) });
    }
  };
}
