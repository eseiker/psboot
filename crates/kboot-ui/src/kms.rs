//! The menu on the screen through KMS: a dumb buffer on the CRTC the
//! console uses, in the mode it already has, so the TV does not resync.
use crate::gfx::Canvas;
use drm::buffer::DrmFourcc;
use drm::control::{ClipRect, Device as ControlDevice, Mode, connector, crtc, dumbbuffer::DumbBuffer, framebuffer};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};

struct Card(File);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl drm::Device for Card {}
impl ControlDevice for Card {}

pub struct Kms {
    card: Card,
    crtc: crtc::Handle,
    conn: connector::Handle,
    mode: Mode,
    /// The console's, put back at the end.
    old: Option<framebuffer::Handle>,
    buf: Option<DumbBuffer>,
    fb: framebuffer::Handle,
    pub w: usize,
    pub h: usize,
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

impl Kms {
    pub fn open() -> io::Result<Kms> {
        let mut cards: Vec<_> = fs::read_dir("/dev/dri")?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("card")))
            .collect();
        cards.sort();
        let mut last = io::Error::other("no /dev/dri/card*");
        for path in cards {
            match OpenOptions::new().read(true).write(true).open(&path).map(Card).and_then(Kms::on) {
                Ok(k) => return Ok(k),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn on(card: Card) -> io::Result<Kms> {
        let (conn, crtc, mode) = output(&card)?;
        let old = card.get_crtc(crtc)?.framebuffer();
        let (w, h) = mode.size();
        let buf = card.create_dumb_buffer((w.into(), h.into()), DrmFourcc::Xrgb8888, 32)?;
        let fb = card.add_framebuffer(&buf, 24, 32)?;
        let mut k = Kms { card, crtc, conn, mode, old, buf: Some(buf), fb, w: w.into(), h: h.into() };
        k.clear()?;
        k.card.set_crtc(crtc, Some(fb), (0, 0), &[conn], Some(mode))?;
        Ok(k)
    }

    fn clear(&mut self) -> io::Result<()> {
        let buf = self.buf.as_mut().unwrap();
        self.card.map_dumb_buffer(buf)?.as_mut().fill(0);
        Ok(())
    }

    pub fn show(&mut self, c: &Canvas) -> io::Result<()> {
        let buf = self.buf.as_mut().unwrap();
        let pitch = drm::buffer::Buffer::pitch(buf) as usize;
        let mut map = self.card.map_dumb_buffer(buf)?;
        let out = map.as_mut();
        for y in 0..c.h.min(self.h) {
            let row = &mut out[y * pitch..y * pitch + c.w.min(self.w) * 4];
            for (d, s) in row.chunks_exact_mut(4).zip(&c.px[y * c.w..]) {
                d.copy_from_slice(&s.to_le_bytes());
            }
        }
        drop(map);
        // Drivers that copy to the screen (virtio-gpu, USB) need telling; ENOSYS elsewhere.
        let all = ClipRect::new(0, 0, self.w as u16, self.h as u16);
        let _ = self.card.dirty_framebuffer(self.fb, &[all]);
        Ok(())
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
        if let Some(b) = self.buf.take() {
            let _ = self.card.destroy_dumb_buffer(b);
        }
    }
}
