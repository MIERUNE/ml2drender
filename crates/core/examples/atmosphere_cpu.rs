//! Render-only times for zero-pitch globe views. No external resources.
use ml2drender::{Renderer, View};
use serde_json::json;

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn now() -> u128 {
    let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: clock_gettime writes a timespec to the valid output pointer on success.
    let result = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, time.as_mut_ptr()) };
    assert_eq!(result, 0, "{}", std::io::Error::last_os_error());
    // SAFETY: the call succeeded.
    let time = unsafe { time.assume_init() };
    time.tv_sec as u128 * 1_000_000_000 + time.tv_nsec as u128
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn now() -> u128 {
    use std::{sync::OnceLock, time::Instant};
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos()
}

fn main() {
    println!("case,frame,update_us,render_us,hash");
    for case in ["off", "still", "pan", "map", "latitude", "blend", "halo", "large"] {
        let mut doc = json!({"version":8,"sources":{},"projection":{"type":"globe"},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"#345678"}}],
            "light":{"anchor":if case=="map" {"map"} else {"viewport"},"position":[1.5,90,90]},
            "state":{"amount":{"default":0.8}}});
        if case != "off" {
            doc["sky"] = json!({"atmosphere-blend":["global-state","amount"]});
        }
        if case == "halo" {
            doc["layers"][0]["paint"]["background-opacity"] = json!(0.75);
        }
        let view = View {
            zoom: if case == "large" { 4.0 } else { 1.0 },
            tiled: false,
            width: if case == "large" { 1024 } else { 512 },
            ..View::tile(0, 0, 0, 512)
        };
        let mut renderer = Renderer::new(&doc.to_string(), view).unwrap();
        for i in 0..10 {
            let mut next = view;
            match case {
                "map" | "pan" => next.center[0] = i as f64 * 2.,
                "latitude" => next.center[1] = i as f64 * 2.,
                _ => (),
            }
            let start = now();
            if i != 0 {
                renderer.set_view(next);
                if case == "blend" {
                    renderer
                        .set_global_state_json(Some(if i % 2 == 1 { r#"{"amount":0.5}"# } else { r#"{"amount":0.8}"# }))
                        .unwrap();
                }
            }
            let ready = now();
            let rgba = renderer.render().unwrap();
            let finish = now();
            let hash = rgba
                .as_chunks::<4>()
                .0
                .iter()
                .fold(0u64, |a, b| a.wrapping_mul(1099511628211) ^ u32::from_le_bytes(*b) as u64);
            println!("{case},{i},{},{},{hash:016x}", (ready - start) / 1000, (finish - ready) / 1000);
        }
    }
}
