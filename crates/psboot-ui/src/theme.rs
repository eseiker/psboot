//! Themes: `psboot.theme=` or the name in /etc/psboot/theme picks
//! /usr/share/psboot/themes/<name>/theme.toml; what it leaves out is the
//! built-in theme's. Icons for an entry's ids come from the theme's
//! `icons/`, then the packs it names in /usr/share/psboot/icons, then the
//! built-in ones (network, wired, wifi, bluetooth, refresh/restart, power, locked, warning).
use psboot_core::{SHARE, log, option};
use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Selection {
    /// A see-through box behind the icon and its name.
    Tile,
    /// A line around the icon.
    Ring,
    /// A bar under the name.
    Underline,
}

pub struct Theme {
    /// The background: a gradient from top to bottom, darker at the corners by `vignette`.
    pub top: u32,
    pub bottom: u32,
    pub vignette: f32,
    /// A PNG or SVG covering the screen instead.
    pub image: Option<Vec<u8>>,
    pub text: u32,
    pub dim: u32,
    pub selection: u32,
    pub selection_alpha: f32,
    pub style: Selection,
    /// Icon size at 1080 lines.
    pub icon: f32,
    /// The menu's title at the top.
    pub title: bool,
    /// Regular and bold, TTF or OTF.
    pub fonts: Option<(Vec<u8>, Vec<u8>)>,
    icons: Vec<PathBuf>,
}

impl Default for Theme {
    /// Dark grey like a Mac's Startup Manager: big icons in a row, a soft tile on the one picked.
    fn default() -> Theme {
        Theme {
            top: 0x3a3f47,
            bottom: 0x16181c,
            vignette: 0.45,
            image: None,
            text: 0xf5f6f8,
            dim: 0xa3a9b3,
            selection: 0xffffff,
            selection_alpha: 0.14,
            style: Selection::Tile,
            icon: 150.0,
            title: false,
            fonts: None,
            icons: vec![],
        }
    }
}

/// The few TOML the themes need: [section] and key = "string", number, true or false.
fn parse(text: &str) -> HashMap<String, String> {
    let mut section = String::new();
    let mut out = HashMap::new();
    for l in text.lines().map(str::trim) {
        if let Some(s) = l.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = s.trim().to_string();
        } else if let Some((k, v)) = l.split_once('=') {
            let v = v.trim();
            let v = match v.strip_prefix('"') {
                Some(q) => q.split('"').next().unwrap_or_default(),
                None => v.split('#').next().unwrap_or_default().trim(),
            };
            out.insert(format!("{section}.{}", k.trim()), v.to_string());
        }
    }
    out
}

/// The icon packs of `named` ("a, b"), in that order; every one there is, by name, when it names none.
fn packs(named: &str) -> Vec<PathBuf> {
    let dir = Path::new("/").join(SHARE).join("icons");
    let named: Vec<&str> = named.split([',', ' ']).filter(|p| !p.is_empty() && !p.contains('/')).collect();
    if !named.is_empty() {
        return named.iter().map(|p| dir.join(p)).collect();
    }
    let mut all: Vec<PathBuf> = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    all.sort();
    all
}

fn color(s: &str) -> Option<u32> {
    u32::from_str_radix(s.strip_prefix('#')?, 16).ok().filter(|_| s.len() == 7)
}

impl Theme {
    /// The one the command line or /etc/psboot/theme names, else the built-in one.
    pub fn load() -> Theme {
        let want = option("theme");
        let want = want.or_else(|| fs::read_to_string("/etc/psboot/theme").ok().map(|s| s.trim().to_string()));
        let plain = || Theme { icons: packs(""), ..Theme::default() };
        let Some(want) = want.filter(|w| !w.is_empty() && !w.contains('/')) else { return plain() };
        let dir = Path::new("/").join(SHARE).join("themes").join(&want);
        match fs::read_to_string(dir.join("theme.toml")) {
            Ok(t) => Theme::from_dir(&t, &dir),
            Err(e) => {
                log!("theme {want}: {e}");
                plain()
            }
        }
    }

