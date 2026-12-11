//! The menu on the screen through KMS: a dumb buffer on the CRTC the
//! console uses, in the mode it already has, so the TV does not resync.
use crate::gfx::{Area, Canvas};
use crate::turn::Turn;
use drm::buffer::DrmFourcc;
use drm::control::{ClipRect, Device as ControlDevice, Mode, ResourceHandle, connector, crtc, framebuffer};
use drm::control::{dumbbuffer::DumbBuffer, property::RawValue};
use drm::{ClientCapability, Device};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::mem::ManuallyDrop;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::OnceLock;

struct Card(File);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl Device for Card {}
impl ControlDevice for Card {}

pub struct Kms {
    card: Card,
    crtc: crtc::Handle,
    conn: connector::Handle,
    mode: Mode,
    /// The console's, put back at the end.
    old: Option<framebuffer::Handle>,
    buf: DumbBuffer,
    /// The buffer's memory, mapped while it is there.
    map: NonNull<u8>,
    len: usize,
    pitch: usize,
    fb: framebuffer::Handle,
    pub w: usize,
    pub h: usize,
    /// The panel's.
    pub turn: Turn,
}

/// The first connected connector with a CRTC: the one the console is on.
fn output(card: &Card) -> io::Result<(connector::Handle, crtc::Handle, Mode)> {
    let res = card.resource_handles()?;
    for &c in res.connectors() {
        let info = card.get_connector(c, false)?;
        if info.state() != connector::State::Connected {
            continue;
        }
        // The console's CRTC; for an output nothing lit yet, the first one it can use.
        let lit = info.current_encoder().and_then(|e| card.get_encoder(e).ok()?.crtc());
        let free = || {
            let e = card.get_encoder(*info.encoders().first()?).ok()?;
            res.filter_crtcs(e.possible_crtcs()).first().copied()
        };
        let Some(crtc) = lit.or_else(free) else { continue };
        let mode = card.get_crtc(crtc)?.mode().or_else(|| info.modes().first().copied());
        if let Some(mode) = mode {
            return Ok((c, crtc, mode));
        }
    }
    Err(io::Error::other("no connected output"))
}

fn property<T: ResourceHandle>(card: &Card, of: T, name: &str) -> Option<RawValue> {
    let named = |p| card.get_property(p).is_ok_and(|i| i.name().to_bytes() == name.as_bytes());
    card.get_properties(of).ok()?.into_iter().find(|&(p, _)| named(p)).map(|(_, v)| v)
}

/// How a picture is turned for the panel on `conn`: the kernel's "panel orientation" of it (from its table
/// of such machines, or video=...,panel_orientation=).
fn turn(card: &Card, conn: connector::Handle, crtc: crtc::Handle) -> Turn {
    // Upside Down, Left Side Up, Right Side Up.
    let degrees = match property(card, conn, "panel orientation") {
        Some(1) => 180,
        Some(2) => 270,
        Some(3) => 90,
        _ => 0,
    };
    // Half a turn the CRTC's plane makes itself (rotate-180), as the console has it where the plane can.
    let _ = card.set_client_capability(ClientCapability::UniversalPlanes, true);
    let turns = |p| {
        card.get_plane(p).is_ok_and(|i| i.crtc() == Some(crtc))
            && property(card, p, "rotation").is_some_and(|r| r & 4 != 0)
    };
    let made = degrees == 180 && card.plane_handles().is_ok_and(|planes| planes.into_iter().any(turns));
    Turn::degrees(if made { 0 } else { degrees }).unwrap_or_default()
}

fn cards() -> Vec<PathBuf> {
    let named = |p: &PathBuf| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("card"));
    let mut cards: Vec<_> = fs::read_dir("/dev/dri").into_iter().flatten().flatten().map(|e| e.path()).collect();
    cards.retain(named);
    cards.sort();
    cards
}

/// The turn for the panel the console is on, for a picture that goes to it by /dev/fb0. Found once: the kernel
/// sets the console's mode again each time the card is closed.
pub fn panel() -> Turn {
    static FOUND: OnceLock<Turn> = OnceLock::new();
    if let Some(t) = FOUND.get() {
        return *t;
    }
    for path in cards() {
        let Ok(card) = File::open(path).map(Card) else { continue };
        // Whoever opens a card first is its master, and the console cannot set it meanwhile.
        let _ = card.release_master_lock();
        if let Ok((conn, crtc, _)) = output(&card) {
            return *FOUND.get_or_init(|| turn(&card, conn, crtc));
        }
    }
    Turn::default()
}

impl Kms {
    pub fn open() -> io::Result<Kms> {
        let mut last = io::Error::other("no /dev/dri/card*");
        for path in cards() {
            match OpenOptions::new().read(true).write(true).open(&path).map(Card).and_then(Kms::on) {
                Ok(k) => return Ok(k),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn on(card: Card) -> io::Result<Kms> {
        let (conn, crtc, mode) = output(&card)?;
        let turn = turn(&card, conn, crtc);
        let old = card.get_crtc(crtc)?.framebuffer();
        let (w, h) = mode.size();
        let mut buf = card.create_dumb_buffer((w.into(), h.into()), DrmFourcc::Xrgb8888, 32)?;
        let fb = card.add_framebuffer(&buf, 24, 32)?;
        let pitch = drm::buffer::Buffer::pitch(&buf) as usize;
        // Unmapped when the buffer goes.
        let mut map = ManuallyDrop::new(card.map_dumb_buffer(&mut buf)?);
        map.fill(0);
        let (len, map) = (map.len(), NonNull::from(map.as_mut()).cast());
        let k = Kms { card, crtc, conn, mode, old, buf, map, len, pitch, fb, w: w.into(), h: h.into(), turn };
        k.card.set_crtc(crtc, Some(fb), (0, 0), &[conn], Some(mode))?;
        Ok(k)
    }

    /// The parts `areas` of `c`, which turned is the mode's size.
    pub fn show(&mut self, c: &Canvas, turn: Turn, areas: &[Area]) {
        let out = unsafe { std::slice::from_raw_parts_mut(self.map.as_ptr(), self.len) };
        let parts: Vec<_> = areas
            .iter()
            .map(|&a| c.show(turn, a, out, self.pitch))
            .filter(|to| to.w > 0 && to.h > 0)
            .map(|to| ClipRect::new(to.x as u16, to.y as u16, (to.x + to.w) as u16, (to.y + to.h) as u16))
            .collect();
        // Drivers that copy to the screen (simpledrm, virtio-gpu, USB) need telling, in one go; ENOSYS elsewhere.
        if !parts.is_empty() {
            let _ = self.card.dirty_framebuffer(self.fb, &parts);
        }
    }
}

/// The console's buffer back in the same mode, before ours goes: removing a
/// buffer on screen would turn the output off.
impl Drop for Kms {
    fn drop(&mut self) {
        if self.old.is_some() {
            let _ = self.card.set_crtc(self.crtc, self.old, (0, 0), &[self.conn], Some(self.mode));
        }
        let _ = self.card.destroy_framebuffer(self.fb);
        unsafe { libc::munmap(self.map.as_ptr().cast(), self.len) };
        let _ = self.card.destroy_dumb_buffer(self.buf);
    }
}
