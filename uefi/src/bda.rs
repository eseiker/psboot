//! BDA scratch that U-Boot's preboot and bootcmd read (preboot.cmd, bootcmd.cmd; build.sh takes the values from here).
/// LoaderEntryOneShot: address, size.
pub const ONESHOT: u64 = 0x4c0;
/// "bootargs=...": address, length.
pub const CMDLINE: u64 = 0x4d0;
/// The platform's hook, which "go ${hook} <n>" and psboot-stub call, or 0.
pub const HOOK: u64 = 0x4e0;
/// The platform's environment text, NUL-terminated, or 0.
pub const ENV: u64 = 0x4e8;
/// Its length.
pub const ENV_LEN: u64 = 0x480;
/// An EFI application at the start of the initrd: address, size.
pub const EFI: u64 = 0x4a0;
/// What follows the ESP image or the EFI application, its initrd: address, size.
pub const MORE: u64 = 0x4b0;
/// The ESP image: address, size.
pub const ESP: u64 = 0x4f0;
/// The platform's own 16 bytes, for what its hook needs.
pub const PLATFORM: u64 = 0x490;
