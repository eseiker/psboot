//! How an entry looks in the menu: .VolumeIcon.{png,svg,icns} on its file
//! system, as macOS and rEFInd have it; else the theme's icon for one of its
//! ids; else its os-release LOGO from the entry's hicolor icon theme or
//! pixmaps; else none, and the menu draws a letter in its ANSI_COLOR.
use crate::{MNT, rooted, uki::osrel};
use std::path::Path;
use std::sync::Arc;

#[derive(Clone, Default, PartialEq)]
pub struct Look {
    /// os-release NAME.
    pub name: String,
    /// 0xRRGGBB, from ANSI_COLOR.
    pub color: Option<u32>,
    /// A PNG, SVG or ICNS file's bytes.
    pub icon: Option<Arc<[u8]>>,
    /// The icon is the file system's own (.VolumeIcon), before a theme's.
    pub own: bool,
    /// Names a theme's icons go by: os-release ID with VARIANT_ID, ID, ID_LIKE; or "network", "locked".
    pub ids: Vec<String>,
}

impl Look {
    /// A theme's icon, else a letter on `color`.
    pub fn system(id: &str, name: &str, color: u32) -> Look {
        Look { name: name.into(), color: Some(color), ids: vec![id.into()], ..Default::default() }
    }
}

const MAX: u64 = 2 << 20;

/// `tree` is the entry's tree (/mnt, or where a layout puts it); `uki` the
/// os-release of its unified kernel image, when it has one.
pub fn look(tree: &Path, uki: Option<&str>) -> Look {
    let rel = ["etc/os-release", "usr/lib/os-release"].iter().find_map(|f| read(tree, f));
    let rel = rel.map(|b| String::from_utf8_lossy(&b).into_owned()).or(uki.map(String::from)).unwrap_or_default();
    let own = [".VolumeIcon.png", ".VolumeIcon.svg", ".VolumeIcon.icns"].iter().find_map(|f| read(Path::new(MNT), f));
    let key = |k| osrel(&rel, k).unwrap_or_default();
    let id = key("ID");
    let ids = [(!key("VARIANT_ID").is_empty()).then(|| format!("{id}-{}", key("VARIANT_ID")))]
        .into_iter()
        .flatten()
        .chain([id].into_iter().chain(key("ID_LIKE").split_whitespace()).filter(|s| !s.is_empty()).map(String::from))
        .collect();
    Look {
        name: key("NAME").to_string(),
        color: osrel(&rel, "ANSI_COLOR").and_then(ansi),
        own: own.is_some(),
        icon: own.or_else(|| logo(tree, osrel(&rel, "LOGO")?)).map(Arc::from),
        ids,
    }
}

pub fn has_release(tree: &Path) -> bool {
    ["etc/os-release", "usr/lib/os-release"].iter().any(|f| tree.join(f).exists())
}

/// The largest picture of icon `name`, a scalable one before small ones.
fn logo(tree: &Path, name: &str) -> Option<Vec<u8>> {
    if name.contains('/') {
        return None;
    }
    let theme = |size: &str, ext: &str| format!("usr/share/icons/hicolor/{size}/apps/{name}.{ext}");
    ["512x512", "256x256"]
        .iter()
        .map(|s| theme(s, "png"))
        .chain([theme("scalable", "svg")])
        .chain(["192x192", "128x128", "96x96", "64x64", "48x48"].iter().map(|s| theme(s, "png")))
        .chain(["png", "svg"].iter().map(|e| format!("usr/share/pixmaps/{name}.{e}")))
        .find_map(|f| read(tree, &f))
}

/// `rel` in `tree`, links followed as if `tree` were / ([`rooted::real`]).
fn read(tree: &Path, rel: &str) -> Option<Vec<u8>> {
    let f = crate::open_file(&rooted::real(tree, rel).ok()?, 0).ok()?;
    crate::read_all(f, MAX).ok()
}

/// "0;38;2;R;G;B" or a plain ANSI colour such as "1;34".
fn ansi(s: &str) -> Option<u32> {
    let n: Vec<u32> = s.split(';').filter_map(|x| x.trim().parse().ok()).collect();
    if let Some(i) = n.windows(2).position(|w| w == [38, 2]) {
        let [r, g, b] = n.get(i + 2..i + 5)?.try_into().ok()?;
        return Some((r.min(255) << 16) | (g.min(255) << 8) | b.min(255));
    }
    const BASIC: [u32; 8] = [0x555555, 0xd03a3a, 0x3fae49, 0xc9a227, 0x3a6fd0, 0xa347c2, 0x2fa8b5, 0xb0b0b0];
    n.iter().rev().find(|&&c| (30..38).contains(&c) || (90..98).contains(&c)).map(|c| BASIC[(c % 10) as usize])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn colors() {
        assert_eq!(ansi("0;38;2;138;43;226"), Some(0x8a2be2));
        assert_eq!(ansi("1;34"), Some(0x3a6fd0));
        assert_eq!(ansi("0"), None);
    }

    #[test]
    fn theme_links_stay_in_the_tree() {
        let top = std::env::temp_dir().join(format!("psboot-icon-{}", std::process::id()));
        let t = top.join("tree");
        let apps = t.join("usr/share/icons/hicolor/256x256/apps");
        fs::create_dir_all(&apps).unwrap();
        fs::create_dir_all(t.join("usr/share/pixmaps")).unwrap();
        fs::write(t.join("usr/share/pixmaps/real.png"), b"png").unwrap();
        std::os::unix::fs::symlink("/usr/share/pixmaps/real.png", apps.join("distro-logo.png")).unwrap();
        std::os::unix::fs::symlink("../../../../../../../../etc/passwd", apps.join("bad.png")).unwrap();
        assert_eq!(logo(&t, "distro-logo").as_deref(), Some(&b"png"[..]));
        assert_eq!(logo(&t, "bad"), None);
        // A folder that is a link out of the tree.
        let out = top.join("out");
        fs::create_dir_all(out.join("apps")).unwrap();
        fs::write(out.join("apps/secret.png"), b"S").unwrap();
        std::os::unix::fs::symlink(&out, t.join("usr/share/icons/hicolor/512x512")).unwrap();
        assert_eq!(logo(&t, "secret"), None);
        fs::remove_dir_all(&top).unwrap();
    }
}
