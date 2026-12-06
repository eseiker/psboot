//! systemd-stub's addons: PE images whose .cmdline, .initrd, .ucode, .dtb and
//! .dtbauto sections add to this UKI's, from \loader\addons\ on the file
//! system this UKI came from, then from <this UKI>.extra.d\, each in name
//! order. LoadImage checks them (under Secure Boot: the firmware's keys, or
//! shim's). As there, one with a .linux (a UKI) or whose .uname is not this
//! UKI's is left out.
use crate::{loaded, pages, rd, section};
use core::ffi::c_void;
use core::ptr::{self, null_mut};
use uefi_raw::protocol::device_path::DevicePathProtocol;
use uefi_raw::protocol::file_system::{FileAttribute, FileMode, FileProtocolV1, SimpleFileSystemProtocol};
use uefi_raw::protocol::loaded_image::LoadedImageProtocol;
use uefi_raw::table::boot::BootServices;
use uefi_raw::{Handle, Status};

pub const MAX: usize = 32;
/// A path's UCS-2 characters, its NUL included.
pub const PATH: usize = 256;

/// The addons' images as loaded, in order.
pub struct Addons {
    image: [&'static [u8]; MAX],
    n: usize,
}

impl Addons {
    pub fn iter(&self) -> impl Iterator<Item = &'static [u8]> + '_ {
        self.image[..self.n].iter().copied()
    }
}

pub struct Path {
    pub c: [u16; PATH],
    pub n: usize,
}

impl Path {
    pub fn push(&mut self, s: impl IntoIterator<Item = u16>) -> bool {
        for c in s {
            if self.n + 1 >= PATH {
                return false;
            }
            self.c[self.n] = c;
            self.n += 1;
        }
        self.c[self.n] = 0;
        true
    }
}

pub fn ascii(s: &str) -> impl Iterator<Item = u16> + '_ {
    s.bytes().map(u16::from)
}

/// The file path nodes of `dp`, joined.
pub unsafe fn file_path(mut dp: *const u8, p: &mut Path) -> bool {
    unsafe {
        while !dp.is_null() && *dp != 0x7f {
            let len = rd::<u16>(dp.add(2)) as usize;
            if len < 4 {
                return false;
            }
            if *dp == 4 && *dp.add(1) == 4 {
                let s = (0..(len - 4) / 2).map(|i| rd::<u16>(dp.add(4 + 2 * i))).take_while(|&c| c != 0);
                if (p.n == 0 || p.c[p.n - 1] != b'\\' as u16)
                    && rd::<u16>(dp.add(4)) != b'\\' as u16
                    && !p.push(ascii("\\"))
                {
                    return false;
                }
                if !p.push(s) {
                    return false;
                }
            }
            dp = dp.add(len);
        }
        p.n > 0
    }
}

/// The root directory of the file system the image `li` came from.
pub unsafe fn root(bs: &BootServices, li: &LoadedImageProtocol) -> Option<*mut FileProtocolV1> {
    unsafe {
        let mut fs: *mut c_void = null_mut();
        if li.device_handle.is_null()
            || (bs.handle_protocol)(li.device_handle, &SimpleFileSystemProtocol::GUID, &mut fs) != Status::SUCCESS
        {
            return None;
        }
        let fs = fs as *mut SimpleFileSystemProtocol;
        let mut root = null_mut();
        (((*fs).open_volume)(fs, &mut root) == Status::SUCCESS).then_some(root)
    }
}

pub unsafe fn load(bs: &BootServices, image: Handle, li: &LoadedImageProtocol, sb: bool) -> Addons {
    let mut a = Addons { image: [&[]; MAX], n: 0 };
    unsafe {
        let Some(root) = root(bs, li) else { return a };
        let uname = section(loaded(li), b".uname");
        let mut dir = Path { c: [0; PATH], n: 0 };
        dir.push(ascii("\\loader\\addons"));
        from(bs, image, li.device_handle, root, &dir, sb, uname, &mut a);
        let mut dir = Path { c: [0; PATH], n: 0 };
        if file_path(li.file_path as *const u8, &mut dir) && dir.push(ascii(".extra.d")) {
            from(bs, image, li.device_handle, root, &dir, sb, uname, &mut a);
        }
        let _ = ((*root).close)(root);
    }
    a
}

/// Whether `name` ends in `end`, letters in any case, and is not hidden.
pub fn ends(name: &[u16], end: &[u8]) -> bool {
    name.first() != Some(&(b'.' as u16))
        && name.len() > end.len()
        && name[name.len() - end.len()..].iter().zip(end).all(|(&c, &e)| c < 128 && (c as u8).to_ascii_lowercase() == e)
}

