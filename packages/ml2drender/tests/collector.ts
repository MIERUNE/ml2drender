// Deterministic framework-neutral collection and ordering of MapOverlay fragments.
// Run: node tests/collector.ts
import assert from 'node:assert/strict';
import { createOverlayCollector, type MapOverlay } from '../src/index.ts';

const overlay = (scope: string, color = '#ff0000'): MapOverlay => ({
  scope,
  style: { sources: {}, layers: [{ id: 'bg', type: 'background', paint: { 'background-color': color } }] },
});

// 1. Empty snapshot is frozen and reference-stable.
{
  const collector = createOverlayCollector();
  const initial = collector.getSnapshot();
  assert.deepEqual(initial, []);
  assert.ok(Object.isFrozen(initial));
  assert.equal(collector.getSnapshot(), initial);
  assert.equal(collector.size, 0);
  collector.clear();
  assert.equal(collector.getSnapshot(), initial);
  collector.dispose();
}

// 2. Deterministic ordering: order ascending -> keyed before unkeyed -> lexicographic key -> registration seq.
{
  const collector = createOverlayCollector();
  const a = overlay('a');
  const b = overlay('b');
  const c = overlay('c');
  const d = overlay('d');
  const e = overlay('e');
  const f = overlay('f');

  const regF = collector.register(f, { order: 10 });
  const regD = collector.register(d); // order 0, unkeyed, seq 2
  const regC = collector.register(c, { order: 0, key: 'z' });
  const regB = collector.register(b, { order: 0, key: 'a' });
  const regE = collector.register(e); // order 0, unkeyed, seq 5
  const regA = collector.register(a, { order: -5 });

  assert.deepEqual(collector.getSnapshot().map(o => o.scope), ['a', 'b', 'c', 'd', 'e', 'f']);
  assert.equal(collector.size, 6);

  // Updating overlay data without options preserves order, key, and registration sequence.
  const d2 = overlay('d', '#00ff00');
  regD.set(d2);
  assert.deepEqual(collector.getSnapshot().map(o => o.scope), ['a', 'b', 'c', 'd', 'e', 'f']);
  assert.equal(collector.getSnapshot()[3], d2);

  // Passing options replaces order/key.
  regD.set(d2, { order: -10 });
  assert.deepEqual(collector.getSnapshot().map(o => o.scope), ['d', 'a', 'b', 'c', 'e', 'f']);

  // Passing an empty options object resets order to 0 and clears key.
  regC.set(c, {});
  assert.deepEqual(collector.getSnapshot().map(o => o.scope), ['d', 'a', 'b', 'c', 'e', 'f']);
  // `c` has seq 3 (< `e`'s seq 5), so it sits ahead of `e` among unkeyed order-0 entries.
  assert.equal(collector.getSnapshot()[3], c);

  // Equal reference set is a no-op (no new snapshot reference or notification).
  const before = collector.getSnapshot();
  let calls = 0;
  const stop = collector.subscribe(() => { calls++; });
  assert.equal(calls, 1);
  regF.set(f, { order: 10 });
  regA.set(a);
  assert.equal(collector.getSnapshot(), before);
  assert.equal(calls, 1);
  stop();
  regB.dispose();
  regE.dispose();
  assert.deepEqual(collector.getSnapshot().map(o => o.scope), ['d', 'a', 'c', 'f']);
  collector.dispose();
}

// 3. Ownership & Strict Mode remount safety: disposing an old handle never removes a newer registration.
{
  const collector = createOverlayCollector();
  const seen: string[][] = [];
  collector.subscribe(list => seen.push(list.map(o => o.scope)));

  const first = collector.register(overlay('pins', '#ff0000'), { order: 1 });
  const second = collector.register(overlay('pins', '#0000ff'), { order: 1 });
  // Both coexist until the old component cleans up; disposing `first` leaves `second` intact.
  assert.equal(collector.size, 2);
  first.dispose();
  first.dispose(); // idempotent
  first.set(overlay('pins', '#00ff00')); // no-op after dispose
  assert.equal(collector.size, 1);
  assert.equal((collector.getSnapshot()[0].style.layers[0].paint as Record<string, unknown>)['background-color'], '#0000ff');
  second.dispose();
  assert.equal(collector.size, 0);
  assert.deepEqual(seen, [[], ['pins'], ['pins', 'pins'], ['pins'], []]);
  collector.dispose();
}

// 4. batch() coalesces nested updates into one notification and preserves errors.
{
  const collector = createOverlayCollector();
  let notifications = 0;
  collector.subscribe(() => { notifications++; });
  assert.equal(notifications, 1);

  const result = collector.batch(() => {
    collector.register(overlay('b'), { order: 2 });
    collector.batch(() => {
      collector.register(overlay('a'), { order: 1 });
    });
    assert.equal(notifications, 1);
    return 42;
  });
  assert.equal(result, 42);
  assert.equal(notifications, 2);
  assert.deepEqual(collector.getSnapshot().map(o => o.scope), ['a', 'b']);

  // Throwing inside batch still notifies for mutations made before the throw, without hiding the error.
  assert.throws(() => collector.batch(() => {
    collector.register(overlay('c'), { order: 3 });
    throw new Error('boom');
  }), /boom/);
  assert.equal(notifications, 3);
  assert.deepEqual(collector.getSnapshot().map(o => o.scope), ['a', 'b', 'c']);
  collector.dispose();
}

// 5. Subscriber failure isolation, validation errors, and post-dispose behavior.
{
  const collector = createOverlayCollector();
  assert.throws(() => collector.register(overlay('x'), { order: NaN }), RangeError);
  assert.throws(() => collector.register(overlay('x'), { order: Infinity }), RangeError);
  assert.throws(() => collector.register(overlay('x'), { key: 123 as unknown as string }), TypeError);
  assert.equal(collector.size, 0);

  let fail = false;
  const seen: number[] = [];
  collector.subscribe(() => { if (fail) throw new Error('listener'); });
  collector.subscribe(list => seen.push(list.length));
  assert.deepEqual(seen, [0]);

  fail = true;
  assert.throws(() => collector.register(overlay('a')), /listener/);
  assert.deepEqual(seen, [0, 1]);
  fail = false;

  collector.dispose();
  assert.deepEqual(seen, [0, 1, 0]);
  collector.dispose(); // idempotent, no extra notification
  assert.deepEqual(seen, [0, 1, 0]);

  // Registering after dispose is a safe no-op.
  const ghost = collector.register(overlay('after'));
  ghost.set(overlay('after2'));
  ghost.dispose();
  assert.equal(collector.size, 0);
  assert.deepEqual(collector.getSnapshot(), []);
}

console.log('ok: overlay collector ordering, ownership, batching, subscriber isolation and disposal');
