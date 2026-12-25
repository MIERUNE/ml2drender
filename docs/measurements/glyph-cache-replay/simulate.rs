use quick_cache::{Weighter, unsync::Cache}; use std::collections::{BTreeMap,HashMap,HashSet};
type K=(u8,u32); // font, code point
#[derive(Clone)] struct Glyph{key:K,w:u64} struct Tile{set:String,z:u32,glyphs:Vec<Glyph>,ranges:Vec<((u8,u32),u64)>}
#[derive(Clone)] struct W; impl Weighter<K,u64> for W{fn weight(&self,_:&K,v:&u64)->u64{*v}}
struct Lru<Q>{m:HashMap<Q,(u64,u64)>,o:BTreeMap<u64,Q>,t:u64,size:u64,cap:u64}
impl<Q:Copy+Eq+std::hash::Hash> Lru<Q>{fn new(cap:u64)->Self{Self{m:HashMap::new(),o:BTreeMap::new(),t:0,size:0,cap}}
 fn get(&mut self,k:&Q)->bool{let Some(e)=self.m.get_mut(k)else{return false};self.o.remove(&e.0);self.t+=1;e.0=self.t;self.o.insert(self.t,*k);true}
 fn put(&mut self,k:Q,w:u64){if w>self.cap{return} self.t+=1;self.m.insert(k,(self.t,w));self.o.insert(self.t,k);self.size+=w;while self.size>self.cap{let(_,q)=self.o.pop_first().unwrap();self.size-=self.m.remove(&q).unwrap().1}}}
