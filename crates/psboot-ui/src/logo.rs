//! Unless psboot.logo_log=0: the firmware's boot logo (ACPI's BGRT) stays on the screen as its background, scaled
//! to it, the kernel's log and psboot's over it in the console's font, until the menu, a dialog, a shell or a
//! failure takes the screen, or the kernel that boots does.
use crate::fb::Fb;
use crate::gfx::{Area, Canvas};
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
const KEPT: usize = 64;
/// Records of the kernel's log read before the screen is drawn again.
const BURST: usize = 2048;
const TICK: Duration = Duration::from_millis(100);
/// The kernel's TER10x18 and TER16x32 (psboot's kernels have no other font): Terminus Font Bold, ' ' to '~', a
/// row two bytes from the left, rows from the top.
const TER18: &[u8] = include_bytes!("../fonts/terminus/ter-u18b.bin");
const TER32: &[u8] = include_bytes!("../fonts/terminus/ter-u32b.bin");

const OURS: u32 = 0xffffff;
const SHADOW: u32 = 0x000000;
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

impl Logo {
    fn read() -> Result<Logo, String> {
        let number = |f: &str| fs::read_to_string(format!("{BGRT}/{f}")).ok()?.trim().parse::<usize>().ok();
        let image =
            psboot_core::read_file(format!("{BGRT}/image"), IMAGE_MAX).map_err(|e| format!("{BGRT}/image: {e}"))?;
        let (w, h, px) = bmp(&image).ok_or("its image is no BMP of 24 or 32 bits a pixel")?;
        let at = (number("xoffset").unwrap_or(0), number("yoffset").unwrap_or(0));
        Ok(Logo { w, h, px, at })
    }

    /// Where it goes on a screen `w` by `h`, and how much bigger: where the firmware drew it when that is the
    /// middle of this screen's width; scaled with its place when the firmware's screen was as wide as twice its
    /// left edge and its width (another mode than the firmware's); else in the middle, made smaller to fit.
    fn place(&self, w: usize, h: usize) -> (usize, usize, f32) {
        let (x, y) = self.at;
        let fits = |x: usize, y: usize, f: f32| x + size(self.w, f) <= w && y + size(self.h, f) <= h;
        let theirs = 2 * x + self.w;
        if theirs.abs_diff(w) <= w / 50 && fits(x, y, 1.0) {
            return (x, y, 1.0);
        }
        let f = w as f32 / theirs as f32;
        let (sx, sy) = ((x as f32 * f) as usize, (y as f32 * f) as usize);
        if theirs.abs_diff(w) > w / 50 && fits(sx, sy, f) {
            return (sx, sy, f);
        }
        let f = (w as f32 / self.w as f32).min(h as f32 / self.h as f32).min(1.0);
        ((w - size(self.w, f)) / 2, (h - size(self.h, f)) / 2, f)
    }

    /// Its pixels `f` times as big: each the mean of those it covers.
    fn scaled(&self, f: f32) -> (usize, usize, Vec<u32>) {
        if (f - 1.0).abs() < 0.01 {
            return (self.w, self.h, self.px.clone());
        }
        let (w, h) = (size(self.w, f), size(self.h, f));
        let span = |i: usize, n: usize| {
            let a = ((i as f32 / f) as usize).min(n - 1);
            (a, (((i + 1) as f32 / f).ceil() as usize).clamp(a + 1, n))
        };
        let mut px = Vec::with_capacity(w * h);
        for y in 0..h {
            let (y0, y1) = span(y, self.h);
            for x in 0..w {
                let (x0, x1) = span(x, self.w);
                let (mut sum, n) = ([0u32; 3], ((y1 - y0) * (x1 - x0)) as u32);
                for p in (y0..y1).flat_map(|sy| &self.px[sy * self.w..][x0..x1]) {
                    sum[0] += p >> 16 & 0xff;
                    sum[1] += p >> 8 & 0xff;
                    sum[2] += p & 0xff;
                }
                px.push(((sum[0] / n) << 16) | ((sum[1] / n) << 8) | (sum[2] / n));
            }
        }
        (w, h, px)
    }
}

