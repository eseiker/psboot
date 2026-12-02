//! Booting through U-Boot's UEFI on a machine without it: the entry's kernel,
//! its initrd and the saved EFI variables go into an ESP disk image, which the
//! U-Boot bzImage shim gets as its initrd. U-Boot keeps its variables in
//! ubootefi.var on that ESP and starts /vmlinuz with /initrd.img and the
//! command line the shim was given. The booted system writes its VarToFile
//! variable back to DIR/ubootefi.var: DIR/init, its init=, has systemd do
//! that at shutdown.
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Where a root keeps the shim (uboot-shim) and ubootefi.var.
pub const DIR: &str = "boot/psboot";
/// First sector of the ESP in the image.
const START: u64 = 2048;

/// The shim and the ESP image for the entry, when `root` has the shim.
pub fn wrap(root: &Path, kernel: &Path, initrd: &Path, out: &Path) -> io::Result<Option<(PathBuf, PathBuf)>> {
    let dir = root.join(DIR);
    let shim = dir.join("uboot-shim");
    if !shim.is_file() {
        return Ok(None);
    }
    let mut files = vec![("vmlinuz", kernel.to_path_buf()), ("initrd.img", initrd.to_path_buf())];
    let vars = dir.join("ubootefi.var");
    if vars.is_file() {
        files.push(("ubootefi.var", vars));
    }
    esp(&files, out)?;
    Ok(Some((shim, out.to_path_buf())))
}

const INIT: &str = include_str!("efi-init.sh");

/// `cmdline` with DIR/init as its init=, the entry's own init= kept as
/// psboot.init=. Writes DIR/init when it is not INIT yet, remounting `root`
/// read-write for that.
pub fn init(root: &Path, cmdline: &str) -> io::Result<String> {
    let path = root.join(DIR).join("init");
    if fs::read(&path).ok().as_deref() != Some(INIT.as_bytes()) {
        writable(root, || {
            fs::write(&path, INIT)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
        })?;
    }
    let mut args: Vec<String> = cmdline
        .split_whitespace()
        .map(|a| a.strip_prefix("init=").map_or_else(|| a.to_string(), |i| format!("psboot.init={i}")))
        .collect();
    // bootc systems see their root file system at /sysroot.
    let sysroot = args.iter().any(|a| a.starts_with("ostree=") || a.starts_with("composefs="));
    let at = args.iter().position(|a| a == "--").unwrap_or(args.len());
    args.insert(at, format!("init={}/{DIR}/init", if sysroot { "/sysroot" } else { "" }));
    Ok(args.join(" "))
}

/// Runs `f` with `root` mounted read-write, when it is mounted read-only.
fn writable(root: &Path, f: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let at = CString::new(root.as_os_str().as_bytes())?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(at.as_ptr(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if st.f_flag & libc::ST_RDONLY == 0 {
        return f();
    }
    let remount = |flags| {
        let r = unsafe {
            libc::mount(std::ptr::null(), at.as_ptr(), std::ptr::null(), libc::MS_REMOUNT | flags, std::ptr::null())
        };
        if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    };
    remount(0)?;
    let r = f();
    remount(libc::MS_RDONLY)?;
    r
}

/// An MBR disk image with one ESP (type 0xef, which U-Boot takes as the
/// system partition) holding `files` in its root.
pub fn esp(files: &[(&str, PathBuf)], out: &Path) -> io::Result<()> {
    let mut size = 8 << 20;
    for (_, p) in files {
        size += fs::metadata(p)?.len();
    }
    let sectors = size.div_ceil(1 << 20) * 2048;
    let mut f = File::options().read(true).write(true).create(true).truncate(true).open(out)?;
    f.set_len((START + sectors) * 512)?;
    let mut mbr = [0u8; 512];
    let e = &mut mbr[446..462];
    e[1..4].copy_from_slice(&[0xfe, 0xff, 0xff]);
    e[4] = 0xef;
    e[5..8].copy_from_slice(&[0xfe, 0xff, 0xff]);
    e[8..12].copy_from_slice(&(START as u32).to_le_bytes());
    e[12..16].copy_from_slice(&(sectors as u32).to_le_bytes());
    mbr[510..].copy_from_slice(&[0x55, 0xaa]);
    f.write_all(&mbr)?;
    let mut part = Part::new(f)?;
    fatfs::format_volume(&mut part, fatfs::FormatVolumeOptions::new().volume_label(*b"PSBOOT-ESP "))?;
    let fat = fatfs::FileSystem::new(part, fatfs::FsOptions::new())?;
    for (name, p) in files {
        io::copy(&mut File::open(p)?, &mut fat.root_dir().create_file(name)?)?;
    }
    fat.unmount()
}

/// The partition: the image from sector START on.
struct Part {
    f: File,
    base: u64,
}

impl Part {
    fn new(mut f: File) -> io::Result<Part> {
        let base = f.seek(SeekFrom::Start(START * 512))?;
        Ok(Part { f, base })
    }
}

impl Read for Part {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.f.read(b)
    }
}

impl Write for Part {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.f.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.f.flush()
    }
}

impl Seek for Part {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let pos = match pos {
            SeekFrom::Start(p) => SeekFrom::Start(self.base + p),
            p => p,
        };
        Ok(self.f.seek(pos)? - self.base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn esp_has_the_files() {
        let d = std::env::temp_dir().join(format!("psboot-efi-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("k"), vec![7u8; 3 << 20]).unwrap();
        fs::write(d.join("i"), b"initrd").unwrap();
        let img = d.join("esp.img");
        esp(&[("vmlinuz", d.join("k")), ("initrd.img", d.join("i"))], &img).unwrap();
        let raw = fs::read(&img).unwrap();
        assert_eq!((raw[450], &raw[510..512]), (0xef, &[0x55, 0xaa][..]));
        let fat = fatfs::FileSystem::new(
            Part::new(File::options().read(true).write(true).open(&img).unwrap()).unwrap(),
            fatfs::FsOptions::new(),
        )
        .unwrap();
        let mut got = vec![];
        fat.root_dir().open_file("initrd.img").unwrap().read_to_end(&mut got).unwrap();
        assert_eq!(got, b"initrd");
        assert_eq!(fat.root_dir().open_file("vmlinuz").unwrap().seek(SeekFrom::End(0)).unwrap(), 3 << 20);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn init_is_the_wrapper() {
        let d = std::env::temp_dir().join(format!("psboot-init-{}", std::process::id()));
        fs::create_dir_all(d.join(DIR)).unwrap();
        assert_eq!(
            init(&d, "root=/dev/vda rw init=/lib/sd -- single").unwrap(),
            "root=/dev/vda rw psboot.init=/lib/sd init=/boot/psboot/init -- single"
        );
        assert_eq!(
            init(&d, "ostree=/ostree/boot.1/x/0").unwrap(),
            "ostree=/ostree/boot.1/x/0 init=/sysroot/boot/psboot/init"
        );
        assert_eq!(fs::read_to_string(d.join(DIR).join("init")).unwrap(), INIT);
        assert_eq!(fs::metadata(d.join(DIR).join("init")).unwrap().permissions().mode() & 0o777, 0o755);
        fs::remove_dir_all(&d).unwrap();
    }
}
