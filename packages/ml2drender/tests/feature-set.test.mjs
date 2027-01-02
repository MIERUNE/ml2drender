import assert from 'node:assert/strict';
import test from 'node:test';
import { FeatureSet, isIndexedCollection } from '../src/index.ts';
import { diffFeatures, receiveFeatures, transferFeatures } from '../src/feature-set.ts';
import { attachSources, detachSources, encodeSources } from '../src/source-transfer.ts';
import { moveVertices, vertexMoves } from '../src/vertex-moves.ts';
import { capture, indexedCollections, stringifyCapturedStyle } from '../src/snapshot.ts';

function receive(next, previous, receiver) {
  const wire = structuredClone(transferFeatures(next, previous));
  return indexedCollections.get(receiveFeatures(wire, receiver));
}

const point = (id, x = 0) => ({
  type: 'Feature', id, properties: { nested: [{ value: x }] }, geometry: { type: 'Point', coordinates: [x, 0] },
});
const points = n => Array.from({ length: n }, (_, i) => point(i));
const plain = value => JSON.parse(JSON.stringify(value));
const list = set => plain([...set.features()]);
const ids = rows => rows.map(row => row.id);

// Independent replay of remove, replace-in-place and append, keyed as in Rust.
function replay(rows, delta) {
  const remaining = new Map(delta.upsert.map(f => [String(f.id), f]));
  const removed = new Set(delta.remove);
  assert.equal(remaining.size, delta.upsert.length);
  const next = [];
  for (const row of rows) {
    const id = String(row.id);
    if (removed.has(id)) continue;
    next.push(remaining.get(id) ?? row);
    remaining.delete(id);
  }
  return plain([...next, ...remaining.values()]);
}

test('skipped submissions, independent readers, undo and cross-branch edits', () => {
  const a = FeatureSet.from(points(800));
  const b = a.update(point(6, 1));
  const c = b.update(point(770, 2));
  const d = b.update(point(400, 3));
  assert.deepEqual(ids(diffFeatures(c, a).upsert), [6, 770]);
  assert.deepEqual(ids(diffFeatures(c, b).upsert), [770]);
  assert.deepEqual(ids(diffFeatures(c, a).upsert), [6, 770]);
  assert.deepEqual(ids(diffFeatures(d, c).upsert), [400, 770]);
  assert.deepEqual(replay(list(c), diffFeatures(d, c)), list(d));
  assert.deepEqual(replay(list(d), diffFeatures(a, d)), list(a));
  assert.equal(b.update(point(6, 1)), b);
  assert.deepEqual(diffFeatures(b.update(point(6)), a), { kind: 'patch', upsert: [], remove: [] });
});

test('inputs and returned rows cannot change snapshots', () => {
  const source = point(0);
  const a = FeatureSet.from([source]);
  source.geometry.coordinates[0] = 42;
  const update = point(0, 1);
  const b = a.update(update);
  update.properties.nested[0].value = 73;
  const append = point('other');
  const c = b.insert(append);
  append.geometry.coordinates.pop();
  assert.throws(() => { diffFeatures(b, a).upsert[0].properties.nested[0].value = 9; }, TypeError);
  assert.throws(() => [...a.features()][0].geometry.coordinates.pop(), TypeError);
  assert.deepEqual(list(a), [point(0)]);
  assert.deepEqual(list(c), [point(0, 1), point('other')]);
});

test('auto IDs are shared by descendants, including undo and deletion', () => {
  const root = FeatureSet.from([point('7')]);
  const a = root.insert(point(undefined));
  const b = root.insert(point(undefined));
  const c = a.remove(8).insert(point(undefined));
  assert.deepEqual(ids(list(a)), ['7', 8]);
  assert.deepEqual(ids(list(b)), ['7', 9]);
  assert.deepEqual(ids(list(c)), ['7', 10]);
  assert.deepEqual(replay(list(a), diffFeatures(b, a)), list(b));
});

test('feature-state ID equivalence, invalid IDs and duplicate IDs', () => {
  assert.throws(() => FeatureSet.from([point(7), point('7')]), /Duplicate/);
  const a = FeatureSet.from([point(7), point('07'), point('__proto__')]);
  assert.throws(() => a.insert(point('7')), /Duplicate/);
  assert.throws(() => a.update(point(8)), /Unknown/);
  assert.throws(() => a.remove(8), /Unknown/);
  assert.throws(() => a.insert(point(0), 'absent'), /Unknown/);
  for (const id of [undefined, null, 1.5, 2 ** 53]) {
    assert.throws(() => FeatureSet.from([point(id)]), /Invalid/);
  }
  assert.deepEqual(ids(list(a.remove('7'))), ['07', '__proto__']);
  assert.deepEqual(list(a.update(point('07', 5))), [point(7), point('07', 5), point('__proto__')]);
});