/// `n` pixels `f` times as big, at least one.
fn size(n: usize, f: f32) -> usize {
    ((n as f32 * f).round() as usize).max(1)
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

/// The console's font on a screen `w` by `h`, as fbcon and earlycon=efifb choose it (lib/fonts/fonts.c
/// get_default_font): width, height and glyphs.
fn font(w: usize, h: usize) -> (usize, usize, &'static [u8]) {
    // Smaller letters lose a point for every thousand cells past 20000; the first font wins a tie.
    let points = |cw: usize, ch: usize| (20 - ((w / cw) * (h / ch) / 1000) as i64).min(0);
    if points(16, 32) > points(10, 18) { (16, 32, TER32) } else { (10, 18, TER18) }
}

/// The rows of `c` in `font`: '?' for what it has not.
fn glyph(font: &'static [u8], ch: usize, c: char) -> impl Iterator<Item = u16> {
    let i = if (' '..='~').contains(&c) { c as usize - 0x20 } else { '?' as usize - 0x20 };
    font[i * 2 * ch..][..2 * ch].chunks_exact(2).map(|r| u16::from_be_bytes([r[0], r[1]]))
}

struct Shown {
    fb: Fb,
    c: Canvas,
    /// The picture without the lines.
    under: Vec<u32>,
    rows: usize,
    font: (usize, usize, &'static [u8]),
}

impl Shown {
    fn open(tty: &File, logo: &Logo) -> std::io::Result<Shown> {
        let fb = Fb::open(tty)?;
        let mut c = Canvas::new(fb.w, fb.h);
        let (x, y, f) = logo.place(c.w, c.h);
        let (w, h, px) = logo.scaled(f);
        for (row, to) in px.chunks_exact(w).zip(y..c.h) {
            let n = w.min(c.w - x);
            c.px[to * c.w + x..][..n].copy_from_slice(&row[..n]);
        }
        log!("the log over the boot logo ({w}x{h} at {x},{y})");
        let font = font(c.w, c.h);
        let rows = (c.h / font.1).clamp(1, KEPT);
        Ok(Shown { fb, under: c.px.clone(), c, rows, font })
    }

    fn draw(&mut self, all: bool) {
        let (w, (cw, ch, font)) = (self.c.w, self.font);
        let end = (self.rows * ch).min(self.c.h);
        self.c.px[..end * w].copy_from_slice(&self.under[..end * w]);
        // Not while they are drawn: a line logged meanwhile waits for nothing.
        let lines: Vec<(u32, String)> = {
            let kept = LINES.lock().unwrap_or_else(|e| e.into_inner());
            kept.iter().skip(kept.len().saturating_sub(self.rows)).cloned().collect()
        };
        // Under each letter, the same a pixel or two down and right (18 and 32 rows): the lines read over the logo.
        for at in [ch / 16, 0] {
            for (i, (fg, line)) in lines.iter().enumerate() {
                let colour = if at == 0 { *fg } else { SHADOW };
                for (j, c) in line.chars().take(w / cw).enumerate() {
                    for (y, row) in glyph(font, ch, c).enumerate().filter(|(y, _)| i * ch + y + at < end) {
                        for x in (0..cw).filter(|x| row << x & 0x8000 != 0 && j * cw + x + at < w) {
                            self.c.px[(i * ch + y + at) * w + j * cw + x + at] = colour;
                        }
                    }
                }
            }
        }
        let a = if all { self.c.all() } else { Area { x: 0, y: 0, w, h: end } };
        self.fb.show(&self.c, Turn::default(), a);
    }
}

fn run(logo: Logo, tty: File) {
    let mut kmsg = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open("/dev/kmsg").ok();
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
                .and_then(|_| Shown::open(&tty, &logo).map_err(|e| log!("no log over the boot logo: {e}")).ok());
            on = now;
            if let Some(s) = &mut shown {
                s.draw(true);
            }
        } else if let Some(s) = shown.as_mut().filter(|_| news) {
            s.draw(false);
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
    log!("the firmware's boot logo: {}x{} at {},{}", logo.w, logo.h, logo.at.0, logo.at.1);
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
        let (_, _, px) = bmp(&file(1, -2, 32, &[3, 2, 1, 0xff, 0, 0, 0, 0])).unwrap();
        assert_eq!(px, [0x010203, 0]);
        assert!(bmp(&file(3, 2, 24, &rows[..20])).is_none());
        assert!(bmp(&file(3, 2, 8, &rows)).is_none());
        assert!(bmp(b"BM").is_none());
    }

    #[test]
    fn places() {
        let logo = |at| Logo { w: 200, h: 100, px: vec![], at };
        assert_eq!(logo((860, 300)).place(1920, 1080), (860, 300, 1.0));
        // The firmware's screen was 1024 wide: as big on this one.
        assert_eq!(logo((412, 200)).place(1920, 1080), (772, 375, 1.875));
        // Drawn for 4K on a 1080p screen: half as big.
        assert_eq!(logo((1820, 1000)).place(1920, 1080), (910, 500, 0.5));
        // Not in the middle of any screen it fits, or too low: in the middle, made smaller to fit.
        assert_eq!(logo((860, 1000)).place(1920, 1080), (860, 490, 1.0));
        assert_eq!(logo((0, 0)).place(100, 50), (0, 0, 0.5));
    }

    #[test]
    fn scales() {
        let logo = Logo { w: 2, h: 2, px: vec![0x000000, 0x0000ff, 0x00ff00, 0xff0000], at: (0, 0) };
        assert_eq!(logo.scaled(0.5), (1, 1, vec![0x3f3f3f]));
        let (w, h, px) = logo.scaled(2.0);
        assert_eq!((w, h, px[0], px[3], px[15]), (4, 4, 0, 0x0000ff, 0xff0000));
        assert_eq!(logo.scaled(1.0).2, logo.px);
    }

    #[test]
    fn fonts() {
        let size = |w, h| (font(w, h).0, font(w, h).1);
        assert_eq!(size(1280, 720), (10, 18));
        assert_eq!(size(1920, 1080), (10, 18));
        assert_eq!(size(2560, 1440), (10, 18));
        assert_eq!(size(3840, 2160), (16, 32));
        assert_eq!((TER18.len(), TER32.len()), (95 * 36, 95 * 64));
        // Terminus's A: its bar on row 9 of 18; what it has not is a '?'.
        assert_eq!(glyph(TER18, 18, 'A').nth(9), Some(0x7f80));
        assert!(glyph(TER32, 32, 'é').eq(glyph(TER32, 32, '?')));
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
