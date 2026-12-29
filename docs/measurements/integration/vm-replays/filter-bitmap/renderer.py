"""Instrument an exported ml2drender cdb97b0 tree for the two fixed z14 fixtures."""
from pathlib import Path
import shutil
import sys

here = Path(__file__).resolve().parent
src = Path("crates/core/src")
inputs = Path(sys.argv[1])
probe = (inputs / "probe.rs").read_text()
stream = (inputs / "delivery.rs").read_text()
common = probe[probe.index("// Only for"):probe.index("    fn prepare(")] + "}\n"
body = stream[stream.index("fn stream("):stream.index("pub(super) fn measure")]
body = body.replace("fs: &[Feature]", "fs: &[crate::mvt::Feature]")
body = body.replace("f.geometry_type.unwrap() as usize].get_or_insert_with(|| eval(geo, f))",
                    """f.ty as usize].get_or_insert_with(|| {
                    let mut feature=Feature::default();
                    feature.geometry_type=crate::expression::GeometryType::from_mvt(f.ty as u32);
                    eval(geo,&feature)
                    })""")
(src / "bitmap_probe.rs").write_text("""
use crate::expression as ml_style_vm;
use ml_style_vm::{EvalContext,Expression,Feature,Properties,Value,compile_filter_expression};
use std::collections::BTreeMap;
use serde_json::Value as J;
""" + common + body + """
thread_local!{
    static PLAN:std::cell::RefCell<(Plan,Vec<usize>)>=Default::default();
    pub(crate) static MODE:std::cell::Cell<u8>=const{std::cell::Cell::new(0)};
}
pub fn setup(doc:&J){
    let mut p=Plan{shared:true,..Default::default()};
    let mut slots=Vec::new();
    for l in doc["layers"].as_array().unwrap(){
        let r=p.build(&l["filter"]);
        let slot=p.roots.iter().position(|&x|x==r).unwrap_or_else(||{p.roots.push(r);p.roots.len()-1});
        slots.push(slot);
    }
    for (k,g) in &p.groups{if k!="$geometry"{p.missing|=eval(g,&Feature::default());}}
    PLAN.with(|cell|*cell.borrow_mut()=(p,slots));
}
pub fn mode(n:u8){MODE.set(n);}
pub(crate) enum ResultRows{Base(ml_style_vm::plan::Matches),Trial(Vec<Vec<usize>>)}
impl ResultRows{
    pub(crate) fn select(fs:&[crate::mvt::Feature],base:impl FnOnce()->ml_style_vm::plan::Matches)->Self{
        if MODE.get()&1==0{return Self::Base(base());}
        PLAN.with(|cell|{let pair=cell.borrow();Self::Trial(stream(&pair.0,fs,&pair.0.roots))})
    }
    pub(crate) fn row(&self,batch:&ml_style_vm::plan::FilterGroup,i:usize)->&[usize]{
        match self{Self::Base(m)=>m.features_for(batch),Self::Trial(rows)=>&rows[PLAN.with(|cell|cell.borrow().1[i])]}
    }
}
""")

def change(path, old, new):
    text = path.read_text()
    assert text.count(old) == 1, old
    path.write_text(text.replace(old, new))

change(src / "lib.rs", "mod mvt;", "mod mvt;\npub mod bitmap_probe;")
render = src / "render/mod.rs"
change(render, "RenderTile), ex::plan::Matches>>", "RenderTile), crate::bitmap_probe::ResultRows>>")
call = "batch.evaluate_many(&env, &tf.layer.features, |f| (&f.properties, geometry_type(f.ty)))"
change(render, call, "crate::bitmap_probe::ResultRows::select(&tf.layer.features,||"+call+")")
change(render, "result.features_for(batch)", "result.row(batch,layer.index)")
marker = "if cached.as_deref().is_some_and(LineBucket::is_empty) {"
change(src / "render/line.rs", marker, """
        if cached.is_none() && crate::bitmap_probe::MODE.get()&2!=0
            && let Some(batch)=layer.filter_batch.as_ref()
            && ctx.filter_matches.borrow().get(&(layer.filter_id,tf.tile))
                .is_some_and(|result|result.row(batch,layer.index).is_empty()){
            tf.store_bucket(key,LineBucket{features:Vec::new(),geom:std::cell::RefCell::new(LineGeom::Raw(RawLines::default())),overscaling:1.});
            continue;
        }
        """ + marker)
shutil.copy(here / "render.rs", src.parent / "examples/bitmap.rs")
