// A plugin links to nothing but what psboot exports.
fn main() {
    println!("cargo:rustc-cdylib-link-arg=-nostdlib");
    // arm64 kernels have pages of up to 64 KiB, and psboot loads it on any of them.
    let page = if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64") { 65536 } else { 4096 };
    println!("cargo:rustc-cdylib-link-arg=-Wl,-z,max-page-size={page}");
}
