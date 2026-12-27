// Bundled and served by run.mjs. Delays are simulated in the page, after all fixtures are cached.
import { MapRenderer } from '@src/index.ts';
import { ideographs } from '@src/ideographs.ts';
const med=(a:number[])=>{a=[...a].sort((x,y)=>x-y);return (a[(a.length-1)>>1]+a[a.length>>1])/2};
const sleep=(ms:number)=>new Promise(r=>setTimeout(r,ms));
const tileRe=/\/14\/(\d+)\/(\d+)\.(pbf|mvt)$/, glyphRe=/\d+-\d+\.pbf$/;
const files=new Map<string,Uint8Array|null>();
async function get(url:string){ if(!files.has(url)){const r=await fetch('/f?u='+encodeURIComponent(url)); files.set(url,r.status===204?null:new Uint8Array(await r.arrayBuffer()));} return files.get(url)!; }
function rnd(s:string){let h=2166136261;for(let i=0;i<s.length;i++){h^=s.charCodeAt(i);h=Math.imul(h,16777619);}h^=h>>>16;h=Math.imul(h,0x85ebca6b);h^=h>>>13;h=Math.imul(h,0xc2b2ae35);h^=h>>>16;return ((h>>>0)+1)/4294967297;}
const lag=(seed:number,url:string)=>50*Math.exp(.6*Math.sqrt(-2*Math.log(rnd(seed+'a'+url)))*Math.cos(2*Math.PI*rnd(seed+'b'+url)));
const wasm=await WebAssembly.compileStreaming(fetch('/w.wasm'));
const view={center:[14552.5*360/16384-180,Math.atan(Math.sinh(Math.PI*(1-2*6452.5/16384)))*180/Math.PI] as [number,number],zoom:14,width:1536,height:1536,pixelRatio:1};
const out:any={}; const shots:any={};
for(const name of ['liberty','americana']){
  const style=await (await fetch('/s/'+name)).json(); const modes=['range','local-cold','local-warm']; const rows:any=Object.fromEntries(modes.map(m=>[m,[]])); const hashes:any={};
  for(let seed=-1;seed<14;seed++) for(let q=0;q<3;q++){
    const mode=modes[(q+seed+3)%3]; if(mode==='local-cold'){(ideographs as any).glyphs.clear();(ideographs as any).rasterizers.clear();}
    if(mode==='local-warm'&&!(ideographs as any).glyphs.size) continue;
    let calls=0,cpu=0;const draw=ideographs.draw;(ideographs as any).draw=function(...a:any[]){const t=performance.now();const v=(draw as any).apply(this,a);cpu+=performance.now()-t;return v;};
    const r=await MapRenderer.init(style,{wasm,overlapGlyphs:true,imageDecoder:'wasm',localIdeographFontFamily:mode==='range'?false:'sans-serif',localIdeographLang:'ja',
      loadResource:async(u:string)=>{const net=tileRe.test(u)||glyphRe.test(u);if(glyphRe.test(u))calls++;const d=await get(u);if(net&&seed>=0)await sleep(lag(seed,u));return d;}});
    const t=performance.now();const img=await r.renderView(view);const wall=performance.now()-t;r.dispose();(ideographs as any).draw=draw;
    const h=[...new Uint8Array(await crypto.subtle.digest('SHA-256',img.data))].slice(0,4).join('.'); const k=mode==='range'?'range':'local';(hashes[k]??=new Set()).add(h);
    if(!shots[name+k]){const c=new OffscreenCanvas(1536,1536);c.getContext('2d')!.putImageData(new ImageData(img.data as any,1536,1536),0,0);shots[name+k]=1;await fetch('/shot/'+name+'-'+k,{method:'POST',body:await c.convertToBlob()});}
    if(seed>=0) rows[mode].push({wall,calls,cpu});
  }
  out[name]={hash:Object.fromEntries(Object.entries(hashes).map(([k,v]:any)=>[k,v.size])),...Object.fromEntries(modes.map(m=>[m,{n:rows[m].length,ms:+med(rows[m].map((r:any)=>r.wall)).toFixed(1),calls:med(rows[m].map((r:any)=>r.calls)),drawMs:+med(rows[m].map((r:any)=>r.cpu)).toFixed(1)}]))};
}
await fetch('/done',{method:'POST',body:JSON.stringify(out,null,1)});
