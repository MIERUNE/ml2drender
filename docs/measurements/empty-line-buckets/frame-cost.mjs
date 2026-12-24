import { readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { Session } from 'node:inspector/promises';
import { deepStrictEqual, ok } from 'node:assert/strict';
import { createHash } from 'node:crypto';

// node --no-liftoff --no-wasm-lazy-compilation frame-cost.mjs trace|profile|pair repo variant-or-dash [scenario,...] [rounds]
// A root can be jsRepo@wasmRepo. This allows identical Wasm for the TS experiment.
const [mode, base, alt, list, count] = process.argv.slice(2);
ok(['trace','profile','pair'].includes(mode));
const roots = mode === 'pair' ? [base, alt] : [base];
const src = (root, path) => import(pathToFileURL(resolve(root, path)));
const {trajectory} = await src(base.split('@')[0], 'examples/browser/replay/trajectory.ts');
const assets = join(base.split('@')[0], 'fixtures/render/assets');
const files = new Map();
async function loadResource(url) {
  if (!url.startsWith('local://')) throw Error(url);
  if (!files.has(url)) {
    const file = decodeURIComponent(url.slice(8)).replace(/^glyphs\/Open Sans (Regular|Italic),Arial Unicode MS Regular\//,'glyphs/Noto Sans Regular/');
    if (file.includes('..') || !/^(tiles|sprites|glyphs)\//.test(file)) throw Error(file);
    files.set(url, readFileSync(join(assets,file)));
  }
  return files.get(url);
}
const wasmPath = 'target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm';
const mods = new Map();
const variants = [];
for(const root of roots){
  const data = readFileSync(join(root.split('@').at(-1), wasmPath));
  const id = createHash('sha256').update(data).digest('hex');
  if (!mods.has(id)) mods.set(id, new WebAssembly.Module(data));
  variants.push({wasm:mods.get(id),MapRenderer:(await src(root.split('@')[0], 'packages/ml2drender/src/index.ts')).MapRenderer});
  console.log(JSON.stringify({root,id,bytes:data.length,node:process.version,arch:process.arch}));
}
// Use the same animation timestamps for every replay.
let now = 0;
performance.now = () => now;
const frames = [...trajectory(60)];
const view = frames[0].view;
// Rotate through the four z14 tile centers, with one real MVT per view.
const centers = [[8802,5374],[8803,5374],[8803,5375],[8802,5375]].map(([x,y])=>({
  ...view, center:[(x+.5)/16384*360-180, Math.atan(Math.sinh(Math.PI*(1-2*(y+.5)/16384)))*180/Math.PI]
}));
// Extract the actual building IDs (MVT Tile.layers, Layer.name/features, Feature.id).
function fields(buf) {
  let p=0;
  function v(){let n=0,m=1,b;do{b=buf[p++];n+=(b&127)*m;m*=128;}while(b&128);return n;}
  const out=[];
  while(p<buf.length) {
    const tag=v(), k=tag>>3;
    switch(tag&7){
      case 0:out.push([k,v()]);break;
      case 1:p+=8;break;
      case 2:{const len=v();out.push([k,buf.subarray(p,p+len)]);p+=len;break;}
      case 5:p+=4;break;
      default:throw Error('wire type');
    }
  }
  return out;
}
function buildingIds() {
  const ids = new Set();
  for (const x of [8802,8803]) for(const y of [5374,5375]) {
    const tile=readFileSync(join(assets,'tiles','14-'+x+'-'+y+'.mvt'));
    for(const [k,b] of fields(tile)) if(k===3){
      const layer=fields(b);
      if(layer.find(([k])=>k===1)?.[1].toString()!=='building')continue;
      for (const [key,feature] of layer) if(key===2){
        const id=fields(feature).find(([k])=>k===1)?.[1];
        if(Number.isSafeInteger(id))ids.add(id);
      }
    }
  }
  return [...ids];
}
const ids=buildingIds();
let focus;
function overrides(selected) {
  return {featureState:selected.map(id=>({source:'maplibre',sourceLayer:'building',id,state:{selected:true}}))};
}
// Pick one building whose selection visibly changes this view, outside timing.
async function visibleId(style) {
  const {MapRenderer,wasm}=variants[0];
  const r=await MapRenderer.init(style,{wasm,loadResource,cache:{ttlMs:Infinity}});
  const normal=Buffer.from((await r.renderView(view)).data);
  const changes=async ids=>!normal.equals(Buffer.from((await r.renderView(view,overrides(ids))).data));
  let candidates=ids;
  while(candidates.length>1) {
    const p=Math.floor(candidates.length/2);
    candidates=await changes(candidates.slice(0,p))?candidates.slice(0,p):candidates.slice(p);
  }
  ok(await changes(candidates),'No visible building');
  return candidates[0];
}
const quantile=(v,q)=>[...v].sort((a,b)=>a-b)[Math.ceil(v.length*q)-1];
const round=x=>Math.round(x*1000)/1000;
const tick=()=>process.hrtime.bigint();
const elapsed=start=>Number(tick()-start)/1e6;
const stats = xs=>[.25,.5,.75,.95].map(q=>round(quantile(xs,q)));
function trace(r) {
  let spans={};
  const w=r.backend.wasm;
  const exports={...w};
  for(const k of Object.keys(w)) if(typeof w[k]==='function' && k.startsWith('renderer_')){
    exports[k]=(...args)=>{
      const e=spans[k]??={n:0,ms:0};
      const start=process.threadCpuUsage();
      const v=w[k](...args);
      const cpu=process.threadCpuUsage(start);
      e.ms+=(cpu.user+cpu.system)/1000; e.n++;
      return v;
    };
  }
  r.backend.wasm=exports;
  return (n)=>{
    const results={};
    for(const [k,e] of Object.entries(spans)) results[k.slice(9)]=[round(e.n/n),round(e.ms/n)];
    spans={};return results;
  };
}
async function profile(render,n) {
  const session=new Session();
  session.connect();
  await session.post('Profiler.enable');
  await session.post('Profiler.setSamplingInterval',{interval:150});
  await session.post('Profiler.start');
  for(let i=0;i<n;i++)await render(i);
  const {profile}=await session.post('Profiler.stop');
  session.disconnect();
  const hits=new Map();
  for(const node of profile.nodes){
    const name=node.callFrame.functionName;
    hits.set(name,(hits.get(name)??0)+node.hitCount);
  }
  const samples=profile.samples.length;
  const fillHits=[...hits].reduce((s,[k,h])=>s+(k.includes('draw_fill')?h:0),0);
  return {samples,fillHits,fillPct:round(100*fillHits/samples),
    self:[...hits].sort((a,b)=>b[1]-a[1]).slice(0,18).map(([k,h])=>[round(100*h/samples),k.slice(-135)])};
}
for(const scenario of (list||'still,pan,zoom,rotate,fresh,state1,state100,state1000,toggle1000').split(',')){
  const [styleName,kind]=scenario.includes('/')?scenario.split('/'):['bright',scenario];
  const style=JSON.parse(readFileSync(join(assets,'styles',styleName+'-v9.json'),'utf8'));
  style.sources.maplibre={type:'vector',tiles:['local://tiles/{z}-{x}-{y}.mvt'],maxzoom:14};
  const size=Number(kind.match(/\d+/)?.[0]||0);
  const moveTiles=kind==='switch'||kind==='revisit';
  const fresh=kind.startsWith('fresh') || kind==='switch';
  const sequence=frames.filter(f=>f.phase===kind.replace(/\d+/,''));
  const changes=kind.startsWith('toggle');
  let states;
  if(size) {
    ok(ids.length>=size, 'Only '+ids.length+' building IDs');
    const l=style.layers.find(l=>l.id==='building');
    // The legacy color function is at its first stop throughout the pan (z15.25).
    const [[z0,c0]]=l.paint['fill-color'].stops;
    ok(view.zoom<=z0 && (!sequence.length || sequence.every(f=>f.view.zoom<=z0)));
    l.paint['fill-color']=['case',['boolean',['feature-state','selected'],false],'#f40000',c0];
    focus??=await visibleId(style);
    const other=ids.filter(id=>id!==focus);
    const selected=[focus,...Array.from({length:size-1},(_,j)=>other[Math.floor(j*other.length/(size-1))])];
    states=[overrides(selected),overrides(selected)];
    states[1].featureState[0].state.selected=false;
  }
  const n=Number(count||(mode==='profile'?180:moveTiles?64:fresh?30:120));
  now=0;
  const rs=await Promise.all(variants.map(({wasm,MapRenderer})=>MapRenderer.init(style,{wasm,loadResource,cache:{ttlMs:Infinity,tiles:fresh?'none':'lru'},symbolFadeDuration:sequence.length?180:0})));
  const get=mode==='trace'?trace(rs[0]):undefined;
  const draws=rs.map(r=>(i)=>{
    now=(i+1)*1000/60;
    const camera=moveTiles?centers[i%4]:sequence.length?sequence[i%sequence.length].view:view;
    return r.renderView(camera,states?.[changes?i%2:0]);
  });
  const first=await Promise.all(draws.map(draw=>draw(0)));
  if(get)console.log(JSON.stringify({scenario,first:get(1)}));
  if(first.length===2)deepStrictEqual(first[0].data,first[1].data);
  if(size){
    const normal=await rs[0].renderView(view);
    ok(!Buffer.from(normal.data).equals(Buffer.from(first[0].data)),'state had no effect');
    if(changes){
      const original=Buffer.from(first[0].data);
      ok(!original.equals(Buffer.from((await rs[0].renderView(view,states[1])).data)),'toggle had no effect');
    }
    await draws[0](0);
  }
  const warm=moveTiles?8:fresh?5:sequence.length||15;
  for(let i=0;i<warm;i++)for(const draw of draws)await draw(i);
  if(get)get(warm);
  const render=(i)=>draws[0](i+warm);
  if(mode==='profile'){console.log(JSON.stringify({scenario,...await profile(render,n)}));continue;}
  const ms=rs.map(()=>[]),cpu=rs.map(()=>[]);
  const hash=createHash('sha256');
  for(let i=0;i<n;i++) {
    let previous;
    // ABBA order, so each camera appears in both positions on two passes.
    const shift=moveTiles?4:60;
    for(const index of (i+Math.floor(i/shift))%2?[...draws.keys()].reverse():draws.keys()){
      const cpuStart=process.threadCpuUsage();
      const start=tick();
      const image=await draws[index](warm+i);
      ms[index].push(elapsed(start));
      const {user,system}=process.threadCpuUsage(cpuStart);
      cpu[index].push((user+system)/1000);
      if(previous)deepStrictEqual(previous,image.data);
      previous=image.data;
    }
    hash.update(previous);
  }
  const diff=xs=>xs[1]&&stats(xs[0].map((a,i)=>a-xs[1][i]));
  console.log(JSON.stringify({scenario,n,ms:ms.map(stats),cpu:cpu.map(stats),wallSaving:diff(ms),cpuSaving:diff(cpu),
    trace:get?.(n),sha:hash.digest('hex'),cpuUs:mode==='pair'?cpu.map(v=>v.map(x=>Math.round(x*1000))):undefined}));
}
