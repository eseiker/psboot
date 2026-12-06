//! Screenshots of a QEMU screen until the guest's psboot says it is booting: keeps the last one before, checks it
//! shows the menu (a background that is not the console's black). TYPE=<text> types it, then Enter, when psboot asks
//! for a passphrase. POINT=1 points QEMU's tablet at the entry right of the highlighted one (the classic theme's blue
//! tile), and clicks. With <key>,... it presses those keys once the menu has shown for a while.
//! STEPS=<text>:<key>,...;... presses each step's keys once the serial log shows its text, in order; a key =<text>
//! types that text, and ctrl-x is x with Ctrl held.

use crate::Result;
use crate::qmp::Qmp;
use serde_json::json;
use std::fs;
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

/// The classic theme's selection colour, which the highlighted tile is drawn in.
fn selection() -> [u8; 3] {
    let theme = include_str!("../../../themes/classic/theme.toml");
    let hex = theme.lines().find_map(|l| l.strip_prefix("selection = \"#")?.strip_suffix('"'));
    let n = hex.and_then(|h| u32::from_str_radix(h, 16).ok()).expect("themes/classic: selection = \"#rrggbb\"");
    [(n >> 16) as u8, (n >> 8) as u8, n as u8]
}

/// `log` without the kernel's own lines ("[    3.402587] ...\n"): the kernel writes them to the serial port in the
/// middle of a line of psboot's.
fn without_kernel_lines(log: &str) -> String {
    let mut out = String::with_capacity(log.len());
    let mut rest = log;
    while let Some(i) = rest.find('[') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let stamp = after.find("] ").map(|j| &after[..j]);
        let kernel = stamp.is_some_and(|t| {
            let t = t.trim_start();
            t.split_once('.').is_some_and(|(a, b)| {
                !a.is_empty() && !b.is_empty() && a.bytes().chain(b.bytes()).all(|c| c.is_ascii_digit())
            })
        });
        match (kernel, after.find('\n')) {
            (true, Some(n)) => rest = &after[n + 1..],
            (true, None) => rest = "",
            (false, _) => {
                out.push('[');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

pub fn run(qmp: &str, serial: &str, out: &str, keys: Option<&str>) -> Result {
    for _ in 0..100 {
        if Path::new(qmp).exists() {
            break;
        }
        sleep(Duration::from_millis(100));
    }
    let mut q = Qmp::connect(qmp)?;
    let (next, last) = (format!("{out}.next.ppm"), format!("{out}.ppm"));
    let mut typing = std::env::var("TYPE").unwrap_or_default();
    let mut pointing = std::env::var("POINT").is_ok_and(|p| p == "1");
    let steps = std::env::var("STEPS").unwrap_or_default();
    let mut steps = steps.split(';').filter_map(|s| s.rsplit_once(':')).peekable();
    let (mut shots, mut menus) = (0, 0);
    let end = Instant::now() + Duration::from_secs(600);
    loop {
        if Instant::now() > end {
            return Err("no 'psboot: booting' in time".into());
        }
        let log = fs::read(serial).map(|l| without_kernel_lines(&String::from_utf8_lossy(&l))).unwrap_or_default();
        if ["psboot: booting", "psboot: power button", "Kernel panic"].iter().any(|s| log.contains(s)) {
            break;
        }
        if !typing.is_empty() && log.contains("psboot: Passphrase for") {
            // Once the prompt reads the keyboard.
            sleep(Duration::from_secs(2));
            type_text(&mut q, &typing)?;
            q.key("ret")?;
            typing.clear();
        }
        if let Some((text, keys)) = steps.peek().filter(|s| log.contains(s.0)) {
            println!("{out}: {text}: {keys}");
            // Once the menu reads the keyboard.
            sleep(Duration::from_secs(2));
            for k in keys.split(',') {
                match k.strip_prefix('=') {
                    Some(t) => type_text(&mut q, t)?,
                    None => q.key(k)?,
                }
                sleep(Duration::from_millis(300));
            }
            steps.next();
        }
        if q.cmd("screendump", json!({"filename": next})).is_ok() {
            shots += 1;
            let (w, h, px) = ppm(&next)?;
            if px[..3].iter().any(|&c| c > 8) {
                menus += 1;
                fs::rename(&next, &last).map_err(|e| e.to_string())?;
                if pointing && click_next(&mut q, out, w, h, &px)? {
                    pointing = false;
                }
                // The keyboard's driver comes after the menu's first picture.
                if let Some(keys) = keys.filter(|_| menus == 4) {
                    for k in keys.split(',') {
                        q.key(k)?;
                        sleep(Duration::from_millis(300));
                    }
                }
            }
        }
        sleep(Duration::from_millis(500));
    }
    if Path::new(&next).exists() {
        // Without a menu, the last screen shows what was there instead.
        if menus > 0 { fs::remove_file(&next) } else { fs::rename(&next, &last) }.map_err(|e| e.to_string())?;
    }
    println!("{out}: {menus} of {shots} screenshots show the menu");
    if Path::new(&last).exists() {
        let (w, h, px) = ppm(&last)?;
        png(&format!("{out}.png"), w, h, &px)?;
        fs::remove_file(&last).map_err(|e| e.to_string())?;
    }
    if menus == 0 {
        return Err(format!("{out}: no menu on the screen ({out}.png is the last screen)"));
    }
    Ok(())
}

/// Lower-case letters, digits, space, -, . and =
fn type_text(q: &mut Qmp, text: &str) -> Result {
    for c in text.chars() {
        let k = match c {
            ' ' => "spc".to_string(),
            '-' => "minus".into(),
            '.' => "dot".into(),
            '=' => "equal".into(),
            c => c.to_string(),
        };
        q.key(&k)?;
        sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// Width, height, RGB of a binary PPM, as QEMU writes it.
fn ppm(path: &str) -> Result<(usize, usize, Vec<u8>)> {
    let d = fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let head = String::from_utf8_lossy(&d[..d.len().min(64)]);
    let mut f = head.split_ascii_whitespace().skip(1).map(|n| n.parse::<usize>());
    let (Some(Ok(w)), Some(Ok(h))) = (f.next(), f.next()) else { return Err(format!("{path}: not a PPM")) };
    let px = d.get(d.len().saturating_sub(w * h * 3)..).filter(|p| p.len() == w * h * 3);
    Ok((w, h, px.ok_or(format!("{path}: short"))?.to_vec()))
}

/// Moves to the right of the highlight's box, by its width, and clicks.
fn click_next(q: &mut Qmp, out: &str, w: usize, h: usize, px: &[u8]) -> Result<bool> {
    let colour = selection();
    let sel: Vec<(usize, usize)> =
        px.chunks_exact(3).enumerate().filter(|(_, p)| *p == colour).map(|(i, _)| (i % w, i / w)).collect();
    let (Some(x0), Some(x1)) = (sel.iter().map(|p| p.0).min(), sel.iter().map(|p| p.0).max()) else { return Ok(false) };
    let (y0, y1) = (sel.iter().map(|p| p.1).min().unwrap(), sel.iter().map(|p| p.1).max().unwrap());
    let (x, y) = (x1 + (x1 - x0) / 2 + 10, (y0 + y1) / 2);
    let abs = |axis, v: usize, n: usize| json!({"type": "abs", "data": {"axis": axis, "value": v * 0x7fff / (n - 1)}});
    q.cmd("input-send-event", json!({"events": [abs("x", x, w), abs("y", y, h)]}))?;
    sleep(Duration::from_millis(500));
    for down in [true, false] {
        q.cmd("input-send-event", json!({"events": [{"type": "btn", "data": {"down": down, "button": "left"}}]}))?;
        sleep(Duration::from_millis(100));
    }
    println!("{out}: clicked at {x},{y}");
    Ok(true)
}

fn png(path: &str, w: usize, h: usize, rgb: &[u8]) -> Result {
    let f = fs::File::create(path).map_err(|e| format!("{path}: {e}"))?;
    let mut e = png::Encoder::new(f, w as u32, h as u32);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    e.write_header().and_then(|mut wr| wr.write_image_data(rgb)).map_err(|e| format!("{path}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_selection() {
        assert_eq!(selection(), [0x2f, 0x6f, 0xed]);
    }

    #[test]
    fn kernel_lines_inside_ours() {
        let log =
            "psboot: editing [    3.402587] EXT4-fs (vda): unmounting filesystem 63.\nthe kernel arguments of x\n";
        assert_eq!(without_kernel_lines(log), "psboot: editing the kernel arguments of x\n");
        assert_eq!(without_kernel_lines("[    0.000000] Command line: a\npsboot: [x] [1.] ok"), "psboot: [x] [1.] ok");
    }
}
