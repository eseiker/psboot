//! How one logs in to the image, picked before it is pulled, and SELinux's mode, after; the live /init reads the
//! login from /login.
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use psboot_plugin::{self as host, Item};
use psboot_selinux::Policy;
use sha2::{Digest, Sha512};

/// /login's text ("" when the image is left as it is); None for Esc.
pub fn ask() -> Option<String> {
    let item = |id: &str, title: &str, sub: &str| Item {
        id: id.into(),
        title: title.into(),
        sub: sub.into(),
        icon: "user".into(),
        off: false,
    };
    let items = vec![
        item("image", "As the image has it", "Its own first boot setup, if it has one"),
        item("user", "Create a user", "With a password, an administrator (wheel or sudo)"),
        item("root", "Set root's password", "Root logs in with it"),
        item("autologin", "Root logs in on the consoles", "Without a password"),
    ];
    loop {
        let r = match host::choose("Log in", items.clone(), 0)? {
            1 => user(),
            2 => password("root").map(|h| format!("root {h}\n")),
            3 => Some("autologin\n".into()),
            _ => Some(String::new()),
        };
        if r.is_some() {
            return r;
        }
    }
}

/// SELinux's modes, by their index in the menu, with their kernel argument.
const MODES: [(&str, &str); 2] = [("permissive", "enforcing=0"), ("enforcing", "enforcing=1")];

/// The mode the image boots in without an `enforcing=`: its config's, or permissive when the live /init loads no
/// policy (none enforces nothing); None for a mode SELinux does not know.
fn own(mode: Option<&str>) -> Option<usize> {
    match mode {
        Some(m) if m != "disabled" => MODES.iter().position(|(name, _)| *name == m),
        _ => Some(0),
    }
}

/// The kernel argument for the mode picked: none when it is the image's own.
fn argument(own: Option<usize>, picked: usize) -> &'static str {
    if own == Some(picked) { "" } else { MODES[picked].1 }
}

/// SELinux's mode for the image, as its kernel argument ("" for the image's own); None for Esc. Enforcing needs the
/// image's policy: its files were labelled from it, and the live /init loads it before it writes to them.
pub fn selinux(policy: &Result<Option<Policy>, String>) -> Option<&'static str> {
    let why = match policy {
        Ok(Some(p)) if p.mode == "disabled" => Some("Not available: the image has SELinux disabled".into()),
        Ok(Some(_)) => None,
        Ok(None) => Some("Not available: the image has no /etc/selinux/config".into()),
        Err(e) => Some(format!("Not available: {e}")),
    };
    let own = own(policy.as_ref().ok().and_then(|p| p.as_ref()).map(|p| p.mode.as_str()));
    let sub = |n: usize, what: &str| match argument(own, n) {
        "" => format!("{what}, as the image has it"),
        arg => format!("{what} ({arg})"),
    };
    let item = |n: usize, title: &str, sub: String, off: bool| Item {
        id: MODES[n].0.into(),
        title: title.into(),
        sub,
        icon: "locked".into(),
        off,
    };
    let items = vec![
        item(0, "Permissive", sub(0, "Denials are logged, not enforced"), false),
        item(1, "Enforcing", why.clone().unwrap_or_else(|| sub(1, "Denials are refused")), why.is_some()),
    ];
    loop {
        match (host::choose("SELinux", items.clone(), own.unwrap_or(0))?, &why) {
            (0, _) => return Some(argument(own, 0)),
            (_, None) => return Some(argument(own, 1)),
            (_, Some(w)) => host::tell("Enforcing is not available", w),
        }
    }
}

fn user() -> Option<String> {
    let mut name = String::new();
    loop {
        name = host::ask("User name", "Lower-case letters, digits, - and _", &name)?;
        if valid(&name) {
            break;
        }
        host::tell(&format!("{name}: not a user name"), "Lower-case letters, digits, - and _, a letter first");
    }
    Some(format!("user {name} {}\n", password(&name)?))
}

fn valid(n: &str) -> bool {
    n.len() <= 32
        && n.bytes().next().is_some_and(|c| c.is_ascii_lowercase() || c == b'_')
        && n.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_')
        && n != "root"
}

/// A password typed twice, hashed.
fn password(who: &str) -> Option<String> {
    loop {
        let p = host::secret(&format!("Password for {who}"), "")?;
        if p.is_empty() {
            continue;
        }
        if host::secret(&format!("Password for {who}, again"), "")? != p {
            host::tell("The passwords differ", "Type it again");
            continue;
        }
        let Some(salt) = salt() else {
            host::tell("Cannot hash the password", "The kernel gave no random numbers for its salt");
            return None;
        };
        return Some(sha512_crypt(p.as_bytes(), &salt));
    }
}

