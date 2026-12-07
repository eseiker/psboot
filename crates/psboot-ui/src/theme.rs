//! Themes: `psboot.theme=` or /etc/psboot/theme names /usr/share/psboot/themes/<name>/theme.toml, over the
//! built-in one. Icons come from the theme's `icons/`, the packs in /usr/share/psboot/icons, then icons/ here.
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
                return Some(b);
            }
        }
        None
    }
}

/// A disc's colours, top to bottom.
type Gradient = (&'static str, &'static str);

const BLUE: Gradient = ("#5ab0f0", "#2463b5");
const GREY: Gradient = ("#8b929c", "#4b5058");

/// psboot's own icons, white on a soft disc like a Mac's: their ids, the disc's gradient and the picture on it.
const BUILTIN: &[(&[&str], Option<Gradient>, &str)] = &[
    (&["network"], Some(("#4aa3df", "#1f5f9e")), include_str!("../icons/network.svg")),
    (&["wifi"], Some(BLUE), include_str!("../icons/wifi.svg")),
    (&["bluetooth"], Some(BLUE), include_str!("../icons/bluetooth.svg")),
    (&["wired"], Some(BLUE), include_str!("../icons/wired.svg")),
    (&["folder"], Some(BLUE), include_str!("../icons/folder.svg")),
    (&["kernel"], Some(BLUE), include_str!("../icons/kernel.svg")),
    (&["power"], Some(GREY), include_str!("../icons/power.svg")),
    (&["refresh", "restart"], Some(GREY), include_str!("../icons/refresh.svg")),
    (&["locked"], Some(GREY), include_str!("../icons/locked.svg")),
    (&["advanced"], Some(GREY), include_str!("../icons/advanced.svg")),
    (&["terminal", "efi-shell"], Some(GREY), include_str!("../icons/terminal.svg")),
    (&["file"], Some(GREY), include_str!("../icons/file.svg")),
    (&["disk"], Some(GREY), include_str!("../icons/disk.svg")),
    (&["warning"], None, include_str!("../icons/warning.svg")),
];

fn builtin(id: &str) -> Option<Vec<u8>> {
    let &(_, disc, svg) = BUILTIN.iter().find(|b| b.0.contains(&id))?;
    let Some((top, bottom)) = disc else { return Some(svg.as_bytes().to_vec()) };
    // The disc goes under the picture: first after the <svg> tag.
    let at = svg.find('>')? + 1;
    let disc = format!(
        concat!(
            r#"<defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1">"#,
            r#"<stop offset="0" stop-color="{}"/><stop offset="1" stop-color="{}"/></linearGradient></defs>"#,
            r#"<circle cx="64" cy="64" r="58" fill="url(#g)"/>"#,
        ),
        top, bottom
    );
    Some(format!("{}{disc}{}", &svg[..at], &svg[at..]).into_bytes())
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
