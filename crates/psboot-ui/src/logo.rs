//! Unless psboot.logo_log=0: the firmware's boot logo (ACPI's BGRT) stays on the screen, the kernel's log and psboot's
//! under it, until the menu, a dialog, a shell or a failure takes the screen, or the kernel that boots does.
use crate::fb::Fb;
use crate::gfx::{Area, Canvas, Fonts, scale};
use crate::turn::Turn;
use psboot_core::log;
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::fd::IntoRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const BGRT: &str = "/sys/firmware/acpi/bgrt";
/// The largest image read: a 4K screen's, 32 bits a pixel.
const IMAGE_MAX: u64 = 40 << 20;
/// Lines kept, and the most drawn.
const KEPT: usize = 48;
/// The fewest drawn: over the logo's end when less room is under it.
const FEWEST: usize = 4;
/// Records of the kernel's log read before the screen is drawn again.
const BURST: usize = 2048;
const TICK: Duration = Duration::from_millis(100);
/// Text at [`crate::gfx::LINES`].
const SIZE: f32 = 18.0;

const OURS: u32 = 0xffffff;
const KERNEL: u32 = 0x9aa0a6;
const ERROR: u32 = 0xf28b82;

static LINES: Mutex<VecDeque<(u32, String)>> = Mutex::new(VecDeque::new());
static NEWS: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
/// [`now`] waits for a picture of what is logged.
static ASKED: AtomicBool = AtomicBool::new(false);
static DRAWING: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
/// The terminal whose screen it has, kept open: the console has it back however psboot ends.
static TTY: AtomicI32 = AtomicI32::new(-1);

extern "C" fn text() {
    STOP.store(true, Ordering::Relaxed);
    crate::fb::text(TTY.load(Ordering::Relaxed));
}

fn push(colour: u32, line: String) {
    let mut lines = LINES.lock().unwrap_or_else(|e| e.into_inner());
    if lines.len() == KEPT {
        lines.pop_front();
    }
    lines.push_back((colour, crate::out::safe(&line).replace('\n', " ")));
    NEWS.store(true, Ordering::Relaxed);
}

fn heard(line: &str) {
    if !STOP.load(Ordering::Relaxed) {
        push(OURS, format!("{}: {line}", psboot_core::name()));
    }
}

struct Logo {
    w: usize,
    h: usize,
    px: Vec<u32>,
    /// Where the firmware drew it.
    at: (usize, usize),
    /// Its rows down to the last that is not black.
    drawn: usize,
}

/// An uncompressed BMP of 24 or 32 bits a pixel, which a BGRT's image is: width, height, 0x00RRGGBB from the top.
fn bmp(b: &[u8]) -> Option<(usize, usize, Vec<u32>)> {
    let u32_at = |i: usize| Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?));
    let (start, w, h) = (u32_at(10)? as usize, u32_at(18)? as i32, u32_at(22)? as i32);
    let (bits, packed) = (u32_at(26)? >> 16, u32_at(30)?);
    let bytes = match (bits, packed) {
        (24, 0) => 3,
        (32, 0 | 3) => 4,
        _ => return None,
    };
    if !b.starts_with(b"BM") || !(1..=8192).contains(&w) || h == 0 || h.unsigned_abs() > 8192 {
        return None;
    }
    let (w, rows) = (w as usize, h.unsigned_abs() as usize);
    let pitch = (w * bytes + 3) & !3;
    let mut px = Vec::with_capacity(w * rows);
    for y in 0..rows {
        // From the bottom up unless the height is negative.
        let at = if h > 0 { rows - 1 - y } else { y };
        let row = b.get(start + at * pitch..)?.get(..w * bytes)?;
        px.extend(row.chunks_exact(bytes).map(|p| u32::from_le_bytes([p[0], p[1], p[2], 0])));
    }
    Some((w, rows, px))
}

