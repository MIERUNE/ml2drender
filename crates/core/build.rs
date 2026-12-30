//! Sets `cfg(simd)` on targets where `render::v128` has 128-bit SIMD operations.

use std::env::var;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(simd)");
    let arch = var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let features = var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default();
    let has = |name| features.split(',').any(|feature| feature == name);
    // Keep in step with the `fearless_simd` dependency in Cargo.toml, which cannot use a custom cfg.
    let simd = match arch.as_str() {
        "wasm32" => has("simd128"),
        "x86_64" => true,
        "aarch64" => has("neon") && var("CARGO_CFG_TARGET_ENDIAN").is_ok_and(|endian| endian == "little"),
        _ => false,
    };
    if simd {
        println!("cargo::rustc-cfg=simd");
    }
}
