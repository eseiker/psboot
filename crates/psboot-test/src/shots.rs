//! Screenshots of a QEMU screen until psboot boots; the last must show the menu. TYPE=<passphrase>; POINT=1 clicks
//! the entry right of the highlighted one; STEPS=<serial text>:<key>,...;... (a key =<text> types it).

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
        let log = fs::read(serial).map(|l| crate::said(&String::from_utf8_lossy(&l))).unwrap_or_default();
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

/// No menu, and psboot.logo_log not 0: once psboot boots the entry, a screen has the firmware's logo, as the first
/// picture had it for the most part, and lines of the log over it from the top left. `<out>.png` is the last
/// screen looked at.
pub fn logo(qmp: &str, serial: &str, out: &str) -> Result {
    for _ in 0..100 {
        if Path::new(qmp).exists() {
            break;
        }
        sleep(Duration::from_millis(100));
    }
    let mut q = Qmp::connect(qmp)?;
    let shot = format!("{out}.ppm");
    let (mut first, mut last) = (None, Err(format!("{out}: no screen after 'psboot: booting'")));
    let end = Instant::now() + Duration::from_secs(600);
    // Until the entry's system turns the machine off.
    while last.is_err() && q.cmd("screendump", json!({"filename": shot})).is_ok() {
        let log = fs::read(serial).map(|l| crate::said(&String::from_utf8_lossy(&l))).unwrap_or_default();
        let now = ppm(&shot)?;
        if log.contains("psboot: booting") {
            png(&format!("{out}.png"), now.0, now.1, &now.2)?;
            last = logo_shown(out, &log, first.as_ref(), &now);
        } else if first.is_none() && now.2.iter().any(|&c| c > 8) {
            first = Some(now);
        }
        if Instant::now() > end || log.contains("Kernel panic") {
            break;
        }
        sleep(Duration::from_millis(200));
    }
    let _ = fs::remove_file(&shot);
    println!("{}", last?);
    Ok(())
}

type Shot = (usize, usize, Vec<u8>);

fn logo_shown(out: &str, log: &str, first: Option<&Shot>, (w, h, px): &Shot) -> Result<String> {
    let said =
        log.lines().rev().find_map(|l| l.split_once("psboot: the log over the boot logo (")?.1.strip_suffix(')'));
    let (lw, lh, x, y) = said.and_then(logo_at).ok_or(format!("{out}: psboot did not say where the logo is"))?;
    if x + lw > *w || y + lh > *h {
        return Err(format!("{out}: a logo {lw}x{lh} at {x},{y} on a screen {w}x{h}"));
    }
    let rows = |px: &[u8]| -> Vec<u8> { (y..y + lh).flat_map(|r| px[(r * w + x) * 3..][..lw * 3].to_vec()).collect() };
    let lit = |px: &[u8]| px.iter().filter(|&&c| c > 64).count();
    let ours = rows(px);
    if lit(&ours) == 0 {
        return Err(format!("{out}: no logo on the screen ({out}.png)"));
    }
    // Lines of the log go over it: most of it as the firmware drew it, when the screen is the firmware's.
    if let Some(f) = first.filter(|f| (f.0, f.1) == (*w, *h)) {
        let same = rows(&f.2).chunks(3).zip(ours.chunks(3)).filter(|(a, b)| a == b).count();
        if same * 2 < lw * lh {
            return Err(format!("{out}: the logo is not as the firmware drew it ({out}.png)"));
        }
    }
    // The log from the top left: left of the logo.
    let left = lit(&(0..*h).flat_map(|r| px[r * w * 3..][..x * 3].to_vec()).collect::<Vec<u8>>());
    if left < 200 {
        return Err(format!("{out}: no log over the logo ({out}.png)"));
    }
    Ok(format!("{out}: the logo {lw}x{lh} at {x},{y}, the log over it"))
}

/// "<width>x<rows> at <x>,<y>", as psboot logs its logo.
fn logo_at(s: &str) -> Option<(usize, usize, usize, usize)> {
    let (size, at) = s.split_once(" at ")?;
    let ((w, h), (x, y)) = (size.split_once('x')?, at.split_once(',')?);
    Some((w.parse().ok()?, h.parse().ok()?, x.parse().ok()?, y.parse().ok()?))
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

/// Moves beside the highlight's box, by its width, and clicks: to the side the centred row has more of.
fn click_next(q: &mut Qmp, out: &str, w: usize, h: usize, px: &[u8]) -> Result<bool> {
    let colour = selection();
    let sel: Vec<(usize, usize)> =
        px.chunks_exact(3).enumerate().filter(|(_, p)| *p == colour).map(|(i, _)| (i % w, i / w)).collect();
    let (Some(x0), Some(x1)) = (sel.iter().map(|p| p.0).min(), sel.iter().map(|p| p.0).max()) else { return Ok(false) };
    let (y0, y1) = (sel.iter().map(|p| p.1).min().unwrap(), sel.iter().map(|p| p.1).max().unwrap());
    let step = (x1 - x0) / 2 + 10;
    let x = if (x0 + x1) / 2 < w / 2 { x1 + step } else { x0.saturating_sub(step) };
    let y = (y0 + y1) / 2;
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
    fn logo_and_log() {
        // A logo 2x1 at 10,1 on a screen 40x40, and lines of the log left of it.
        let log = "psboot: the log over the boot logo (2x1 at 10,1)\n";
        let shot = |logo: u8, lines: bool| -> Shot {
            let mut px = vec![0u8; 40 * 40 * 3];
            px[(40 + 10) * 3..][..6].fill(logo);
            for r in (20..40).filter(|_| lines) {
                px[r * 40 * 3..][..10 * 3].fill(255);
            }
            (40, 40, px)
        };
        let first = shot(200, false);
        assert!(logo_shown("t", log, Some(&first), &shot(200, true)).is_ok());
        assert!(logo_shown("t", log, None, &shot(200, true)).is_ok());
        assert!(logo_shown("t", log, Some(&first), &first).is_err_and(|e| e.contains("no log over")));
        assert!(logo_shown("t", log, Some(&first), &shot(100, true)).is_err_and(|e| e.contains("not as the firmware")));
        assert!(logo_shown("t", log, None, &shot(0, true)).is_err_and(|e| e.contains("no logo")));
        assert!(logo_shown("t", "", None, &first).is_err_and(|e| e.contains("did not say")));
        assert!(logo_shown("t", "psboot: the log over the boot logo (9x40 at 1,1)", None, &first).is_err());
    }
}
