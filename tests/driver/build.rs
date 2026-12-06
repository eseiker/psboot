// An EFI boot service driver, not an application.
fn main() {
    println!("cargo:rustc-link-arg=/subsystem:efi_boot_service_driver");
}