/// The paths of the files in `dir` whose names `keep` takes, up to MAX of them, in name order.
pub unsafe fn list(
    bs: &BootServices,
    root: *mut FileProtocolV1,
    dir: &Path,
    keep: impl Fn(&[u16]) -> bool,
) -> &'static mut [Path] {
    unsafe {
        let mut d = null_mut();
        if ((*root).open)(root, &mut d, dir.c.as_ptr(), FileMode::READ, FileAttribute::empty()) != Status::SUCCESS {
            return &mut [];
        }
        let (Ok(names), Ok(info)) = (pages(bs, MAX * size_of::<Path>()), pages(bs, 4096)) else {
            let _ = ((*d).close)(d);
            return &mut [];
        };
        let names = core::slice::from_raw_parts_mut(names as *mut Path, MAX);
        let mut n = 0;
        while n < MAX {
            let mut size = 4096;
            if ((*d).read)(d, &mut size, info as *mut c_void) != Status::SUCCESS || size <= 80 {
                break;
            }
            // EFI_FILE_INFO: its attributes at 72, its name from 80.
            let name = core::slice::from_raw_parts(info.add(80) as *const u16, (size - 80) / 2);
            let name = &name[..name.iter().position(|&c| c == 0).unwrap_or(name.len())];
            if rd::<u64>(info.add(72)) & FileAttribute::DIRECTORY.bits() == 0 && keep(name) {
                ptr::write(&mut names[n], Path { c: [0; PATH], n: 0 });
                if names[n].push(dir.c[..dir.n].iter().copied().chain(ascii("\\")).chain(name.iter().copied())) {
                    n += 1;
                }
            }
        }
        let _ = ((*d).close)(d);
        let names = &mut names[..n];
        names.sort_unstable_by(|x, y| x.c[..x.n].cmp(&y.c[..y.n]));
        names
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn from(
    bs: &BootServices,
    image: Handle,
    dev: Handle,
    root: *mut FileProtocolV1,
    dir: &Path,
    sb: bool,
    uname: Option<&[u8]>,
    a: &mut Addons,
) {
    unsafe {
        for p in list(bs, root, dir, |n| ends(n, b".addon.efi")).iter() {
            if a.n == MAX {
                break;
            }
            if let Some(b) = one(bs, image, dev, root, p, sb).and_then(|h| loaded_of(bs, h))
                && section(b, b".linux").is_none()
                && (uname.is_none() || section(b, b".uname").is_none_or(|u| Some(u) == uname))
            {
                a.image[a.n] = b;
                a.n += 1;
            }
        }
    }
}

/// The image `h` as loaded; none (and unloaded) when it has none.
pub unsafe fn loaded_of(bs: &BootServices, h: Handle) -> Option<&'static [u8]> {
    unsafe {
        let mut li: *mut c_void = null_mut();
        if (bs.handle_protocol)(h, &LoadedImageProtocol::GUID, &mut li) != Status::SUCCESS {
            let _ = (bs.unload_image)(h);
            return None;
        }
        Some(loaded(&*(li as *const LoadedImageProtocol)))
    }
}

/// The file at `p`, loaded as an image.
pub unsafe fn one(
    bs: &BootServices,
    image: Handle,
    dev: Handle,
    root: *mut FileProtocolV1,
    p: &Path,
    sb: bool,
) -> Option<Handle> {
    unsafe {
        let mut f = null_mut();
        if ((*root).open)(root, &mut f, p.c.as_ptr(), FileMode::READ, FileAttribute::empty()) != Status::SUCCESS {
            return None;
        }
        let mut len = 0u64;
        let data = (|| {
            if ((*f).set_position)(f, u64::MAX) != Status::SUCCESS
                || ((*f).get_position)(f, &mut len) != Status::SUCCESS
            {
                return None;
            }
            let buf = pages(bs, len as usize).ok()?;
            let mut got = 0;
            let _ = ((*f).set_position)(f, 0);
            while got < len as usize {
                let mut n = len as usize - got;
                if ((*f).read)(f, &mut n, buf.add(got) as *mut c_void) != Status::SUCCESS || n == 0 {
                    return None;
                }
                got += n;
            }
            Some(core::slice::from_raw_parts(buf, got))
        })();
        let _ = ((*f).close)(f);
        let data = data?;
        // Its device path: the device's, then the file's.
        let mut dp: *mut c_void = null_mut();
        let mut dlen = 0;
        if (bs.handle_protocol)(dev, &DevicePathProtocol::GUID, &mut dp) == Status::SUCCESS {
            let d = dp as *const u8;
            while *d.add(dlen) != 0x7f {
                dlen += rd::<u16>(d.add(dlen + 2)) as usize;
            }
        }
        let node = 4 + 2 * (p.n + 1);
        let path = pages(bs, dlen + node + 4).ok()?;
        ptr::copy_nonoverlapping(dp as *const u8, path, dlen);
        let w = path.add(dlen);
        *w = 4;
        *w.add(1) = 4;
        ptr::write_unaligned(w.add(2) as *mut u16, node as u16);
        ptr::copy_nonoverlapping(p.c.as_ptr() as *const u8, w.add(4), 2 * (p.n + 1));
        ptr::copy_nonoverlapping([0x7f, 0xff, 4, 0].as_ptr(), w.add(node), 4);
        crate::load(bs, image, path as *const DevicePathProtocol, data, sb, false).ok()
    }
}