test('middle insertion, reorder and dense changes require a full replacement', () => {
  const base = FeatureSet.from(points(20));
  assert.equal(diffFeatures(base.insert(point(100), 1), base).kind, 'replace');
  assert.equal(diffFeatures(base.remove(0).insert(point(0)), base).kind, 'replace');
  // All remaining rows share their original offsets, but a new ID cannot precede them.
  assert.equal(diffFeatures(base.remove(0).insert(point(100), 1), base).kind, 'replace');
  let dense = base;
  for (let i = 0; i < 9; ++i) dense = dense.update(point(i, i + 1));
  assert.equal(diffFeatures(dense, base).kind, 'replace');
  const next = base.insert(point(100), 1).remove(100).remove(3).update(point(4, 2)).insert(point(90));
  assert.deepEqual(plain(diffFeatures(next, base)), { kind: 'patch', upsert: [point(4, 2), point(90)], remove: ['3'] });
});

test('split a middle chunk, drop a chunk and edit both old and new branches', () => {
  const a = FeatureSet.from(points(1200));
  let b = a;
  for (let i = 0; i < 75; ++i) b = b.insert(point(1500 + i), 275);
  assert.equal(diffFeatures(b, a).kind, 'replace');
  const c = b.update(point(274, 4)).update(point(275, 5)).update(point(1574, 1));
  assert.deepEqual(ids(diffFeatures(c, b).upsert), [274, 1574, 275]);
  assert.deepEqual(ids(diffFeatures(a.update(point(275, 1)), a).upsert), [275]);
  let d = c;
  for (let i = 0; i < 192; ++i) d = d.remove(i);
  assert.equal(diffFeatures(d, c).kind, 'patch');
  assert.deepEqual(replay(list(c), diffFeatures(d, c)), list(d));
  assert.deepEqual(ids(diffFeatures(d.update(point(1150, 1)), d).upsert), [1150]);
  assert.equal(d.size, 1083);
});

test('empty collection, last removal and an append that splits a chunk', () => {
  const empty = FeatureSet.from([]);
  const one = empty.insert(point(undefined));
  assert.deepEqual(list(one.remove(0)), []);
  assert.deepEqual(list(empty), []);
  let a = FeatureSet.from(points(192));
  for (let i = 192; i < 256; ++i) a = a.insert(point(i));
  const b = a.insert(point(256));
  assert.deepEqual(plain(diffFeatures(b, a)), { kind: 'patch', upsert: [point(256)], remove: [] });
  assert.deepEqual(diffFeatures(a, b), { kind: 'patch', upsert: [], remove: ['256'] });
});

test('replay edits across randomly skipped snapshots against an ordinary array', () => {
  let seed = 76;
  const rand = n => ((seed = (Math.imul(1664525, seed) + 1013904223) >>> 0) % n);
  let rows = points(420), set = FeatureSet.from(rows);
  let base = set, before = rows, receiver = receive(set);
  for (let i = 0; i < 1200; ++i) {
    const j = rand(rows.length);
    const id = rows[j].id;
    switch (rand(6)) {
      case 0:
        set = set.remove(id);
        rows = rows.toSpliced(j, 1);
        break;
      case 1:
        set = set.insert(point(i + 1000), id);
        rows = rows.toSpliced(j, 0, point(i + 1000));
        break;
      case 2:
        set = set.insert(point(i + 1000));
        rows = [...rows, point(i + 1000)];
        break;
      case 3: {
        const k = (j + 1) % rows.length;
        const update = point(rows[k].id, i);
        const addition = point(i + 1000);
        set = set.patch({ upsert: [addition, update], remove: [id] });
        rows = [...rows.with(k, update).toSpliced(j, 1), addition];
        break;
      }
      default:
        set = set.update(point(id, i));
        rows = rows.with(j, point(id, i));
    }
    if (i % 7 && i !== 1199) continue;
    assert.deepEqual(list(set), rows);
    const retained = new Set(ids(rows)), original = new Set(ids(before));
    const order = [...ids(before).filter(x => retained.has(x)), ...ids(rows).filter(x => !original.has(x))];
    const change = diffFeatures(set, base);
    if (order.every((x, j) => x === rows[j].id)) {
      assert.equal(change.kind, 'patch');
      assert.deepEqual(replay(before, change), rows);
    } else {
      assert.equal(change.kind, 'replace');
    }
    const received = receive(set, base, receiver);
    assert.deepEqual(plain(diffFeatures(received, receiver)), plain(change));
    receiver = received;
    assert.deepEqual(list(receiver), rows);
    base = set;
    before = rows;
  }
});