enum C{L(Lru<K>),Q(Cache<K,u64,W>)} impl C{fn get(&mut self,k:&K)->bool{match self{C::L(l)=>l.get(k),C::Q(q)=>q.get(k).is_some()}} fn put(&mut self,k:K,w:u64){match self{C::L(l)=>l.put(k,w),C::Q(q)=>q.insert(k,w)}}}
fn main(){let text=std::fs::read_to_string(std::env::args().nth(1).expect("trace file")).unwrap();let mut tiles:Vec<Tile>=vec![];let mut fonts:Vec<String>=vec![];
 for l in text.lines(){if let Some(h)=l.strip_prefix("# "){let p:Vec<_>=h.split(' ').collect();tiles.push(Tile{set:p[0].into(),z:p[1].parse().unwrap(),glyphs:vec![],ranges:vec![]});continue}
  let p:Vec<_>=l.split('\t').collect();let f=fonts.iter().position(|x|x==p[0]).unwrap_or_else(||{fonts.push(p[0].into());fonts.len()-1})as u8;let t=tiles.last_mut().unwrap();
  t.ranges.push(((f,p[1].parse().unwrap()),p[2].parse().unwrap()));
  for g in p[3].split_whitespace(){let(a,b)=g.split_once(':').unwrap();let b:i64=b.parse().unwrap();t.glyphs.push(Glyph{key:(f,a.parse().unwrap()),w:if b<0{48}else{b as u64+144}})}}
 println!("fonts {fonts:?}");
 let mut sets:Vec<String>=vec![];for t in &tiles{if !sets.contains(&t.set){sets.push(t.set.clone())}}
 for s in &sets{let v:Vec<_>=tiles.iter().filter(|t|&t.set==s).collect();let u:HashMap<K,u64>=v.iter().flat_map(|t|t.glyphs.iter().map(|g|(g.key,g.w))).collect();
  let mut n:Vec<usize>=v.iter().map(|t|t.ranges.len()).collect();n.sort();let mut g:Vec<usize>=v.iter().map(|t|t.glyphs.len()).collect();g.sort();
  println!("{s:9} z{} tiles {:4} ranges/tile med {:3} max {:3} | glyphs/tile med {:4} max {:4} | range MB/tile avg {:.2} | unique glyphs {:5} = {:.2} MB",v[0].z,v.len(),n[n.len()/2],n[n.len()-1],g[g.len()/2],g[g.len()-1],v.iter().flat_map(|t|t.ranges.iter().map(|r|r.1)).sum::<u64>()as f64/v.len()as f64/1e6,u.len(),u.values().sum::<u64>()as f64/1048576.)}
 let idx=|f:&dyn Fn(&Tile)->bool|->Vec<usize>{(0..tiles.len()).filter(|&i|f(&tiles[i])).collect()};
 let mut seed=0x9e3779b97f4a7c15u64;let mut rnd=move||{seed^=seed<<13;seed^=seed>>7;seed^=seed<<17;seed};
 let mut mixed=idx(&|_|true);for i in (1..mixed.len()).rev(){let j=(rnd()%(i as u64+1))as usize;mixed.swap(i,j)}
 // interleaved users: each walks its own city in order, turns taken at random
 let mut q:Vec<Vec<usize>>=sets.iter().map(|s|{let mut v=idx(&|t|&t.set==s);v.reverse();v}).collect();let mut users=vec![];while q.iter().any(|v|!v.is_empty()){let live:Vec<usize>=(0..q.len()).filter(|&i|!q[i].is_empty()).collect();let i=live[(rnd()%live.len()as u64)as usize];users.push(q[i].pop().unwrap())}
 let seqs=[("Tokyo z14 in order",idx(&|t|t.set=="tokyo14")),("Tokyo z16 in order",idx(&|t|t.set=="tokyo16")),("areas interleaved",users),("all shuffled",mixed)];
 for(name,s) in &seqs{let u:HashMap<K,u64>=s.iter().flat_map(|&i|tiles[i].glyphs.iter().map(|g|(g.key,g.w))).collect();
  let base_r:usize=s.iter().map(|&i|tiles[i].ranges.len()).sum();let base_b:u64=s.iter().flat_map(|&i|tiles[i].ranges.iter().map(|r|r.1)).sum();
  println!("\n{name}: {} tiles, all glyphs {:.1} MB; today {:.1} range requests and {:.2} MB per tile",s.len(),u.values().sum::<u64>()as f64/1048576.,base_r as f64/s.len()as f64,base_b as f64/s.len()as f64/1e6);
  println!("  policy              hit%  ranges/tile  MB/tile  tiles with no glyph request");
  for mb in [0.5f64,1.,2.,4.,8.,16.]{let cap=(mb*1048576.)as u64;
   for kind in ["lru","quick_cache"]{let mut c=if kind=="lru"{C::L(Lru::new(cap))}else{C::Q(Cache::with_weighter(cap,W))};
    let(mut h,mut n,mut r,mut b,mut z)=(0u64,0u64,0usize,0u64,0usize);
    for &i in s{let t=&tiles[i];let mut miss=HashSet::new();let mut put=vec![];for g in &t.glyphs{n+=1;if c.get(&g.key){h+=1}else{miss.insert((g.key.0,g.key.1/256));put.push(g)}}for g in put{c.put(g.key,g.w)}
     r+=miss.len();b+=t.ranges.iter().filter(|x|miss.contains(&x.0)).map(|x|x.1).sum::<u64>();z+=miss.is_empty()as usize}
    println!("  glyphs {kind:11} {mb:4} MB {:5.1} {:8.1} {:9.2} {:6.0}%",h as f64/n as f64*100.,r as f64/s.len()as f64,b as f64/s.len()as f64/1e6,z as f64/s.len()as f64*100.)}
   let mut c=Lru::new(cap);let(mut r,mut b,mut z)=(0,0u64,0);for &i in s{let mut m=0;for(k,w) in &tiles[i].ranges{if !c.get(k){m+=1;b+=w;c.put(*k,*w)}}r+=m;z+=(m==0)as usize}
   println!("  raw range files LRU {mb:4} MB     - {:8.1} {:9.2} {:6.0}%",r as f64/s.len()as f64,b as f64/s.len()as f64/1e6,z as f64/s.len()as f64*100.)}}}
