// Run against an unmodified base.wasm. A host-side control for fixed-camera redraw.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {createMapSession, type MapSession, type StyleSpecification} from '../../packages/ml2drender/src/index.ts';

const wasm = await WebAssembly.compile(readFileSync('base.wasm'));
const count = Number(process.argv[2] ?? 10000);
const size = 512, edge = 32, zoom = Number(process.argv[3] ?? 14.95);
const origin = [8802.5 / 16384, 5374.5 / 16384];
type XY = [number, number];
function center([x,y]: XY): XY {
  const scale = 512 * 2 ** zoom;
  const u = origin[0] + (x - size/2) / scale;
  const v = origin[1] + (y - size/2) / scale;
  return [u * 360 - 180, Math.atan(Math.sinh(Math.PI * (1 - 2*v))) * 180/Math.PI];
}
function point(id: number, xy: XY) {
  return {type:'Feature' as const, id, properties:{}, geometry:{type:'Point' as const, coordinates:center(xy)}};
}
const middle: XY = [256,256];
const route: XY[] = [middle, [261,258], [324,311], [240,240], [239,241], [140,360], [435,145], [255,252]];
let seed = 3643;
function random() {
  seed = (Math.imul(seed,1664525) + 1013904223) >>> 0;
  return seed / 2**32;
}
const base: StyleSpecification = {
  version:8,
  sources:{dots:{type:'geojson', data:{type:'FeatureCollection',features:
    Array.from({length:count}, (_,i) => point(i,route[i] ?? [random()*size,random()*size]))}}},
  layers:[{type:'background',id:'paper',paint:{'background-color':'#fffcf0'}},
    {type:'circle',id:'dots',source:'dots',paint:{'circle-color':'#1075ce','circle-opacity':.7,'circle-radius':3}}],
};
function style(xy: XY, markerOnly = false): StyleSpecification {
  return {version:8, sources:{...(markerOnly ? {} : base.sources), marker:{type:'geojson',data:point(42,xy)}},
    layers:[...(markerOnly ? [] : base.layers),
      {id:'marker',source:'marker',type:'circle',paint:{'circle-color':'#eb3322','circle-radius':8}}]};
}
// In this fixture the 8px marker always sits at the center of the patch.
// Only the static 3px circles can fall outside the 4px padded rectangle.
const mode = Number(process.env.TRIAL_MODE ?? 0);
assert([0,1,2].includes(mode));
const candidate = mode ? await WebAssembly.compile(readFileSync('target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm')) : wasm;
const open = (binary = wasm) => createMapSession({wasm:binary, queryable:true, immutable:true, cache:{ttlMs:Infinity}});
const background = open(), full = open(), patch = open(candidate), transparent = open();
async function render(session: MapSession, style: StyleSpecification, width: number, xy: XY) {
  const result = await session.submit({style,view:{zoom,center:center(xy),width,height:width,margin:0}});
  assert.equal(result.status,'applied');
  const frame = await session.render();
  assert(frame && !frame.image.isLoading && !frame.needsRedraw);
  assert(session.present(frame,()=>{}));
  return frame.image.data;
}
const initial = await render(background,base,size,middle);
const retained = initial.slice();
type Pixels = typeof retained;
function copy(xy: XY, src: Pixels, stride: number) {
  const [left,top] = xy.map(x=>x-edge/2);
  for (let y=0;y<edge;y++) {
    const dest = ((top+y)*size+left)*4;
    const start = stride === edge ? y*edge*4 : dest;
    retained.set(src.subarray(start,start+edge*4),dest);
  }
}
function hits(session: MapSession, xy: XY, layers?: string[]) {
  return session.presented.getSnapshot()!.queryRenderedFeatures(xy,{layers}).features.map(f=>[f.layer.id,f.id]);
}
const timings = [[],[]] as number[][];
let old = middle, checks = 0, mixed = 0, mismatch = 0, maxDelta = 0, different = 0;
for (let i=0;i<48;i++) {
  const xy = route[i%route.length];
  const next = style(xy);
  let reference!: Pixels;
  for (const mode of Math.floor(i/route.length)%2 ? [1,0] : [0,1]) {
    const t = process.hrtime.bigint();
    if (mode === 0) reference = await render(full,next,size,middle);
    else {
      const pixels = await render(patch,next,edge,xy);
      copy(old,initial,size);
      copy(xy,pixels,edge);
    }
    if (i>=route.length) timings[mode].push(Number(process.hrtime.bigint()-t)/1e6);
  }
  if (!Buffer.from(reference).equals(Buffer.from(retained))) mismatch++;
  const probes: XY[] = [old,xy,middle,[xy[0]+7,xy[1]],[xy[0]+9,xy[1]],[xy[0]+16,xy[1]]];
  for (const p of probes) {
    const local: XY = [p[0]-xy[0]+edge/2,p[1]-xy[1]+edge/2];
    const top = local.every(x=>x>=0 && x<edge) ? hits(patch,local,['marker']) : [];
    const under = hits(background,p);
    if (top.length && under.length) mixed++;
    assert.deepEqual([...top,...under],hits(full,p));
    checks++;
  }
  // Separate control. Composite a transparent RGBA8 patch over opaque base pixels.
  const marker = await render(transparent,style(xy,true),edge,xy);
  for (let j=0;j<edge*edge;j++) {
    const dst = ((xy[1]-edge/2+Math.floor(j/edge))*size+xy[0]-edge/2+j%edge)*4;
    const alpha = marker[4*j+3];
    let changed = false;
    for (let c=0;c<3;c++) {
      const value = Math.round((alpha*marker[4*j+c]+(255-alpha)*initial[dst+c])/255);
      const delta = Math.abs(reference[dst+c]-value);
      if (delta) changed = true;
      maxDelta = Math.max(maxDelta,delta);
    }
    if (changed) different++;
  }
  old = xy;
}
// A failed presentation must leave the prior frame and its hit records available.
const prev = patch.presented.getSnapshot();
const before = hits(patch,[16,16]);
assert.equal(before[0][0],'marker');
const result = await patch.submit({style:base,view:{zoom,center:center(old),width:edge,height:edge,margin:0}});
assert.equal(result.status,'applied');
const pending = await patch.render();
assert(pending);
assert.throws(()=>patch.present(pending,()=>{ throw new Error('display failed'); }),/display failed/);
assert.equal(patch.presented.getSnapshot(),prev);
assert.deepEqual(hits(patch,[16,16]),before);
assert(patch.present(pending,()=>{}));
assert.deepEqual(hits(patch,[16,16],['marker']),[]);
assert.equal(mismatch,0);
for (const s of [background,full,patch,transparent]) s.dispose();
console.log(JSON.stringify({mode,count,zoom,checks,mixed,mismatch,different,maxDelta,ms:timings.map(t=>{
  t.sort((a,b)=>a-b);
  return {median:t[19],p95:t[37]};
})}));
