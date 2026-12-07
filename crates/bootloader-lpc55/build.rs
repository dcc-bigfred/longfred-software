//! Linker script location (`memory.x`).

fn main() {
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default());
    if std::fs::copy("memory.x", out.join("memory.x")).is_err() {
        println!("cargo:warning=memory.x not copied");
    }
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rerun-if-changed=memory.x");
}
