import {test} from 'node:test';
import assert from 'node:assert/strict';
import {compare, stats} from './bench-cache.ts';

const trace = [{frame: 0, phase: 'pan', pending: false}];
type Frame = [string,number,boolean,number | null];

test('control and candidate alternate and warmups are discarded', () => {
  const order: string[] = [];
  const runner = (side: string, ns: number) => {
    let calls = 0;
    return (): Frame[] => {
      order.push(side);
      return [['pan', calls++ ? ns : 9999, false, null]];
    };
  };
  const pairs = compare(runner('a', 100),runner('b', 105),trace,false);
  assert.equal(pairs.length,20);
  assert.equal(order.join(''),'ab' + 'abba'.repeat(10));
  assert.deepEqual(stats(pairs, 'pan').baseNs,[100,100,100]);
  assert.deepEqual(stats(pairs).headNs,[105,105,105]);
  assert.equal(Math.round(stats(pairs).delta),5);
});

test('a zero median can hide a wide spread across pairs', () => {
  const frames = (n: number): Frame[] => [['pan', n, false, null]];
  const pairs = Array.from({length: 20}, (_, i) => ({
    base: frames(100), head: frames(i % 2 ? 140 : 60)
  }));
  const {delta, q25, q75} = stats(pairs);
  assert.ok(Math.abs(delta) < 1e-10);
  assert.deepEqual([Math.round(q25), Math.round(q75)], [-40, 40]);
});

test('invalid, incomplete or misaligned frames fail the comparison', () => {
  const valid = (): Frame[] => [['pan', 123, false, 64]];
  assert.throws(() => compare(valid,valid,[],true));
  assert.throws(() => compare(valid,() => [],trace,true));
  for (const frame of [['other', 123, false,64],['pan',NaN,false,64],
    ['pan',123,false,null],['pan',123,true,64]] as Frame[]) {
    assert.throws(() => compare(valid,() => [frame],trace,true));
  }
});

test('phase deltas use paired totals, percentiles use individual frames', () => {
  const pairs = [10,100,1000].map((n) => ({
    base: [['pan',n,false,null], ['pan',n,false,null], ['rest',1,false,null]] as Frame[],
    head: [['pan',n,false,null], ['pan',n*1.2,false,null], ['rest',1,false,null]] as Frame[],
  }));
  assert.deepEqual(stats(pairs,'pan').baseNs,[100,1000,1000]);
  assert.equal(Math.round(stats(pairs,'pan').delta),10);
  assert.equal(stats(pairs,'rest').delta,0);
});