test('Worker reads only the edited block and preserves its predecessor', t => {
  const a = FeatureSet.from(points(5000));
  const b = a.update(point(2345, 8));
  const previous = receive(a);
  const full = previous.data.features;
  full[2345].properties.nested[0].value = 42;
  const wire = structuredClone(transferFeatures(b, a));
  assert.equal(wire.edits.length, 1);
  assert.equal(wire.edits[0].rows.added.length, 1);
  const parse = t.mock.method(JSON, 'parse');
  const next = indexedCollections.get(receiveFeatures(wire, previous));
  const delta = diffFeatures(next, previous);
  assert.equal(parse.mock.callCount(), 1);
  assert.equal(parse.mock.calls[0].result.length, 192);
  parse.mock.restore();
  assert.deepEqual(plain(delta), { kind: 'patch', upsert: [point(2345, 8)], remove: [] });
  assert.deepEqual(list(previous), list(a));
  assert.deepEqual(list(next), list(b));
  assert.equal(receive(b, b, next), next);
});

test('Worker handles splits, whole chunk removal, undo and unrelated replacements', () => {
  const a = FeatureSet.from(points(600));
  let b = a;
  for (let id = 600; id < 670; ++id) b = b.insert(point(id), 250);
  let c = b;
  for (let id = 0; id < 192; ++id) c = c.remove(id);
  let host = a, copy = receive(a);
  for (const next of [b, c, c.update(point(610, 2)), b, a, FeatureSet.from([]), a, FeatureSet.from(points(9))]) {
    const received = receive(next, host, copy);
    assert.deepEqual(list(received), list(next));
    assert.deepEqual(plain(diffFeatures(received, copy)), plain(diffFeatures(next, host)));
    host = next;
    copy = received;
  }
});

test('large, negative and noncanonical numeric IDs keep the same identity across transfer', () => {
  const ids = [-1, '-0', 0, '00', 2 ** 32, Number.MAX_SAFE_INTEGER, '1e3', '1000'];
  const a = FeatureSet.from(ids.map(id => point(id)));
  const b = a.remove('-1').remove('4294967296').update(point(String(Number.MAX_SAFE_INTEGER), 8));
  const previous = receive(a);
  const next = receive(b, a, previous);
  assert.deepEqual(list(next), list(b));
  assert.deepEqual(plain(diffFeatures(next, previous)), {
    kind: 'patch', upsert: [point(String(Number.MAX_SAFE_INTEGER), 8)], remove: ['-1', '4294967296'],
  });
});

test('received blocks serialize like captured JSON after edits and splits', () => {
  const odd = '🌍東京"],"data":[{"__proto__":null}';
  const a = FeatureSet.from([...points(500), point(odd)]);
  let b = a.update(point(210, 42));
  for (let i = 0; i < 70; ++i) b = b.insert(point(1000 + i), 10);
  const first = receive(a);
  const next = receive(b, a, first);
  const source = data => ({ type: 'geojson', data, attribution: odd, missing: undefined });
  const style = { version: 8, layers: [], metadata: { data: odd }, sources: {
    [odd]: source(first.data), other: source(next.data), ['__proto__']: source(receive(FeatureSet.from([])).data),
    ordinary: source({ type: 'FeatureCollection', features: points(2) }), remote: source('test://points'),
  } };
  assert.equal(stringifyCapturedStyle(style), JSON.stringify(style));
  assert.deepEqual(plain(next.data), plain(b.data));
});

test('malformed wire blocks cannot inject style fields', () => {
  for (const block of ['[1],"layers":[]', '[1],[2]', '{}', '[]', null, ['[1]']]) {
    assert.throws(() => receiveFeatures({ kind: 'replace', chunks: [block], size: 1 }));
  }
});

const station = (line, code, x = 0) => ({
  type: 'Feature', properties: { line, code }, geometry: { type: 'Point', coordinates: [x, 0] },
});
const stations = { key: ['line', 'code'] };

test('keyed updates share unchanged geometry and read a reactive key only once', () => {
  const set = FeatureSet.from([station('a', 7)], { key: 'code' });
  const old = set.get(7);
  for (const explicit of [false, true]) {
    let reads = 0;
    const input = station('b', 7);
    input.properties = { line: 'b', get code() { return ++reads === 1 ? 7 : 8; } };
    const next = explicit ? set.update('7', input) : set.update(input);
    assert.equal(reads, 1);
    assert.equal(next.get(7).geometry, old.geometry);
    assert.equal(next.get(7).properties.line, 'b');
    assert.equal(set.get(7).properties.line, 'a');
    assert.equal(next.update(station('b', 7)), next);
    assert.notEqual(next.update(station('b', 7, 1)).get(7).geometry, old.geometry);
  }
});

