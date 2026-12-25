// Renders each tile with a throwaway renderer and records the glyphs it asked for.
import {createHash} from 'node:crypto'; import {existsSync,readFileSync,writeFileSync,mkdirSync} from 'node:fs';
// Usage: node collect.ts <package directory built with recorder.patch>/ <style.json>, with a cache/ directory in the working directory.
const [,,R,styleFile]=process.argv;
const {MapRenderer}=await import(R+'src/index.ts'); const wasm=await WebAssembly.compile(readFileSync(R+'wasm/ml2drender_wasm.wasm'));
const style=JSON.parse(readFileSync(styleFile,'utf8')); delete style.sources.hillshadeSource; style.layers=style.layers.filter((l:any)=>l.source!=='hillshadeSource');
const net={files:0,bytes:0,missing:0}; let active=0; const queue:(()=>void)[]=[]; const flight=new Map<string,Promise<Uint8Array|null>>();
async function get(url:string):Promise<Uint8Array|null>{const f='cache/'+createHash('sha1').update(url).digest('hex');
 if(existsSync(f)){const b=readFileSync(f);return b.length?new Uint8Array(b):null}
 if(!flight.has(url))flight.set(url,(async()=>{if(active>=8)await new Promise<void>(r=>queue.push(r));active++;
  try{const r=await fetch(url,{signal:AbortSignal.timeout(20000)});if(r.status!==404&&r.status!==204&&!r.ok)throw Error(r.status+' '+url);const b=r.status===200?new Uint8Array(await r.arrayBuffer()):new Uint8Array();net.files++;net.bytes+=b.length;if(!b.length)net.missing++;writeFileSync(f,b);return b.length?b:null}
  finally{active--;queue.shift()?.();flight.delete(url)}})());return flight.get(url)!}
const xy=(z:number,lng:number,lat:number)=>{const n=2**z,s=Math.sin(lat*Math.PI/180);return [Math.floor((lng+180)/360*n),Math.floor((.5-Math.log((1+s)/(1-s))/(4*Math.PI))*n)]};
const jobs:any[]=[]; const grid=(name:string,z:number,lng:number,lat:number,w:number)=>{const [x,y]=xy(z,lng,lat);for(let j=0;j<w;j++)for(let i=0;i<w;i++)jobs.push({name,z,x:x-(w>>1)+i,y:y-(w>>1)+j})};
grid('tokyo14',14,139.7671,35.6812,12); grid('tokyo16',16,139.7671,35.6812,14);
for(const [n,a,b] of [['sapporo',141.3538,43.0686],['kyoto',135.7681,35.0116],['osaka',135.4959,34.7025],['fukuoka',130.4017,33.5902],['naha',127.6809,26.2124],['sendai',140.8824,38.2601]] as const)grid(n,14,a,b,6);
grid('kanto10',10,139.6,35.8,6); grid('kinki10',10,135.6,34.8,4); grid('kanto12',12,139.6,35.7,6); grid('newyork',14,-74.0088,40.7115,4);
const out:any[]=[]; const t0=performance.now(); let next=0;
async function worker(){while(next<jobs.length&&performance.now()-t0<50000){const job=jobs[next++];
 // warm the files with overlap, but trace one render at a time
 const loadResource=(u:string)=>get(u);const o={wasm,imageDecoder:'wasm',cache:{ttlMs:0},loadResource} as any;
 const r=await MapRenderer.init(style,o);await r.renderTile({z:job.z,x:job.x,y:job.y,tileSize:512});r.dispose();job.warm=true;}}
await Promise.all(Array.from({length:6},worker));
const ready=jobs.filter(j=>j.warm); const probe:any=await MapRenderer.init(style,{wasm,cache:{ttlMs:0}} as any);const w=probe.backend.wasm;w.glyph_trace();
for(const j of ready){const r=await MapRenderer.init(style,{wasm,imageDecoder:'wasm',cache:{ttlMs:0},loadResource:get} as any);await r.renderTile({z:j.z,x:j.x,y:j.y,tileSize:512});r.dispose();
 w.glyph_trace();const text=new TextDecoder().decode(new Uint8Array(w.memory.buffer,w.out_ptr(),w.out_len()));out.push(`# ${j.name} ${j.z} ${j.x} ${j.y}\n${text}`)}
writeFileSync('trace.txt',out.join(''));console.log('jobs',jobs.length,'done',ready.length,net,'s',((performance.now()-t0)/1000).toFixed(0));
