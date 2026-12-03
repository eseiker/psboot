// A plugin links to nothing but what psboot exports.
fn main() {
    println!("cargo:rustc-cdylib-link-arg=-nostdlib");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-z,max-page-size=4096");
}