test('a single key property becomes the ID and replaces a top-level one', () => {
  const a = FeatureSet.from([{ ...station('x', 'b'), id: 5 }, station('x', 7)], { key: 'code' });
  assert.deepEqual(ids(list(a)), ['b', 7]);
  assert.equal(a.idOf({ code: 'b' }), 'b');
  const raw = { ...station('y', 'b'), id: 5 };
  assert.throws(() => a.update(raw), /changed/);
  assert.deepEqual(ids(diffFeatures(a.update('b', raw), a).upsert), ['b']);
  assert.throws(() => a.insert(station('z', '7')), /Duplicate/);
});

test('composite keys keep parts apart and follow the ID equivalence rules', () => {
  const rows = [station('1', '23'), station('12', '3'), station(1, '023'), station('a","b', 'c'), station('a', 'b","c')];
  const a = FeatureSet.from(rows, stations);
  assert.equal(new Set(ids(list(a))).size, rows.length);
  assert.equal(a.idOf({ line: 1, code: 23, other: true }), a.idOf(rows[0].properties));
  assert.equal(a.idOf(rows[0].properties), '["1","23"]');
  assert.throws(() => FeatureSet.from([station(1, 7), station('1', '7')], stations), /Duplicate/);
  const swapped = FeatureSet.from(rows, { key: ['code', 'line'] });
  assert.notEqual(swapped.idOf(rows[0].properties), a.idOf(rows[0].properties));
});

test('missing and unusable key values are errors', () => {
  const bad = [{}, { line: 'a' }, { line: 'a', code: null }, { line: 'a', code: 1.5 }, { line: 'a', code: true }, null];
  const a = FeatureSet.from([station('a', 1)], stations);
  for (const properties of bad) {
    const row = { ...station('a', 1), properties };
    assert.throws(() => FeatureSet.from([row], stations), /key property/);
    assert.throws(() => a.insert(row), /key property/);
    assert.throws(() => a.update(row), /key property/);
  }
  const inherited = { ...station('a', 1), properties: Object.create({ line: 'a', code: 1 }) };
  assert.throws(() => FeatureSet.from([inherited], stations), /key property/);
  assert.throws(() => FeatureSet.from([], { key: [] }), /at least one/);
  assert.throws(() => FeatureSet.from([point(1)]).idOf({ line: 'a' }), /no key/);
});

test('keyed edits, a changed key and later changes to the options', () => {
  const key = ['line', 'code'];
  const a = FeatureSet.from([station('a', 1), station('a', 2)], { key });
  key.pop();
  const id = a.idOf({ line: 'a', code: 1 });
  const b = a.update(station('a', 1, 5));
  assert.deepEqual(plain(diffFeatures(b, a)), { kind: 'patch', upsert: [{ ...station('a', 1, 5), id }], remove: [] });
  assert.equal(b.update(station('a', 1, 5)), b);
  // An edited copy keeps its old ID, both when the new key is free and when it is taken.
  const [copy] = list(a);
  for (const code of [2, 3]) {
    assert.throws(() => a.update({ ...copy, properties: { line: 'a', code } }), /changed/);
  }
  assert.throws(() => a.update(station('a', 3)), /Unknown/);
  const c = b.remove(id).insert({ ...copy, properties: { line: 'a', code: 3 } });
  assert.deepEqual(ids(list(c)), [['a', 2], ['a', 3]].map(([line, code]) => c.idOf({ line, code })));
});

test('collections rebuilt from the source match by key, also across transfer', () => {
  const rows = Array.from({ length: 600 }, (_, i) => station('l' + i % 7, i));
  const a = FeatureSet.from(rows, stations);
  const b = FeatureSet.from([...rows.slice(1, 300), station(rows[300].properties.line, 300, 4), ...rows.slice(301), station('new', 1)], stations);
  const change = plain(diffFeatures(b, a));
  assert.deepEqual(change.remove, [a.idOf(rows[0].properties)]);
  assert.deepEqual(ids(change.upsert), [a.idOf(rows[300].properties), a.idOf({ line: 'new', code: 1 })]);
  assert.equal(diffFeatures(FeatureSet.from(rows.toReversed(), stations), a).kind, 'replace');
  const c = b.update(station('new', 1, 9));
  assert.deepEqual(list(receive(c, b, receive(b))), list(c));
});

