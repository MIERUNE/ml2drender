fn main() {
    if std::env::var("TARGET").unwrap() == "wasm32-unknown-unknown" {
        // The host supplies a fresh memory with its own maximum per instance.
        // Re-export it for clients that read pixels via instance.exports.memory.
        for flag in ["--import-memory", "--export-memory", "--max-memory=2147483648"] {
            println!("cargo:rustc-link-arg-cdylib={flag}");
        }
    }
}