/// The rows of `px`, `w` wide, down to the last with a pixel that is not black: a logo may end in rows that
/// only centre it.
fn drawn(px: &[u32], w: usize) -> usize {
    let dark = |p: &u32| p.to_le_bytes().iter().all(|c| *c <= 8);
    px.chunks_exact(w).rposition(|row| !row.iter().all(dark)).map_or(0, |y| y + 1)
}

impl Logo {
    fn read() -> Result<Logo, String> {
        let number = |f: &str| fs::read_to_string(format!("{BGRT}/{f}")).ok()?.trim().parse::<usize>().ok();
        let image =
            psboot_core::read_file(format!("{BGRT}/image"), IMAGE_MAX).map_err(|e| format!("{BGRT}/image: {e}"))?;
        let (w, h, px) = bmp(&image).ok_or("its image is no BMP of 24 or 32 bits a pixel")?;
        let at = (number("xoffset").unwrap_or(0), number("yoffset").unwrap_or(0));
        Ok(Logo { w, h, drawn: drawn(&px, w), px, at })
    }

    /// Where it goes on a screen `w` by `h`: where the firmware drew it when that is the middle of this screen's
    /// width, else (another mode than the firmware's) its middle.
    fn place(&self, w: usize, h: usize) -> (usize, usize) {
        let (x, y) = self.at;
        if x + self.w <= w && y + self.h <= h && (2 * x + self.w).abs_diff(w) <= w / 50 {
            return (x, y);
        }
        (w.saturating_sub(self.w) / 2, h.saturating_sub(self.h) / 2)
    }
}

/// A kernel's record of /dev/kmsg, `<priority>,<sequence>,<time>,<flags>;<text>` and lines of its device: its
/// level and text. None for one of debugging, and for a program's, which has a facility: psboot's own with
/// psboot.quiet=1, and [`heard`] has those.
fn record(b: &[u8]) -> Option<(u32, String)> {
    let s = String::from_utf8_lossy(b);
    let (head, text) = s.split_once(';')?;
    let priority: u32 = head.split(',').next()?.parse().ok()?;
    (priority < 7).then(|| (priority, text.lines().next().unwrap_or_default().to_string()))
}

/// Reads what the kernel logged since; whether there was any.
fn read(kmsg: &mut File) -> bool {
    let mut buf = [0u8; 8192];
    let mut any = false;
    for _ in 0..BURST {
        match kmsg.read(&mut buf) {
            Ok(n) => {
                if let Some((level, text)) = record(&buf[..n]) {
                    push(if level <= 3 { ERROR } else { KERNEL }, text);
                    any = true;
                }
            }
            // Records the kernel wrote over before they were read.
            Err(e) if e.kind() == ErrorKind::BrokenPipe => {}
            Err(_) => break,
        }
    }
    any
}

/// The first framebuffer as it is now: another driver's (the firmware's gives way to a KMS driver's) is another.
fn screen() -> Option<(u64, String)> {
    Some((fs::metadata("/dev/fb0").ok()?.ino(), fs::read_to_string("/proc/fb").unwrap_or_default()))
}

/// Where the lines go on a screen `h` high, under a logo whose last row is before `end`: their first row,
/// how many, and a line's height. Over the logo's end when [`FEWEST`] have no room under it.
fn rows(h: usize, end: usize) -> (usize, usize, usize) {
    let step = (SIZE * 1.4 * scale(h as f32)).ceil() as usize;
    let last = h.saturating_sub(step);
    let n = (last.saturating_sub(end + step) / step).clamp(FEWEST, KEPT);
    (last.saturating_sub(n * step), n, step)
}

struct Shown {
    fb: Fb,
    c: Canvas,
    /// The picture from `top` down without the lines.
    under: Vec<u32>,
    top: usize,
    rows: usize,
    step: usize,
}