test('a stale keyed copy cannot overwrite a different row after deletion', () => {
  const a = FeatureSet.from([station('a', 1), station('a', 2)], stations);
  const [old, other] = list(a);
  const b = a.remove(old.id);
  const changed = { ...old, properties: other.properties };
  assert.throws(() => b.update(changed), /changed/);
  assert.throws(() => b.update(old.id, changed), /changed/);
  assert.throws(() => b.update(old.id, old), /Unknown/);
  assert.deepEqual(list(b), [other]);
});

test('explicit targets check identity, including aliases and features without IDs', () => {
  const a = FeatureSet.from([point(0), point('07')]);
  assert.equal(a.update('0', point(undefined)), a);
  assert.deepEqual(list(a.update('0', point(0, 5))), [point(0, 5), point('07')]);
  assert.throws(() => a.update('07', point(7)), /changed/);
  const b = FeatureSet.from([station('x', 7)], { key: 'code' });
  assert.equal(b.update('7', station('x', 7)), b);
  assert.throws(() => b.update('07', station('x', 7)), /changed/);
  for (const key of [42, null, ['x', 1], [undefined]]) {
    assert.throws(() => FeatureSet.from([], { key }), /property name/);
  }
});

test('derive IDs from the same snapshot as reactive property values', () => {
  let reads = 0, codes = 0;
  const row = {
    type: 'Feature', geometry: null,
    get properties() {
      ++reads;
      return { line: 'a', get code() { return ++codes; } };
    },
  };
  const a = FeatureSet.from([row], stations).insert(row);
  assert.equal(reads, 2);
  assert.equal(codes, 2);
  for (const feature of a.features()) assert.equal(feature.id, a.idOf(feature.properties));
  reads = codes = 0;
  assert.equal(a.update(row), a);
  assert.equal(reads, 1);
  assert.equal(codes, 1);
});

test('get resolves a selection against each snapshot without scanning the collection', t => {
  const rows = Array.from({ length: 500 }, (_, i) => station('x', i));
  const a = FeatureSet.from(rows, stations);
  const id = a.idOf({ line: 'x', code: 250 });
  const full = t.mock.method(FeatureSet.prototype, 'features');
  const selected = a.get(id);
  assert.equal(selected.id, id);
  assert.throws(() => selected.geometry.coordinates.push(1), TypeError);
  const b = a.update(id, station('x', 250, 12));
  assert.equal(b.get(id).geometry.coordinates[0], 12);
  assert.equal(a.get(id), selected);
  assert.equal(b.remove(id).get(id), undefined);
  assert.equal(FeatureSet.from(rows.toReversed(), stations).get(id).id, id);
  const numeric = FeatureSet.from([point(0), point('00')]);
  assert.equal(numeric.get('0').id, 0);
  assert.equal(numeric.get('00').id, '00');
  assert.equal(full.mock.callCount(), 0);
});

test('an update reads a reactive top-level ID only once', () => {
  const a = FeatureSet.from([point(1), point(2)]);
  let reads = 0;
  const b = a.update({ ...point(1, 3), get id() { return ++reads; } });
  assert.equal(reads, 1);
  assert.deepEqual(list(b), [point(1, 3), point(2)]);
  assert.throws(() => a.insert(point(null)), /Invalid/);
  assert.throws(() => a.update(1, point(null)), /Invalid/);
});

test('the data keeps its identity in frameworks that proxy plain objects', () => {
  const { data } = FeatureSet.from([point(1)]);
  // Svelte's $state wraps a value only if its prototype is one of these.
  assert.ok(![Object.prototype, Array.prototype].includes(Object.getPrototypeOf(data)));
  assert.ok(data instanceof Object);
  assert.equal(String(data), '[object Object]');
  assert.deepEqual(Object.keys(data), ['type', 'features']);
  assert.deepEqual(plain(data), { type: 'FeatureCollection', features: [point(1)] });
  assert.ok(isIndexedCollection(data));
  // A copy is ordinary GeoJSON, which its owner can edit.
  assert.ok(!isIndexedCollection({ ...data }) && !isIndexedCollection(structuredClone(data)));
});

test('automatic IDs survive a maximum ID, occupied negatives and undo', () => {
  const base = FeatureSet.from([point(Number.MAX_SAFE_INTEGER), point(String(Number.MIN_SAFE_INTEGER))]);
  const a = base.insert(point(undefined));
  base.insert(point(-1));
  const b = base.insert(point(undefined));
  assert.equal(list(a).at(-1).id, Number.MIN_SAFE_INTEGER + 1);
  assert.equal(list(b).at(-1).id, Number.MIN_SAFE_INTEGER + 2);
});

test('immutable sources share a captured row array', () => {
  const features = points(128);
  const memo = new WeakMap();
  const a = capture({ features }, undefined, memo);
  const b = capture({ features }, undefined, memo);
  assert.equal(a.features, b.features);
  assert.equal(memo.get(features), a.features);
});

