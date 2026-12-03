// A plugin links to nothing but what psboot exports. BUILT: certificates are checked as of then at least, for
// machines whose clock is not set.
fn main() {
    println!("cargo:rustc-cdylib-link-arg=-nostdlib");
    // arm64 kernels have pages of up to 64 KiB, and psboot loads it on any of them.
    let page = if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64") { 65536 } else { 4096 };
    println!("cargo:rustc-cdylib-link-arg=-Wl,-z,max-page-size={page}");
    let now = std::env::var("SOURCE_DATE_EPOCH").ok().and_then(|s| s.parse().ok()).unwrap_or_else(|| {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
    });
    println!("cargo:rustc-env=BUILT={now}");
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
}