    /// theme.toml's text; its files are in `dir`.
    pub fn from_dir(text: &str, dir: &Path) -> Theme {
        let k = parse(text);
        let mut t = Theme::default();
        let get = |key: &str| k.get(key).map(String::as_str);
        // "nan" is a number to parse, and passes clamp.
        let num = |key: &str| get(key).and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite());
        // Below the theme: joined, "/dev/zero" would be read as it is.
        let below = |f: &&str| Path::new(f).components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
        let file = |key: &str| get(key).filter(below).and_then(|f| fs::read(dir.join(f)).ok());
        if let Some(c) = get("background.color").and_then(color) {
            (t.top, t.bottom) = (c, c);
        }
        t.top = get("background.top").and_then(color).unwrap_or(t.top);
        t.bottom = get("background.bottom").and_then(color).unwrap_or(t.bottom);
        t.vignette = num("background.vignette").unwrap_or(t.vignette).clamp(0.0, 1.0);
        t.image = file("background.image");
        t.text = get("colors.text").and_then(color).unwrap_or(t.text);
        t.dim = get("colors.dim").and_then(color).unwrap_or(t.dim);
        t.selection = get("colors.selection").and_then(color).unwrap_or(t.selection);
        t.selection_alpha = num("colors.selection_alpha").unwrap_or(t.selection_alpha).clamp(0.0, 1.0);
        t.style = match get("layout.selection") {
            Some("ring") => Selection::Ring,
            Some("underline") => Selection::Underline,
            _ => t.style,
        };
        t.icon = num("layout.icon").unwrap_or(t.icon).clamp(48.0, 320.0);
        t.title = get("layout.title").map_or(t.title, |v| v == "true");
        t.fonts = file("fonts.regular").map(|r| (r.clone(), file("fonts.bold").unwrap_or(r)));
        t.icons = [dir.join("icons")].into_iter().chain(packs(get("icons.packs").unwrap_or_default())).collect();
        t
    }

    /// The first icon for one of `ids`, an SVG before a PNG.
    pub fn icon(&self, ids: &[String]) -> Option<Vec<u8>> {
        for id in ids.iter().filter(|i| !i.contains('/')) {
            for d in &self.icons {
                if let Some(b) = ["svg", "png"].iter().find_map(|e| fs::read(d.join(format!("{id}.{e}"))).ok()) {
                    return Some(b);
                }
            }
            if let Some(b) = builtin(id) {
                return Some(b.as_bytes().to_vec());
            }
        }
        None
    }
}

