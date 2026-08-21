//! Link-search shim: this box lacks libasound2-dev / libvulkan-dev (no
//! sudo for apt), so the .so symlinks live in the extracted dev trees
//! under third_party/headers/ (see scripts/fetch-headers.sh). The real
//! runtime libraries (libasound.so.2, libvulkan.so.1) are installed
//! system-wide, so this only affects the link step.
fn main() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let lib = std::path::Path::new(&manifest).join("third_party/headers/usr/lib/x86_64-linux-gnu");
    if lib.exists() {
        println!("cargo:rustc-link-search=native={}", lib.display());
    }
    println!("cargo:rerun-if-changed=build.rs");
}
