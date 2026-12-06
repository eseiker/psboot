//! A drop-in driver for the tests (tests/qemu.sh): it sets PsbootTestDriver, which the entry's initrd shows.
#![no_std]
#![no_main]

use uefi_raw::table::runtime::VariableAttributes;
use uefi_raw::table::system::SystemTable;
use uefi_raw::{Handle, Status, guid};

#[unsafe(export_name = "efi_main")]
unsafe extern "efiapi" fn main(_image: Handle, st: *const SystemTable) -> Status {
    let name = b"PsbootTestDriver\0".map(u16::from);
    let attr = VariableAttributes::BOOTSERVICE_ACCESS | VariableAttributes::RUNTIME_ACCESS;
    let loader = guid!("4a67b082-0a4c-41cf-b6c7-440b29bb8c4f");
    let value = b"started\0".map(u16::from);
    unsafe { ((*(*st).runtime_services).set_variable)(name.as_ptr(), &loader, attr, 16, value.as_ptr().cast()) }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