/// psboot's own icons, white on a soft disc like a Mac's.
fn builtin(id: &str) -> Option<&'static str> {
    Some(match id {
        "network" => {
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#4aa3df"/><stop offset="1" stop-color="#1f5f9e"/></linearGradient></defs><circle cx="64" cy="64" r="58" fill="url(#g)"/><g fill="none" stroke="#fff" stroke-width="5"><circle cx="64" cy="64" r="38"/><ellipse cx="64" cy="64" rx="16" ry="38"/><path d="M26 64h76M32 44h64M32 84h64"/></g></svg>"##
        }
        "wifi" => {
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#5ab0f0"/><stop offset="1" stop-color="#2463b5"/></linearGradient></defs><circle cx="64" cy="64" r="58" fill="url(#g)"/><g fill="none" stroke="#fff" stroke-width="8" stroke-linecap="round"><path d="M30 56a48 48 0 0 1 68 0"/><path d="M41 68a32 32 0 0 1 46 0"/><path d="M52 80a16 16 0 0 1 24 0"/></g><circle cx="64" cy="92" r="6" fill="#fff"/></svg>"##
        }
        "bluetooth" => {
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#5ab0f0"/><stop offset="1" stop-color="#2463b5"/></linearGradient></defs><circle cx="64" cy="64" r="58" fill="url(#g)"/><path d="M44 46l40 36-20 18V28l20 18-40 36" fill="none" stroke="#fff" stroke-width="8" stroke-linecap="round" stroke-linejoin="round"/></svg>"##
        }
        "wired" => {
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#5ab0f0"/><stop offset="1" stop-color="#2463b5"/></linearGradient></defs><circle cx="64" cy="64" r="58" fill="url(#g)"/><path d="M38 44h52v34H78v10H50V78H38z" fill="#fff"/><path d="M48 52v10M56 52v10M64 52v10M72 52v10M80 52v10" stroke="#2463b5" stroke-width="4"/></svg>"##
        }
        "power" => {
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#8b929c"/><stop offset="1" stop-color="#4b5058"/></linearGradient></defs><circle cx="64" cy="64" r="58" fill="url(#g)"/><g fill="none" stroke="#fff" stroke-width="8" stroke-linecap="round"><path d="M46 44a28 28 0 1 0 36 0"/><path d="M64 32v30"/></g></svg>"##
        }
        "refresh" | "restart" => {
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#8b929c"/><stop offset="1" stop-color="#4b5058"/></linearGradient></defs><circle cx="64" cy="64" r="58" fill="url(#g)"/><path d="M88 52a28 28 0 1 0 4 22" fill="none" stroke="#fff" stroke-width="8" stroke-linecap="round"/><path d="M96 34v24H72z" fill="#fff"/></svg>"##
        }
        "locked" => {
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#8b929c"/><stop offset="1" stop-color="#4b5058"/></linearGradient></defs><circle cx="64" cy="64" r="58" fill="url(#g)"/><path d="M48 58V46a16 16 0 0 1 32 0v12" fill="none" stroke="#fff" stroke-width="7"/><rect x="38" y="56" width="52" height="40" rx="7" fill="#fff"/><circle cx="64" cy="74" r="5" fill="#4b5058"/><rect x="62" y="74" width="4" height="12" fill="#4b5058"/></svg>"##
        }
        "warning" => {
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><path d="M64 16l54 94H10z" fill="#f5b400" stroke="#fff" stroke-width="12" stroke-linejoin="round"/><path d="M64 16l54 94H10z" fill="#f5b400"/><path d="M64 52v28" stroke="#1f1f1f" stroke-width="11" stroke-linecap="round"/><circle cx="64" cy="96" r="6.5" fill="#1f1f1f"/></svg>"##
        }
        "advanced" => {
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#8b929c"/><stop offset="1" stop-color="#4b5058"/></linearGradient></defs><circle cx="64" cy="64" r="58" fill="url(#g)"/><g fill="none" stroke="#fff" stroke-width="8" stroke-linecap="round"><path d="M40 44h48M40 64h48M40 84h48"/></g><g fill="#fff"><circle cx="54" cy="44" r="8"/><circle cx="76" cy="64" r="8"/><circle cx="50" cy="84" r="8"/></g></svg>"##
        }
        "terminal" => {
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#8b929c"/><stop offset="1" stop-color="#4b5058"/></linearGradient></defs><circle cx="64" cy="64" r="58" fill="url(#g)"/><rect x="32" y="38" width="64" height="52" rx="6" fill="#fff"/><path d="M42 54l10 8-10 8" fill="none" stroke="#4b5058" stroke-width="5" stroke-linecap="round" stroke-linejoin="round"/><path d="M58 72h16" stroke="#4b5058" stroke-width="5" stroke-linecap="round"/></svg>"##
        }
        "folder" => {
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#5ab0f0"/><stop offset="1" stop-color="#2463b5"/></linearGradient></defs><circle cx="64" cy="64" r="58" fill="url(#g)"/><path d="M34 46a4 4 0 0 1 4-4h16l6 6h30a4 4 0 0 1 4 4v32a4 4 0 0 1-4 4H38a4 4 0 0 1-4-4z" fill="#fff"/></svg>"##
        }
        "file" => {
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#8b929c"/><stop offset="1" stop-color="#4b5058"/></linearGradient></defs><circle cx="64" cy="64" r="58" fill="url(#g)"/><path d="M46 32h26l14 14v46a4 4 0 0 1-4 4H46a4 4 0 0 1-4-4V36a4 4 0 0 1 4-4z" fill="#fff"/><path d="M72 32v14h14" fill="none" stroke="#4b5058" stroke-width="4"/></svg>"##
        }
        "disk" => {
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#8b929c"/><stop offset="1" stop-color="#4b5058"/></linearGradient></defs><circle cx="64" cy="64" r="58" fill="url(#g)"/><rect x="30" y="48" width="68" height="32" rx="6" fill="#fff"/><circle cx="84" cy="64" r="5" fill="#4b5058"/><path d="M40 64h28" stroke="#4b5058" stroke-width="4"/></svg>"##
        }
        "kernel" => {
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#5ab0f0"/><stop offset="1" stop-color="#2463b5"/></linearGradient></defs><circle cx="64" cy="64" r="58" fill="url(#g)"/><path d="M64 30l28 16v36L64 98 36 82V46z" fill="#fff"/><path d="M64 30v34l28-18M64 64L36 46" fill="none" stroke="#2463b5" stroke-width="4"/></svg>"##
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml() {
        let k = "# a theme\n[background]\ntop = \"#102030\"\nvignette = 0.2 # less\n[layout]\nselection = \"ring\"\nicon = 128\ntitle = true\n";
        let dir = std::env::temp_dir().join(format!("psboot-theme-{}", std::process::id()));
        fs::create_dir_all(dir.join("icons")).unwrap();
        fs::write(dir.join("icons/fedora.png"), b"png").unwrap();
        let t = Theme::from_dir(k, &dir);
        assert_eq!((t.top, t.bottom, t.vignette), (0x102030, Theme::default().bottom, 0.2));
        assert_eq!((t.style, t.icon, t.title), (Selection::Ring, 128.0, true));
        let bad = format!(
            "[layout]\nicon = nan\n[background]\nvignette = inf\nimage = \"{}\"\n",
            dir.join("icons/fedora.png").display()
        );
        let b = Theme::from_dir(&bad, &dir);
        assert_eq!((b.icon, b.vignette, b.image), (150.0, 0.45, None));
        assert_eq!(Theme::from_dir("[background]\nimage = \"icons/fedora.png\"\n", &dir).image.unwrap(), b"png");
        assert!(Theme::from_dir("[background]\nimage = \"icons/../icons/fedora.png\"\n", &dir).image.is_none());
        let ids = |v: &[&str]| v.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(t.icon(&ids(&["bazzite", "fedora"])).unwrap(), b"png");
        assert!(t.icon(&ids(&["network"])).unwrap().starts_with(b"<svg"));
        assert!(t.icon(&ids(&["arch"])).is_none());
        fs::remove_dir_all(dir).unwrap();
    }
}