test('large indexed and ordinary collections use bounded transfers', () => {
  const sent = new Map(), received = new Map();
  const submit = (data, batched) => {
    const input = { style: { sources: { s: { type: 'geojson', data } } } };
    const { snapshot, detached } = detachSources(input);
    const wire = encodeSources(sent, snapshot, detached);
    assert.equal(!!wire.batches, batched);
    const parts = [...(wire.batches?.get(0) ?? [])];
    if (batched) assert.ok(parts.length > 1 && parts.every(p => p.length <= 1024));
    const clone = structuredClone(snapshot);
    attachSources(received, clone, structuredClone(wire.sources), [], batched ? new Map([[0, structuredClone(parts.flat())]]) : undefined);
    wire.sent();
    const result = clone.style.sources.s.data;
    assert.equal(isIndexedCollection(result), isIndexedCollection(data));
    assert.equal(result.features.length, data.features.length);
    assert.deepEqual(plain(result.features[5]), plain(data.features[5]));
  };
  const set = FeatureSet.from(points(16384));
  submit(set.data, true);
  submit(set.update(point(5, 5)).data, false);
  submit({ type: 'FeatureCollection', features: points(16384) }, true);
});

test('one patch keeps existing positions and shares unchanged rows across worker snapshots', () => {
  const base = FeatureSet.from(points(1000));
  const next = base.patch({
    upsert: [point(1005), point(991, 9), point(3, 8), point('07')],
    remove: new Set(['8', 990]),
  });
  const expected = base.remove(8).remove(990).insert(point(1005)).update(point(991, 9)).update(point(3, 8)).insert(point('07'));
  assert.deepEqual(list(next), list(expected));
  assert.equal(next.size, 1000);
  assert.equal(next.get(8), undefined);
  assert.equal(next.get(4), base.get(4));
  assert.equal(next.get(445), base.get(445));
  assert.equal(base.get(991).geometry.coordinates[0], 0);
  const delta = diffFeatures(next, base);
  assert.equal(delta.kind, 'patch');
  assert.deepEqual(ids(delta.upsert), [3, 991, 1005, '07']);
  assert.deepEqual(replay(list(base), delta), list(next));
  const wire = transferFeatures(next, base);
  assert.equal(wire.kind, 'patch');
  assert.equal(wire.edits.flatMap(e => e.rows.added).length, 4);
  const before = receive(base);
  const after = receive(next, base, before);
  assert.deepEqual(list(after), list(next));
  assert.deepEqual(plain(diffFeatures(after, before)), plain(delta));
  assert.deepEqual(list(receive(base, next, after)), list(base));
  assert.equal(next.insert(point(undefined)).get(1006).id, 1006);
});

test('patch handles empty blocks, changing the last block and large append streams', () => {
  const base = FeatureSet.from(points(385));
  const trimmed = base.patch({ remove: Array.from({ length: 193 }, (_, i) => 192 + i) });
  const one = base.remove(191);
  const small = one.patch({ remove: Array.from({ length: 193 }, (_, i) => 192 + i), upsert: [point(500)] });
  assert.equal(small.get(500).id, 500);
  assert.equal(one.size, 384);
  assert.deepEqual(ids(list(one)), ids(points(385)).filter(id => id !== 191));
  assert.deepEqual(ids(list(small)), [...ids(points(191)), 500]);
  assert.equal(trimmed.get(191).id, 191);
  assert.equal(base.size, 385);
  assert.deepEqual(ids(list(base)), points(385).map(p => p.id));
  const empty = base.patch({ remove: ids(list(base)) });
  assert.equal(empty.size, 0);
  const grown = empty.patch({ upsert: points(1300).values() });
  assert.deepEqual(list(grown), points(1300));
  assert.equal(grown.get('1299').id, 1299);
  assert.equal(grown.remove(192).get(193).id, 193);
  assert.deepEqual(list(receive(grown, empty, receive(empty))), list(grown));
});