impl Shown {
    fn open(tty: &File, logo: &Logo) -> std::io::Result<Shown> {
        let fb = Fb::open(tty)?;
        let mut c = Canvas::new(fb.w, fb.h);
        let (x, y) = logo.place(c.w, c.h);
        for (row, to) in logo.px.chunks_exact(logo.w).zip(y..c.h) {
            let n = logo.w.min(c.w - x);
            c.px[to * c.w + x..][..n].copy_from_slice(&row[..n]);
        }
        let (top, rows, step) = rows(c.h, y + logo.drawn);
        Ok(Shown { fb, under: c.px[top * c.w..].to_vec(), c, top, rows, step })
    }

    fn draw(&mut self, fonts: &mut Fonts, all: bool) {
        let (w, size) = (self.c.w, SIZE * self.c.scale());
        self.c.px[self.top * w..].copy_from_slice(&self.under);
        // Not while they are drawn: a line logged meanwhile waits for nothing.
        let lines: Vec<(u32, String)> = {
            let kept = LINES.lock().unwrap_or_else(|e| e.into_inner());
            kept.iter().skip(kept.len().saturating_sub(self.rows)).cloned().collect()
        };
        for (i, (colour, line)) in lines.iter().enumerate() {
            let line = fonts.fit(false, size, line, w as f32 * 0.8);
            let y = (self.top + i * self.step) as f32 + size;
            fonts.text(&mut self.c, false, size, w as f32 * 0.1, y, *colour, &line);
        }
        let a = if all { self.c.all() } else { Area { x: 0, y: self.top, w, h: self.c.h - self.top } };
        self.fb.show(&self.c, Turn::default(), a);
    }
}

fn run(logo: Logo, tty: File) {
    let mut kmsg = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open("/dev/kmsg").ok();
    let mut fonts = Fonts::new();
    let (mut on, mut shown): (Option<(u64, String)>, Option<Shown>) = (None, None);
    while !STOP.load(Ordering::Relaxed) {
        let asked = ASKED.load(Ordering::Relaxed);
        let news = kmsg.as_mut().is_some_and(read) | NEWS.swap(false, Ordering::Relaxed) | asked;
        let now = screen();
        if now != on {
            // The old one's end gives the console back, which the new one's start takes again.
            drop(shown.take());
            shown = now
                .as_ref()
                .and_then(|_| Shown::open(&tty, &logo).map_err(|e| log!("no log under the boot logo: {e}")).ok());
            on = now;
            if let Some(s) = &mut shown {
                s.draw(&mut fonts, true);
            }
        } else if let Some(s) = shown.as_mut().filter(|_| news) {
            s.draw(&mut fonts, false);
        }
        if asked {
            ASKED.store(false, Ordering::Relaxed);
        }
        thread::park_timeout(TICK);
    }
}

/// Starts it, with a logo from the firmware, unless psboot.logo_log=0 is on the kernel's command line.
pub fn start() {
    let asked = psboot_core::kernel_option("logo_log").as_deref().map(psboot_core::boolean);
    if asked == Some(Some(false)) {
        return;
    }
    let logo = match Logo::read() {
        Ok(l) => l,
        Err(e) => {
            if asked.is_some() {
                log!("psboot.logo_log: no boot logo from the firmware: {e}");
            }
            return;
        }
    };
    let Ok(tty) = OpenOptions::new().write(true).open(crate::TTY) else { return };
    let Ok(kept) = tty.try_clone() else { return };
    TTY.store(kept.into_raw_fd(), Ordering::Relaxed);
    // A panic aborts, and an exit runs no thread to its end: neither may leave the shell that follows without
    // a screen.
    let was = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        text();
        was(p)
    }));
    unsafe { libc::atexit(text) };
    psboot_core::listen(heard);
    log!("the log under the boot logo ({}x{} at {},{})", logo.w, logo.drawn, logo.at.0, logo.at.1);
    *DRAWING.lock().unwrap_or_else(|e| e.into_inner()) = Some(thread::spawn(move || run(logo, tty)));
}

