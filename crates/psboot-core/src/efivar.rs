//! EFI variables through efivarfs, by their efivarfs names (`<name>-<guid>`), and the text ones of systemd's
//! Boot Loader Interface.
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The Boot Loader Interface's vendor GUID.
pub const LOADER: &str = "4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";
/// EFI_GLOBAL_VARIABLE.
pub const GLOBAL: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
/// EFI_IMAGE_SECURITY_DATABASE_GUID: db, dbx.
pub const SECURITY_DB: &str = "d719b2cb-3d3a-4596-a3bc-dad00e67656f";
/// psboot's own vendor GUID, PsbootChain's too.
pub const PSBOOT: &str = psboot_chain::GUID;
/// Words for psboot's next boot only, as its command line takes them: text as the Boot Loader Interface's,
/// removed when read.
pub const OPTIONS_ONE_SHOT: &str = "PsbootOptionsOneShot";
/// Non-volatile, for boot and runtime services: all U-Boot's runtime sets.
pub const NV_BS_RT: u32 = 7;
/// U-Boot's variable holding all the others.
const VAR_TO_FILE: &str = "VarToFile-b2ac5fc9-92b7-4acd-aeac-11e818c3130c";

pub fn path(name: &str) -> PathBuf {
    Path::new(crate::text(crate::EFIVARS)).join(name)
}

/// A variable's efivarfs name.
pub fn name(name: &str, guid: &str) -> String {
    format!("{name}-{guid}")
}

/// A Boot Loader Interface variable's efivarfs name.
pub fn loader(name: &str) -> String {
    self::name(name, LOADER)
}

/// Whether there are EFI variables, efivarfs mounted.
pub fn there() -> bool {
    if !Path::new("/sys/firmware/efi").exists() {
        return false;
    }
    crate::efivarfs();
    true
}

/// Whether U-Boot's UEFI runs the machine, which keeps its variables in memory only.
pub fn uboot() -> bool {
    there() && path(VAR_TO_FILE).exists()
}

/// Whether the firmware enforces Secure Boot: it is on, and not in setup mode.
pub fn secure_boot() -> bool {
    let byte = |n| fs::read(path(&name(n, GLOBAL))).ok().and_then(|v| v.get(4).copied());
    there() && enforced(byte("SecureBoot"), byte("SetupMode"))
}

fn enforced(secure_boot: Option<u8>, setup_mode: Option<u8>) -> bool {
    secure_boot == Some(1) && setup_mode != Some(1)
}

/// A Boot Loader Interface variable's text.
pub fn text(name: &str) -> Option<String> {
    text_of(&loader(name))
}

/// The text of the variable with efivarfs name `var`.
pub fn text_of(var: &str) -> Option<String> {
    decode(&fs::read(path(var)).ok()?)
}

/// An efivarfs file's text: UTF-16 up to its NUL, after the attributes. None when empty.
pub(crate) fn decode(file: &[u8]) -> Option<String> {
    let w = file.get(4..)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
    Some(String::from_utf16_lossy(&w.take_while(|&c| c != 0).collect::<Vec<_>>())).filter(|s| !s.is_empty())
}

/// `words` as the variables hold text: each in UTF-16 with its NUL.
pub fn utf16<'a>(words: impl IntoIterator<Item = &'a str>) -> Vec<u8> {
    words.into_iter().flat_map(|w| w.encode_utf16().chain([0])).flat_map(u16::to_le_bytes).collect()
}

/// Sets a Boot Loader Interface variable to `data`, non-volatile, unless it has that already.
pub fn set_loader(name: &str, data: &[u8]) -> io::Result<()> {
    let value = [&NV_BS_RT.to_le_bytes()[..], data].concat();
    let path = path(&loader(name));
    if fs::read(&path).is_ok_and(|v| v == value) {
        return Ok(());
    }
    set(&path, &value)
}

/// One write of attributes and data, as efivarfs wants it; a variable there already may be immutable.
pub fn set(path: &Path, value: &[u8]) -> io::Result<()> {
    let write = || File::options().write(true).create(true).truncate(false).open(path)?.write(value).map(|_| ());
    match write() {
        Err(e) if e.raw_os_error() == Some(libc::EPERM) => {
            mutable(path)?;
            write()
        }
        r => r,
    }
}

pub fn unset(path: &Path) -> io::Result<()> {
    mutable(path)?;
    fs::remove_file(path)
}

/// Clears what efivarfs sets on variables not to delete by accident.
fn mutable(path: &Path) -> io::Result<()> {
    let f = File::open(path)?;
    let mut flags: libc::c_long = 0;
    unsafe {
        use std::os::fd::AsRawFd;
        libc::ioctl(f.as_raw_fd(), libc::FS_IOC_GETFLAGS, &mut flags);
        flags &= !0x10; // FS_IMMUTABLE_FL
        libc::ioctl(f.as_raw_fd(), libc::FS_IOC_SETFLAGS, &flags);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn words_as_utf16() {
        assert_eq!(super::utf16(["a", "b"]), b"a\0\0\0b\0\0\0");
        assert_eq!(super::loader("X"), "X-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f");
    }

    #[test]
    fn secure_boot_is_enforced() {
        assert!(super::enforced(Some(1), Some(0)) && super::enforced(Some(1), None));
        assert!(
            !super::enforced(Some(1), Some(1)) && !super::enforced(Some(0), Some(0)) && !super::enforced(None, None)
        );
    }
}
