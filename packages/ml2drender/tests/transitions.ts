import assert from 'node:assert/strict';
import type { InitOptions, MapSession, MapSnapshot, SnapshotOptions, SourceSpecification } from '../src/index.ts';

const polygon: SourceSpecification = {
  type: 'geojson',
  data: {
    type: 'Feature', properties: {},
    geometry: { type: 'Polygon', coordinates: [[[-40, -40], [40, -40], [40, 40], [-40, 40], [-40, -40]]] },
  },
};

function snapshot(color: unknown, extra: object = {}, ink?: string): MapSnapshot {
  return {
    view: { center: [0, 0], zoom: 2, width: 16, height: 16 },
    globalState: ink ? { ink } : {},
    style: {
      version: 8,
      state: { ink: { default: 'red' } },
      sources: { shape: polygon },
      layers: [{ id: 'shape', type: 'fill', source: 'shape', paint: { 'fill-color': color, 'fill-antialias': false } }],
      ...extra,
    },
  } as MapSnapshot;
}

/** Changes animate however the session applies them. Wasm only, since native renders are static. */
export async function checkTransitions(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  const open = () => create({ loadResource: async () => null, cache: { ttlMs: Infinity } });
  const pixel = async (session: MapSession, now: number) => {
    const frame = await session.render(now);
    assert.ok(frame);
    const { data, width, height } = frame.image;
    const i = (width * (height / 2) + width / 2) * 4;
    return { color: [...data.subarray(i, i + 3)], more: frame.needsRedraw };
  };
  const red = snapshot('red');
  const vector = { sources: { shape: polygon, tiles: { type: 'vector', tiles: ['local://{z}/{x}/{y}'] } } };
  const state = ['global-state', 'ink'];
  const cases: Record<string, [MapSnapshot, MapSnapshot]> = {
    paint: [red, snapshot('blue')],
    'paint and a vector source': [red, snapshot('blue', vector)],
    'paint and root metadata': [red, snapshot('blue', { name: 'renamed' })],
    'global state': [snapshot(state), snapshot(state, {}, 'blue')],
    'global state and a vector source': [snapshot(state), snapshot(state, vector, 'blue')],
  };
  for (const [name, [before, after]] of Object.entries(cases)) {
    const session = open();
    await session.submit(before);
    assert.deepEqual(await pixel(session, 0), { color: [255, 0, 0], more: false }, name);
    await session.submit(after);
    assert.deepEqual(await pixel(session, 1000), { color: [255, 0, 0], more: true }, name);
    assert.deepEqual(await pixel(session, 1150), { color: [128, 0, 128], more: true }, name);
    assert.deepEqual(await pixel(session, 1300), { color: [0, 0, 255], more: false }, name);
    session.dispose();
  }

  // A full style replacement does not cut a running transition short.
  const session = open();
  await session.submit(red);
  await pixel(session, 0);
  await session.submit(snapshot('blue'));
  await pixel(session, 1000);
  await session.submit(snapshot('blue', vector));
  assert.deepEqual(await pixel(session, 1150), { color: [128, 0, 128], more: true });
  assert.deepEqual(await pixel(session, 1300), { color: [0, 0, 255], more: false });
  session.dispose();
}
