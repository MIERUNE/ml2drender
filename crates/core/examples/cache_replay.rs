//! Native and wasm32 replay of a synthetic camera trace. No cache instrumentation.
use ml2d_render::{Renderer, View};
#[path = "support/camera.rs"]
mod camera;

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "bench")]
unsafe extern "C" {
    safe fn now() -> f64;
    safe fn report(ptr: *const u8, len: usize);
}

#[cfg(not(target_arch = "wasm32"))]
fn now() -> f64 {
    use std::time::Instant;
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.
}

#[cfg_attr(target_arch = "wasm32", unsafe(no_mangle))]
pub extern "C" fn run_replay() {
    let scene = camera::Scene::new();
    let mut renderer = scene.renderer();
    let mut rows = Vec::with_capacity(scene.steps.len());
    for &step in &scene.steps {
        let start = now();
        let (pixels, pending) = std::hint::black_box(scene.frame(&mut renderer, step));
        let ns = (now() - start) * 1e6;
        #[cfg(target_arch = "wasm32")]
        let pages = Some(core::arch::wasm32::memory_size(0));
        #[cfg(not(target_arch = "wasm32"))]
        let pages = None::<usize>;
        rows.push((step.phase, ns, pending, pages));
        drop(pixels);
    }
    let json = serde_json::to_string(&rows).unwrap();
    #[cfg(target_arch = "wasm32")]
    report(json.as_ptr(), json.len());
    #[cfg(not(target_arch = "wasm32"))]
    println!("{json}");
}

fn main() {
    #[cfg(not(target_arch = "wasm32"))]
    run_replay();
}