/// What is logged so far is on the screen when this returns: the kernel that boots next leaves it there.
pub fn now() {
    let drawing = DRAWING.lock().unwrap_or_else(|e| e.into_inner());
    let Some(t) = drawing.as_ref() else { return };
    ASKED.store(true, Ordering::Relaxed);
    t.thread().unpark();
    for _ in 0..50 {
        if !ASKED.load(Ordering::Relaxed) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// The screen is another's from now on: the console's, or a picture's.
pub(crate) fn stop() {
    let Some(t) = DRAWING.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    STOP.store(true, Ordering::Relaxed);
    t.thread().unpark();
    let _ = t.join();
    let tty = TTY.swap(-1, Ordering::Relaxed);
    if tty >= 0 {
        unsafe { libc::close(tty) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(w: i32, h: i32, bits: u16, rows: &[u8]) -> Vec<u8> {
        let mut b = vec![0u8; 54];
        b[..2].copy_from_slice(b"BM");
        b[10..14].copy_from_slice(&54u32.to_le_bytes());
        b[14..18].copy_from_slice(&40u32.to_le_bytes());
        b[18..22].copy_from_slice(&w.to_le_bytes());
        b[22..26].copy_from_slice(&h.to_le_bytes());
        b[26..28].copy_from_slice(&1u16.to_le_bytes());
        b[28..30].copy_from_slice(&bits.to_le_bytes());
        b.extend_from_slice(rows);
        b
    }

    #[test]
    fn images() {
        // Two rows of three pixels from the bottom up, each padded to four bytes' multiple.
        let rows = [[0u8; 9].as_slice(), &[0; 3], &[3, 2, 1, 6, 5, 4, 9, 8, 7], &[0; 3]].concat();
        let (w, h, px) = bmp(&file(3, 2, 24, &rows)).unwrap();
        assert_eq!((w, h, &px[..]), (3, 2, &[0x010203, 0x040506, 0x070809, 0, 0, 0][..]));
        assert_eq!(drawn(&px, w), 1);
        let (_, _, px) = bmp(&file(1, -2, 32, &[3, 2, 1, 0xff, 0, 0, 0, 0])).unwrap();
        assert_eq!(px, [0x010203, 0]);
        assert!(bmp(&file(3, 2, 24, &rows[..20])).is_none());
        assert!(bmp(&file(3, 2, 8, &rows)).is_none());
        assert!(bmp(b"BM").is_none());
    }

    #[test]
    fn places() {
        let logo = |at| Logo { w: 200, h: 100, px: vec![], at, drawn: 100 };
        assert_eq!(logo((860, 300)).place(1920, 1080), (860, 300));
        // The firmware's mode was smaller, or the logo is not in its middle.
        assert_eq!(logo((412, 200)).place(1920, 1080), (860, 490));
        assert_eq!(logo((860, 1000)).place(1920, 1080), (860, 490));
        assert_eq!(logo((0, 0)).place(100, 50), (0, 0));
    }

    #[test]
    fn lines() {
        // 26 rows a line at 1080: twenty under a logo that ends at 500, the last a line above the screen's end.
        assert_eq!(rows(1080, 500), (534, 20, 26));
        // Over the logo when four have no room under it.
        assert_eq!(rows(1080, 1050), (950, 4, 26));
        assert_eq!(rows(2160, 0), (69, 40, 51));
        assert_eq!(rows(40, 0), (1, 38, 1));
    }

    #[test]
    fn records() {
        assert_eq!(
            record(b"6,339,5140900,-;NET: Registered PF_INET\n SUBSYSTEM=net\n"),
            Some((6, "NET: Registered PF_INET".into()))
        );
        assert_eq!(record(b"3,340,5140901,-,caller=T1;oops\n"), Some((3, "oops".into())));
        assert_eq!(record(b"7,341,5140902,-;debugging\n"), None);
        assert_eq!(record(b"13,342,5140903,-;psboot: its own\n"), None);
        assert_eq!(record(b"no record"), None);
    }
}