const B64: &[u8] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// 16 random characters; None rather than a salt anyone could guess.
fn salt() -> Option<Vec<u8>> {
    let mut r = [0u8; 16];
    let got = rustix::rand::getrandom(&mut r, rustix::rand::GetRandomFlags::empty()).ok()?;
    (got == r.len()).then(|| r.iter().map(|b| B64[(b & 63) as usize]).collect())
}

/// glibc's SHA-512 crypt ($6$), 5000 rounds.
fn sha512_crypt(pw: &[u8], salt: &[u8]) -> String {
    let salt = &salt[..salt.len().min(16)];
    let db = Sha512::new().chain_update(pw).chain_update(salt).chain_update(pw).finalize();
    let mut a = Sha512::new().chain_update(pw).chain_update(salt);
    let mut n = pw.len();
    while n > 64 {
        a.update(db);
        n -= 64;
    }
    a.update(&db[..n]);
    let mut n = pw.len();
    while n > 0 {
        if n & 1 != 0 {
            a.update(db)
        } else {
            a.update(pw)
        }
        n >>= 1;
    }
    let mut da = a.finalize();
    let repeat = |d: &[u8], len: usize| -> Vec<u8> { d.iter().copied().cycle().take(len).collect() };
    let mut dp = Sha512::new();
    for _ in 0..pw.len() {
        dp.update(pw);
    }
    let p = repeat(&dp.finalize(), pw.len());
    let mut ds = Sha512::new();
    for _ in 0..16 + da[0] as usize {
        ds.update(salt);
    }
    let s = repeat(&ds.finalize(), salt.len());
    for i in 0..5000 {
        let mut c = Sha512::new();
        if i & 1 != 0 {
            c.update(&p)
        } else {
            c.update(da)
        }
        if i % 3 != 0 {
            c.update(&s);
        }
        if i % 7 != 0 {
            c.update(&p);
        }
        if i & 1 != 0 {
            c.update(da)
        } else {
            c.update(&p)
        }
        da = c.finalize();
    }
    let mut out = format!("$6${}$", String::from_utf8_lossy(salt));
    let mut put = |w: u32, n: usize| {
        let mut w = w;
        for _ in 0..n {
            out.push(B64[(w & 63) as usize] as char);
            w >>= 6;
        }
    };
    let (mut x, mut y, mut z) = (0usize, 21usize, 42usize);
    for _ in 0..21 {
        put(((da[x] as u32) << 16) | ((da[y] as u32) << 8) | da[z] as u32, 4);
        (x, y, z) = ((y + 1) % 63, (z + 1) % 63, (x + 1) % 63);
    }
    put(da[63] as u32, 2);
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn crypt() {
        // As openssl passwd -6 -salt saltstring 'Hello world!' gives it.
        let h = super::sha512_crypt(b"Hello world!", b"saltstring");
        assert_eq!(
            h,
            "$6$saltstring$svn8UoSVapNtMuq1ukKS4tPQd8iKwSMHWjl/O817G3uBnIFNjnQJuesI68u4OTLiBFdcbYEdFCoEOfaS35inz1"
        );
        let long = [b'x'; 100];
        let mut o = std::process::Command::new("openssl");
        o.args(["passwd", "-6", "-salt", "abcdefgh"]).arg("x".repeat(100));
        let o = String::from_utf8(o.output().unwrap().stdout).unwrap();
        assert_eq!(super::sha512_crypt(&long, b"abcdefgh"), o.trim());
        assert!(super::valid("me") && !super::valid("Me") && !super::valid("1a") && !super::valid("root"));
    }

    #[test]
    fn selinux_mode() {
        use super::{argument, own};
        // (the image's mode, preselected, argument when kept, argument when the other is picked)
        for (mode, at, kept, other) in [
            (Some("enforcing"), Some(1), "", "enforcing=0"),
            (Some("permissive"), Some(0), "", "enforcing=1"),
            (Some("disabled"), Some(0), "", "enforcing=1"),
            (None, Some(0), "", "enforcing=1"),
        ] {
            let o = own(mode);
            assert_eq!(o, at, "{mode:?}");
            let picked = o.unwrap();
            assert_eq!((argument(o, picked), argument(o, 1 - picked)), (kept, other), "{mode:?}");
        }
        assert_eq!(own(Some("")), None);
        assert_eq!((argument(None, 0), argument(None, 1)), ("enforcing=0", "enforcing=1"));
    }
}
