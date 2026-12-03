//! uboot-shim for a PC: nothing besides. A machine's own crate is like this
//! one, with its platform function (build.sh: SHIM=<crate>).
#![no_std]

uboot_shim::shim!(|_| uboot_shim::Platform::default());
