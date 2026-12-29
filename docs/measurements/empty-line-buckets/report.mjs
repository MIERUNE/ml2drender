import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import {strict as assert} from 'node:assert';

const dir = process.argv[2] ?? 'pairs';
const median = ns => [...ns].sort((a,b)=>a-b)[Math.floor((ns.length-1)/2)];
const fmt = n => n.toFixed(3);
const hashes = new Map();
let total = 0;
console.log('variant,scenario,pairs,base_cpu_ms,candidate_cpu_ms,paired_cpu_saving_ms,relative_saving_pct,paired_ms_by_process,paired_pct_by_process,base_wall_ms,candidate_wall_ms');
for (const variant of ['line','aa']) {
  const rows = new Map();
  for (let i=1; i<=(variant==='aa'?1:3); ++i) {
    const lines = readFileSync(join(dir,variant+'-'+i+'.ndjson'),'utf8').trim().split('\n').map(JSON.parse);
    const [base,trial,...measurements]=lines;
    assert.equal(['aa','state'].includes(variant),base.id===trial.id);
    assert.equal(measurements.length,variant==='state'?7:8);
    for (const row of measurements) {
      const {scenario,n,sha,cpuUs}=row;
      assert.equal(cpuUs.length,2);
      for(let j=0;j<2;j++) {
        assert.equal(cpuUs[j].length,n);
        assert.equal(median(cpuUs[j]),Math.round(row.cpu[j][1]*1000));
      }
      const key=scenario+'/'+n;
      if(hashes.has(key))assert.equal(hashes.get(key),sha,key);
      hashes.set(key,sha);
      if(!rows.has(scenario))rows.set(scenario,[]);
      rows.get(scenario).push(row);
      if(variant!=='aa')total+=n;
    }
  }
  for (const [scenario,runs] of rows) {
    const p50=(field,index)=>median(runs.map(r=>r[field][index][1]));
    const savings=runs.map(({cpuUs:[a,b]})=>median(a.map((x,i)=>x-b[i]))/1000);
    const percentages=runs.map(({cpuUs:[a,b]})=>median(a.map((x,i)=>(x-b[i])*100/x)));
    console.log([variant,scenario,runs.reduce((sum,r)=>sum+r.n,0),fmt(p50('cpu',0)),fmt(p50('cpu',1)),
      fmt(median(savings)),median(percentages).toFixed(2),savings.map(fmt).join(' '),
      percentages.map(x=>x.toFixed(2)).join(' '),fmt(p50('ms',0)),fmt(p50('ms',1))].join(','));
  }
}
console.error(total+' paired frames (excluding A/A)');
