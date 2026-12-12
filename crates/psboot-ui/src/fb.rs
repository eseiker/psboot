//! The menu on the framebuffer console's own buffer: /dev/fb0 mapped, the
//! console stopped drawing (KD_GRAPHICS) while it shows.
use crate::gfx::{Area, Canvas};
use crate::turn::Turn;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::ptr::NonNull;

const FBIOGET_VSCREENINFO: libc::Ioctl = 0x4600;
const FBIOPUT_VSCREENINFO: libc::Ioctl = 0x4601;
const FB_ACTIVATE_FORCE: u32 = 128;
const FBIOGET_FSCREENINFO: libc::Ioctl = 0x4602;
const KDSETMODE: libc::Ioctl = 0x4b3a;

#[repr(C)]
#[derive(Default)]
struct Var {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    /// red, green, blue, transp: offset, length, msb_right.
    colors: [u32; 12],
    nonstd: u32,
    activate: u32,
    rest: [u32; 18],
}

#[repr(C)]
#[derive(Default)]
struct Fix {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    smem_len: u32,
    kind: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

pub struct Fb {
    tty: File,
    map: NonNull<u8>,
    len: usize,
    /// Of the visible part, in the mapping.
    start: usize,
    pitch: usize,
    pub w: usize,
    pub h: usize,
}

fn ioctl<T>(f: &File, req: libc::Ioctl, arg: &mut T) -> io::Result<()> {
    if unsafe { libc::ioctl(f.as_raw_fd(), req, arg as *mut T) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The console draws again on the terminal `tty`, whatever had its screen.
pub fn text(tty: i32) {
    unsafe { libc::ioctl(tty, KDSETMODE, 0) };
}

/// fb0 is the copy a firmware-framebuffer DRM driver keeps (simpledrm and the like), which the kernel takes to
/// the screen only every 50 ms: through KMS each change goes at once.
pub fn copied() -> Option<String> {
    let name = std::fs::read_to_string("/sys/class/graphics/fb0/name").ok()?;
    let name = name.trim();
    ["simpledrm", "efidrm", "vesadrm", "ofdrm", "corebootdrm"]
        .iter()
        .any(|d| name == format!("{d}drmfb"))
        .then(|| name.to_string())
}

/// Whether a KMS output is lit; true without KMS (efifb, simpledrm alone
/// have no connectors).
fn lit() -> bool {
    let outputs: Vec<String> = std::fs::read_dir("/sys/class/drm")
        .map(|d| d.flatten().filter_map(|e| std::fs::read_to_string(e.path().join("enabled")).ok()).collect())
        .unwrap_or_default();
    outputs.is_empty() || outputs.iter().any(|s| s.trim() == "enabled")
}

impl Fb {
    /// XRGB8888 only, what fbdev emulation of KMS drivers gives.
    pub fn open(tty: &File) -> io::Result<Fb> {
        let dev = OpenOptions::new().read(true).write(true).open("/dev/fb0")?;
        let (mut var, mut fix) = (Var::default(), Fix::default());
        ioctl(&dev, FBIOGET_VSCREENINFO, &mut var)?;
        if !lit() {
            // A KMS driver that took over from the firmware's framebuffer
            // (simpledrm, efifb) may not have set a mode yet; setting fb0's
            // own makes it.
            var.activate = FB_ACTIVATE_FORCE;
            let _ = ioctl(&dev, FBIOPUT_VSCREENINFO, &mut var);
            ioctl(&dev, FBIOGET_VSCREENINFO, &mut var)?;
        }
        ioctl(&dev, FBIOGET_FSCREENINFO, &mut fix)?;
        let [r, _, _, g, _, _, b, ..] = var.colors;
        if var.bits_per_pixel != 32 || (r, g, b) != (16, 8, 0) {
            return Err(io::Error::other(format!("fb0 is {} bpp, not XRGB8888", var.bits_per_pixel)));
        }
        let (pitch, len) = (fix.line_length as usize, fix.smem_len as usize);
        let start = var.yoffset as usize * pitch + var.xoffset as usize * 4;
        let (w, h) = (var.xres as usize, var.yres as usize);
        if start + (h - 1) * pitch + w * 4 > len {
            return Err(io::Error::other("fb0 is smaller than its mode"));
        }
        let prot = libc::PROT_READ | libc::PROT_WRITE;
        let map = unsafe { libc::mmap(std::ptr::null_mut(), len, prot, libc::MAP_SHARED, dev.as_raw_fd(), 0) };
        if map == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let tty = tty.try_clone()?;
        unsafe { libc::ioctl(tty.as_raw_fd(), KDSETMODE, 1) };
        Ok(Fb { tty, map: NonNull::new(map.cast()).unwrap(), len, start, pitch, w, h })
    }

    /// The part `a` of `c`, which turned is the mode's size.
    pub fn show(&mut self, c: &Canvas, turn: Turn, a: Area) {
        let out = unsafe { std::slice::from_raw_parts_mut(self.map.as_ptr(), self.len) };
        c.show(turn, a, &mut out[self.start..], self.pitch);
    }
}

/// The console draws again, over all of the screen.
impl Drop for Fb {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.map.as_ptr().cast(), self.len);
            libc::ioctl(self.tty.as_raw_fd(), KDSETMODE, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn sizes() {
        assert_eq!(size_of::<Var>(), 160);
        assert_eq!(size_of::<Fix>(), 80);
    }
}
