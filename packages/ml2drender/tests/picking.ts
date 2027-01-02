// Clicks and hover on a map canvas, with answers that arrive late as from a worker.
// Run: node tests/picking.ts
import assert from 'node:assert/strict';
import { setImmediate as nextTurn } from 'node:timers/promises';
import type { RenderedFeature } from '../src/index.ts';
import { attachMapPicking, type MapPickingOptions, type MapPointerEvent } from '../src/browser-entry.ts';

const feature = (key: string): RenderedFeature => ({ key, layer: { id: key, type: 'circle' }, source: 's', properties: {} });

function setup(options: MapPickingOptions) {
  const listeners = new Map<string, (event: any) => void>();
  const canvas = {
    getBoundingClientRect: () => ({ left: 10, top: 20, width: 200, height: 100 }),
    addEventListener: (type: string, listener: any) => listeners.set(type, listener),
    removeEventListener: (type: string) => listeners.delete(type),
  };
  const queries: { frame: string; layers: unknown; answer(error?: Error): Promise<void> }[] = [];
  const observers = new Set<() => void>();
  let frame = 'first';
  const session = { presented: {
    getSnapshot() {
      const name = frame;
      return {
        unproject: ([x, y]: readonly [number, number]): [number, number] => [x / 10, y / 10],
        queryRenderedFeatures: (_point: unknown, query?: { layers?: unknown }) => new Promise<any>((resolve, reject) => {
          queries.push({ frame: name, layers: query?.layers, async answer(error) {
            if (error) reject(error);
            else resolve({ revision: 1, sequence: 1, features: [feature(name)] });
            await nextTurn();
          } });
        }),
      };
    },
    subscribe(listener: () => void) {
      observers.add(listener);
      listener();
      return () => { observers.delete(listener); };
    },
  } };
  const detach = attachMapPicking(session, canvas as unknown as HTMLCanvasElement, options);
  return {
    queries, listeners, observers, detach,
    fire: (type: string, x = 60, y = 50, rest = {}) =>
      listeners.get(type)?.({ type, clientX: x, clientY: y, buttons: 0, pointerType: 'mouse', isPrimary: true, ...rest }),
    show(name: string) { frame = name; for (const listener of [...observers]) listener(); },
  };
}

// A click asks the frame on screen at that moment, and a drag or a pinch is no click.
{
  const clicks: MapPointerEvent[] = [];
  const layers = ['circle'];
  const map = setup({ layers, onClick: event => clicks.push(event) });
  map.fire('pointerdown');
  map.fire('click', 62, 51);
  map.show('second');
  assert.equal(map.queries.length, 1);
  assert.equal(map.queries[0].layers, layers);
  await map.queries[0].answer();
  assert.deepEqual(clicks, [{ point: [52, 31], lngLat: [5.2, 3.1], features: [feature('first')] }]);

  map.fire('pointerdown');
  map.fire('click', 70, 50);
  map.fire('pointerdown');
  map.fire('pointerdown', 90, 50, { isPrimary: false, pointerType: 'touch' });
  map.fire('click');
  map.fire('click'); // Pressed somewhere else.
  map.fire('pointermove'); // No onHover, so nothing to look for.
  assert.equal(map.queries.length, 1);
  map.detach();
}

// Moves share one query, and a pointer that left gets no late answer.
{
  const hovers: (string | undefined)[] = [];
  const map = setup({ onHover: event => hovers.push(event?.features[0]?.key) });
  map.fire('pointerleave');
  for (const x of [60, 61, 62, 63]) map.fire('pointermove', x);
  assert.equal(map.queries.length, 1);
  await map.queries[0].answer();
  assert.equal(map.queries.length, 2);
  await map.queries[1].answer();
  assert.deepEqual(hovers, ['first', 'first']);

  map.fire('pointermove', 64);
  map.fire('pointerleave');
  await map.queries[2].answer();
  assert.deepEqual(hovers, ['first', 'first', undefined]);

  // A drag ends hovering, and touch never starts it.
  map.fire('pointermove', 65);
  await map.queries[3].answer();
  map.fire('pointerdown', 65);
  await nextTurn();
  assert.equal(hovers.at(-1), undefined);
  map.fire('pointermove', 80, 50, { buttons: 1 });
  map.fire('pointermove', 80, 50, { pointerType: 'touch' });
  assert.equal(map.queries.length, 4);
  map.detach();
}

// A map moving under a resting pointer is asked once, when it stops.
{
  const hovers: (string | undefined)[] = [];
  const map = setup({ onHover: event => hovers.push(event?.features[0]?.key) });
  map.fire('pointermove');
  await map.queries[0].answer();
  for (let i = 0; i < 5; i++) {
    map.show(`moving ${i}`);
    await new Promise(resolve => setTimeout(resolve, 10));
  }
  assert.equal(map.queries.length, 1);
  await new Promise(resolve => setTimeout(resolve, 150));
  assert.deepEqual(map.queries.map(({ frame }) => frame), ['first', 'moving 4']);
  await map.queries[1].answer();
  assert.deepEqual(hovers, ['first', 'moving 4']);
  map.detach();
}

// Failures reach onError and do not end hovering. After detaching, nothing is reported.
{
  const errors: unknown[] = [], events: unknown[] = [];
  const map = setup({ onHover: event => events.push(event), onClick: event => events.push(event), onError: error => errors.push(error) });
  map.fire('pointermove');
  await map.queries[0].answer();
  map.fire('pointermove', 70);
  map.fire('pointerleave');
  await map.queries[1].answer(new Error('no index'));
  assert.equal(errors.length, 1);
  assert.equal(events.at(-1), undefined, 'the pointer still leaves');
  map.fire('pointerdown');
  map.fire('click');
  map.fire('pointermove');
  const before = events.length;
  map.detach();
  await map.queries[2].answer();
  await map.queries[3].answer(new Error('disposed'));
  assert.deepEqual([errors.length, events.length, map.listeners.size, map.observers.size], [1, before, 0, 0]);
}

// Without layers there is no query, and handlers can change at any time.
{
  const clicks: MapPointerEvent[] = [];
  const options: { layers: string[]; onClick?: (event: MapPointerEvent) => void } = { layers: [] };
  const map = setup(options);
  map.fire('pointerdown');
  map.fire('click');
  options.onClick = event => clicks.push(event);
  map.fire('pointerdown');
  map.fire('click');
  await nextTurn();
  assert.deepEqual(clicks, [{ point: [50, 30], lngLat: [5, 3], features: [] }]);
  assert.equal(map.queries.length, 0);
  map.detach();
}
console.log('ok: clicks, drags, coalesced hover, resting pointer, failures and detaching');
