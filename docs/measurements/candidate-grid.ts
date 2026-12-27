// Use only with the temporary Wasm experiment in candidate-grid.patch.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {MapRenderer} from '../../packages/ml2drender/src/index.ts';
import type {StyleSpecification, View} from '../../packages/ml2drender/src/api.ts';

const wasm = await WebAssembly.compile(readFileSync('target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm'));
const [kind, n, order, stage, color = 'fixed'] = process.argv.slice(2);
const count = Number(n);
const sourceTest = stage === 'source';
const geo = kind === 'geojson';
const ordered = order === 'ordered';
const modes = sourceTest ? [0, 4, 5] : [0, 1, 2, 3];
const zoom = 14.95, side = 896, size = 512 * 2 ** (zoom - 14);
const origin = [8802.5 / 16384, 5374.5 / 16384];
function lngLat(x: number, y: number): [number, number] {
  return [x * 360 - 180, Math.atan(Math.sinh(Math.PI * (1 - 2 * y))) * 180 / Math.PI];
}
function varint(n: number) {
  const a = [];
  while (n >= 128) { a.push((n & 127) | 128); n >>>= 7; }
  return [...a, n];
}
let seed = 16372;
function random() {
  seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
  return seed / 2 ** 32;
}
const points = Array.from({length: count}, (_, id) => ({
  id, u: Math.round(4096 + (random() * 936 - 452) / size * 8192),
  v: Math.round(4096 + (random() * side - side / 2) / size * 8192),
}));
if (ordered) points.sort((a,b) => a.u - b.u);
function tile() {
  const body = Buffer.concat([Buffer.from([120, 2, 10, 1, 112, 40, ...varint(8192)]),
    ...points.map(({id, u, v}) => {
      const g = [9, ...varint(2*u), ...varint(2*v)];
      const f = [8, ...varint(id), 24, 1, 34, g.length, ...g];
      return Buffer.from([18, f.length, ...f]);
    })]);
  return Buffer.concat([Buffer.from([26, ...varint(body.length)]), body]);
}
const data = geo ? Buffer.from(JSON.stringify({type: 'FeatureCollection', features: points.map(({id,u,v}) => ({
  type: 'Feature', id, properties: {}, geometry: {type:'Point', coordinates:
    lngLat(origin[0] + (u-4096) / 2**27, origin[1] + (v-4096) / 2**27)},
}))})) : tile();
const style: StyleSpecification = {
  version: 8, sources: {s: geo ? {type:'geojson', data:'local://points', maxzoom:18}
    : {type:'vector', tiles:['local://{z}/{x}/{y}.pbf'], maxzoom:14}},
  layers: [{id:'bg', type:'background', paint:{'background-color':'#eee'}},
    {id:'points', type:'circle', source:'s', ...(geo ? {} : {'source-layer':'p'}),
      paint:{'circle-radius':3, 'circle-opacity':.65, 'circle-color':color === 'fixed' ? '#2077cc'
        : ['case',['==',['%',['id'],2],0],'#2077cc','#ef3355']}}],
};
let loads = 0;
async function open(binary: WebAssembly.Module) {return MapRenderer.init(style, {wasm:binary, cache:{ttlMs:Infinity,tiles:sourceTest ? 'none':'lru'},
  async loadResource(url) {
    assert.equal(url, geo ? 'local://points' : 'local://14/8802/5374.pbf');
    loads++;
    return data;
  }});}
const r = await open(wasm);
const baseline = await open(await WebAssembly.compile(readFileSync('base.wasm')));
const api = (r as unknown as {backend:{wasm:{trial_mode(m:number):number; memory:WebAssembly.Memory}}}).backend.wasm;
const samples = new Map<number, number[]>();
function percentile(a:number[], f:number) {
  return +a.toSorted((x,y)=>x-y)[Math.ceil(a.length*f)-1].toFixed(4);
}
const results = [];
for (const width of sourceTest ? [512] : [8, 896]) {
  const frames = new Map<number, Buffer>();
  const zoomHere = sourceTest ? 18.95 : zoom;
  const views: View[] = Array.from({length:4}, (_,j) => ({
    width, height:sourceTest ? width : side, zoom:zoomHere, bearing:0, pixelRatio:1, margin:0,
    center:sourceTest ? lngLat(origin[0]+(j-1.5)/2**18, origin[1]+.5/2**18)
      : lngLat(origin[0]+((j+1)*8+(side-width)/2)/(512*2**zoomHere),origin[1]),
  }));
  const lengths = new Map<number,number[]>();
  for (const mode of modes) { samples.set(mode, []); lengths.set(mode, []); }
  for (const [index, view] of views.entries()) frames.set(index,Buffer.from((await baseline.renderView(view)).data));
  for (let i=0;i<28;i++) {
    const view = views[i%4];
    for (let j=0;j<modes.length;j++) {
      const mode = modes[(j+Math.floor(i/4))%modes.length];
      api.trial_mode(mode);
      const start = process.hrtime.bigint();
      const image = await r.renderView(view);
      const ms = Number(process.hrtime.bigint()-start)/1e6;
      const rows = api.trial_mode(0);
      if (i>=4) { samples.get(mode)!.push(ms); lengths.get(mode)!.push(rows); }
      assert(!image.isLoading);
      assert(frames.get(i%4)!.equals(new Uint8Array(image.data.buffer,image.data.byteOffset,image.data.byteLength)), 'pixel mismatch '+[kind,n,order,stage,width,i,mode]);
    }
  }
  for (const mode of modes) {
    const a=samples.get(mode)!;
    const lengthsHere=lengths.get(mode)!;
    results.push({width,mode,median:percentile(a,.5),p95:percentile(a,.95),
      rows:lengthsHere.reduce((a,b)=>a+b,0)/lengthsHere.length});
  }
}
baseline.dispose();
assert.equal(loads,2);
console.log(JSON.stringify({kind,count,order,stage,color,pages:api.memory.buffer.byteLength/65536,results}));
r.dispose();