test('patch validates the whole input before reserving IDs and snapshots streamed rows', () => {
  const base = FeatureSet.from([point(7)]);
  assert.equal(base.patch({}), base);
  assert.equal(base.patch({ upsert: [point(7)] }), base);
  assert.throws(() => base.patch({ upsert: [point(99), point('99')] }), /Duplicate/);
  assert.throws(() => base.patch({ remove: ['7', 7] }), /Duplicate/);
  assert.throws(() => base.patch({ remove: '7' }), /collection/);
  assert.throws(() => base.patch({ upsert: [point(7)], remove: ['7'] }), /Duplicate/);
  assert.throws(() => base.patch({ upsert: [point(99)], remove: [2] }), /Unknown/);
  assert.throws(() => base.patch({ upsert: [point(undefined)] }), /Invalid/);
  function* broken() { yield point(Number.MAX_SAFE_INTEGER); throw new Error('stop'); }
  assert.throws(() => base.patch({ upsert: broken() }), /stop/);
  assert.equal(base.insert(point(undefined)).get(8).id, 8);
  const row = point(7, 1);
  function* stream() {
    yield row;
    row.id = 9;
    row.geometry.coordinates[0] = 2;
    yield row;
  }
  const next = base.patch({ upsert: stream() });
  row.geometry.coordinates[0] = 3;
  assert.deepEqual(next.get(7).geometry.coordinates, [1, 0]);
  assert.deepEqual(next.get(9).geometry.coordinates, [2, 0]);
  assert(Object.isFrozen(next.get(9).geometry.coordinates));
});

test('patch derives stable keys once and rejects attempts to rename an existing feature', () => {
  const site = (code, x) => ({ ...point(undefined, x), properties: { code, line: 'A' } });
  const base = FeatureSet.from([site(7, 0)], { key: ['line', 'code'] });
  const id = base.idOf({ line: 'A', code: 7 });
  let reads = 0;
  const changed = { ...site(7, 1), properties: { line: 'A', get code() { return ++reads === 1 ? '7' : 9; } } };
  const next = base.patch({ upsert: [changed, site('07', 2)] });
  assert.equal(reads, 1);
  assert.equal(next.get(id).geometry.coordinates[0], 1);
  assert.equal(next.size, 2);
  assert.throws(() => base.patch({ upsert: [{ ...site(1, 2), id }] }), /key/);
  assert.throws(() => base.patch({ upsert: [site(7, 1), site('7', 2)] }), /Duplicate/);
});

test('projected sources keep revisioned edits across worker transfer, pans and undo', async () => {
  const { invalidateBatches, syncBatches } = await import('../src/projected-batches.ts');
  const from = new Map(), to = new Map();
  const core = {}, commands = [];
  const initial = FeatureSet.from(Array.from({ length: 2050 }, (_, id) => line(id, 0)));
  function line(id, x) {
    return { type: 'Feature', id, properties: {}, geometry: { type: 'LineString', coordinates: [[x, 0], [x, 1]] } };
  }
  function draw(set) {
    const { snapshot, detached } = detachSources({
      style: { sources: { land: { type: 'geojson', data: initial.data } } },
      projectedBatches: { land: { projjson: {}, data: set.data } },
    });
    const wire = encodeSources(from, snapshot, detached);
    const received = structuredClone(snapshot);
    attachSources(to, received, structuredClone(wire.sources));
    wire.sent();
    const sent = commands.length;
    syncBatches(core, received.projectedBatches, json => commands.push(JSON.parse(json)));
    return commands.slice(sent);
  }
  const first = draw(initial);
  assert.deepEqual(first.map(c => c.part), ['begin', 'append', 'append', 'append', 'commit']);
  assert.deepEqual(first.slice(1, 4).map(c => c.features.length), [1024, 1024, 2]);
  assert.deepEqual(draw(initial), []);
  invalidateBatches(core, [{ type: 'update-source-data', id: 'labels' }]);
  const moved = initial.update(line(77, 1));
  assert.deepEqual(draw(moved), [{ source: 'land', base: 5, upsert: [line(77, 1)], remove: [] }]);
  assert.deepEqual(draw(initial), [{ source: 'land', base: 6, upsert: [line(77, 0)], remove: [] }]);
  invalidateBatches(core, [{ type: 'remove-source', id: 'land' }]);
  assert.deepEqual(draw(initial), first);
  syncBatches(core, undefined, json => commands.push(JSON.parse(json)));
  assert.deepEqual(commands.at(-1), { source: 'land', part: 'detach' });
});

const square = (x, y, r = 1) => [[x - r, y - r], [x + r, y - r], [x + r, y + r], [x - r, y + r], [x - r, y - r]];
const shapes = [
  { type: 'LineString', coordinates: [[0, 0], [1, 1], [2, 0], [3, 1]] },
  { type: 'MultiLineString', coordinates: [[[0, 0], [1, 1]], [[2, 2], [3, 3], [4, 4]]] },
  { type: 'Polygon', coordinates: [square(0, 0, 3), square(0, 0)] },
  { type: 'MultiPolygon', coordinates: [[square(0, 0, 3), square(0, 0)], [square(9, 9)]] },
];
const shape = (id, geometry) => ({ type: 'Feature', id, properties: { name: 'a' }, geometry });
const ringsOf = ({ type, coordinates: c }) => type === 'LineString' ? [c] : type === 'MultiPolygon' ? c.flat() : c;

