//! The Linux entries of a GRUB configuration: menuentry (in submenus too) with linux and initrd, set, probe
//! --fs-uuid, variables and GRUB's quoting. Everything else is skipped, the commands inside if and the like
//! included.
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

#[derive(Debug, Default, PartialEq)]
pub struct Entry {
    pub title: String,
    pub kernel: String,
    pub initrd: Vec<String>,
    pub options: String,
}

/// Its words as GRUB splits them: quotes, `\`, `$name` and `${name}` (a value is not split again); a `#`
/// starting a word starts a comment.
fn words(line: &str, vars: &BTreeMap<String, String>) -> Vec<String> {
    let mut out = vec![];
    let mut w = String::new();
    let mut started = false;
    let mut c = line.chars().peekable();
    let var = |c: &mut core::iter::Peekable<core::str::Chars>, w: &mut String| {
        let mut name = String::new();
        if c.peek() == Some(&'{') {
            c.next();
            for x in c.by_ref() {
                if x == '}' {
                    break;
                }
                name.push(x);
            }
        } else {
            while let Some(&x) = c.peek().filter(|x| x.is_ascii_alphanumeric() || **x == '_') {
                name.push(x);
                c.next();
            }
        }
        w.push_str(vars.get(&name).map_or("", String::as_str));
    };
    while let Some(x) = c.next() {
        match x {
            ' ' | '\t' => {
                if started {
                    out.push(core::mem::take(&mut w));
                }
                started = false;
                continue;
            }
            '#' if !started => break,
            '\\' => w.extend(c.next()),
            '\'' => {
                for x in c.by_ref() {
                    if x == '\'' {
                        break;
                    }
                    w.push(x);
                }
            }
            '"' => {
                while let Some(x) = c.next() {
                    match x {
                        '"' => break,
                        '\\' if matches!(c.peek(), Some('"' | '\\' | '$')) => w.extend(c.next()),
                        '$' => var(&mut c, &mut w),
                        x => w.push(x),
                    }
                }
            }
            '$' => var(&mut c, &mut w),
            x => w.push(x),
        }
        started = true;
    }
    if started {
        out.push(w);
    }
    out
}

/// A path without GRUB's device, `($root)/casper/vmlinuz` as `/casper/vmlinuz`.
fn path(p: &str) -> String {
    match p.strip_prefix('(').and_then(|r| r.split_once(')')) {
        Some((_, rest)) => rest.to_string(),
        None => p.to_string(),
    }
}

/// The entries in order; `vars` are set beforehand (iso_path), `uuid` is what `probe --fs-uuid` finds.
pub fn entries(cfg: &str, vars: &[(&str, &str)], uuid: &str) -> Vec<Entry> {
    let mut vars: BTreeMap<String, String> = vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let mut list = vec![];
    let mut entry: Option<Entry> = None;
    // The menuentry's depth of braces, and how deep they are now.
    let (mut at, mut depth) = (0, 0);
    for line in cfg.lines() {
        let w = words(line.trim(), &vars);
        let Some(cmd) = w.first() else { continue };
        let opens = w.last().is_some_and(|l| l == "{");
        // One on a single line, `menuentry "Shell" { chainloader ... }`, has no Linux.
        if w.len() > 1 && w.last().is_some_and(|l| l == "}") {
            continue;
        }
        match cmd.as_str() {
            "menuentry" if entry.is_none() => {
                let title = w.get(1).filter(|t| *t != "{").cloned().unwrap_or_default();
                entry = Some(Entry { title, ..Default::default() });
                at = depth;
            }
            "}" => {
                depth -= 1;
                if depth == at
                    && let Some(e) = entry.take().filter(|e| !e.kernel.is_empty())
                {
                    list.push(e);
                }
                continue;
            }
            "set" => {
                for a in &w[1..] {
                    if let Some((k, v)) = a.split_once('=') {
                        vars.insert(k.into(), v.into());
                    }
                }
            }
            "probe" if w.iter().any(|a| a == "--fs-uuid") => {
                let set = w.iter().position(|a| a == "--set").and_then(|i| w.get(i + 1)).map(String::as_str);
                let set = set.or(w.iter().find_map(|a| a.strip_prefix("--set=")));
                if let Some(k) = set {
                    vars.insert(k.into(), uuid.into());
                }
            }
            "linux" | "linuxefi" => {
                if let (Some(e), Some(k)) = (&mut entry, w.get(1)) {
                    e.kernel = path(k);
                    e.options = w[2..].join(" ");
                }
            }
            "initrd" | "initrdefi" => {
                if let Some(e) = &mut entry {
                    e.initrd = w[1..].iter().map(|i| path(i)).collect();
                }
            }
            _ => {}
        }
        if opens {
            depth += 1;
        }
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        let v: BTreeMap<String, String> = [("iso_path".into(), "/iso/a b.iso".into())].into();
        assert_eq!(
            words(r#"linux /k a="${iso_path}" b=$iso_path 'c $x' d\ e # no"#, &v),
            ["linux", "/k", "a=/iso/a b.iso", "b=/iso/a b.iso", "c $x", "d e"]
        );
    }

    #[test]
    fn loopback() {
        // Arch's, cut down.
        let arch = r#"search --no-floppy --set=archiso_img_dev --file "${iso_path}"
probe --set archiso_img_dev_uuid --fs-uuid "${archiso_img_dev}"
if [ "${grub_platform}" == "efi" ]; then
    menuentry "UEFI Shell" { chainloader /shellx64.efi }
fi
menuentry "Arch Linux install medium (x86_64, UEFI)" --class arch --id 'archlinux' {
    set gfxpayload=keep
    linux /arch/boot/x86_64/vmlinuz-linux archisobasedir=arch img_dev=UUID=${archiso_img_dev_uuid} img_loop="${iso_path}"
    initrd /arch/boot/x86_64/initramfs-linux.img
}
submenu 'More' {
    menuentry 'Ubuntu' {
        linux ($root)/casper/vmlinuz iso-scan/filename=${iso_path} --- quiet
        initrd ($root)/casper/initrd (loop)/casper/extra
    }
}
"#;
        let e = entries(arch, &[("iso_path", "/isos/arch.iso")], "1234-ABCD");
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].title, "Arch Linux install medium (x86_64, UEFI)");
        assert_eq!(e[0].kernel, "/arch/boot/x86_64/vmlinuz-linux");
        assert_eq!(e[0].options, "archisobasedir=arch img_dev=UUID=1234-ABCD img_loop=/isos/arch.iso");
        assert_eq!(e[0].initrd, ["/arch/boot/x86_64/initramfs-linux.img"]);
        assert_eq!(e[1].options, "iso-scan/filename=/isos/arch.iso --- quiet");
        assert_eq!(e[1].initrd, ["/casper/initrd", "/casper/extra"]);
    }
}