test('moved vertices reach the worker and the renderer without the rest of the feature', async () => {
  const { syncBatches } = await import('../src/projected-batches.ts');
  for (const geometry of shapes) {
    const closed = geometry.type.endsWith('Polygon');
    ringsOf(geometry).forEach((ring, path) => {
      for (let vertex = 0; vertex < ring.length - closed; ++vertex) {
        const first = FeatureSet.from([shape(6, shapes[0]), shape('a', geometry), shape(8, shapes[2])]);
        const edited = structuredClone(geometry);
        const target = ringsOf(edited)[path];
        target[vertex] = [0.1 + 0.2, -7, 5];
        if (closed && vertex === 0) target[target.length - 1] = [0.1 + 0.2, -7, 5];
        const next = first.update(shape('a', edited));
        const receiver = receive(first);
        const wire = structuredClone(transferFeatures(next, first));
        assert.deepEqual(wire.edits, [{ at: 0, moves: [[1, [[path, vertex, [0.1 + 0.2, -7, 5]]]]] }]);
        const received = indexedCollections.get(receiveFeatures(wire, receiver));
        assert.deepEqual(list(received), list(next));
        assert.deepEqual(list(receiver), list(first));
        const [, moved] = [...received.features()];
        assert.ok(Object.isFrozen(moved) && Object.isFrozen(ringsOf(moved.geometry)[path][vertex]));
        const commands = [];
        const core = {};
        const draw = set => {
          syncBatches(core, { s: { projjson: {}, data: set.data } }, json => commands.push(JSON.parse(json)));
          return commands.at(-1);
        };
        draw(receiver);
        const base = commands.length;
        assert.deepEqual(draw(received), { source: 's', upsert: [], remove: [], base, move: [['a', path, vertex, 0.1 + 0.2, -7]] });
        const [x, y] = ringsOf(geometry)[path][vertex];
        assert.deepEqual(draw(receiver).move, [['a', path, vertex, x, y]]);
      }
    });
  }
});

test('other edits send the whole feature', () => {
  const [line, , polygon] = shapes;
  const row = shape(1, polygon);
  const coordinates = edit => { const c = structuredClone(polygon.coordinates); edit(c); return shape(1, { type: 'Polygon', coordinates: c }); };
  assert.deepEqual(vertexMoves(row, structuredClone(row)), []);
  for (const next of [
    { ...row, properties: { name: 'b' } },
    { ...row, properties: {} },
    { ...row, bbox: [0, 0, 1, 1] },
    shape(1, { ...polygon, bbox: [0, 0, 1, 1] }),
    shape(1, { type: 'MultiLineString', coordinates: polygon.coordinates }),
    shape(1, null),
    coordinates(c => c.pop()),
    coordinates(c => c[0].splice(1, 1)),
    // Left open at either end.
    coordinates(c => { c[0][0] = [5, 5]; }),
    coordinates(c => { c[0][4] = [5, 5]; }),
    // Most of the vertices.
    shape(1, { type: 'Polygon', coordinates: [square(1, 0, 3), square(1, 0)] }),
  ]) assert.equal(vertexMoves(row, next), undefined, JSON.stringify(next));
  assert.equal(vertexMoves(point(1), point(1, 2)), undefined);
  assert.equal(vertexMoves(shape(1, null), shape(1, line)), undefined);
});

test('random vertex moves rebuild the edited feature and share what stays', () => {
  let state = 5;
  const below = n => (state = Math.imul(state, 1103515245) + 12345 >>> 0, (state >>> 8) % n);
  let found = 0;
  for (let i = 0; i < 2000; ++i) {
    const before = FeatureSet.from([shape(1, shapes[below(4)])]).get(1);
    const geometry = structuredClone(before.geometry);
    const rings = ringsOf(geometry), closed = geometry.type.endsWith('Polygon');
    for (let n = below(4); n--;) {
      const ring = rings[below(rings.length)];
      const at = below(ring.length - closed);
      ring[at] = [below(5), below(5)];
      if (closed && at === 0) ring[ring.length - 1] = ring[0].slice();
    }
    const after = { ...plain(before), geometry };
    const moves = vertexMoves(before, after);
    if (!moves) continue;
    found += moves.length > 0;
    const rebuilt = moveVertices(before, structuredClone(moves));
    assert.deepEqual(plain(rebuilt), plain(after));
    const paths = new Set(moves.map(m => m[0]));
    ringsOf(before.geometry).forEach((ring, j) => assert.equal(ringsOf(rebuilt.geometry)[j] === ring, !paths.has(j)));
  }
  assert.ok(found > 800, `${found}`);
});
