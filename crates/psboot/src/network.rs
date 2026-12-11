//! Network boot: a wired link up by DHCP, then BLS entries listed at psboot.url= (or a DHCP boot file that is a
//! URL), else PXELINUX's configuration by TFTP, its Linux entries made BLS entries.
use crate::{Opts, Picked, Place, Plugin, Root, Submenu, has_modules, load_modules, log, scratch, title, ui};
use psboot_bootcfg::syslinux;
use psboot_core::cpio;
use psboot_core::disk;
use psboot_core::icon::Look;
use psboot_net::{self as net, http, tftp};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Duration;

const DIR: &str = scratch::NET;
/// What an address typed in the menu brought.
const TYPED: &str = scratch::NET_TYPED;
/// What psboot fetches itself; a plugin takes other URLs (https://).
const HTTP: &str = "http://";
const TFTP: &str = "tftp://";
const HTTPS: &str = "https://";
/// The Network menu, for its Other; the plugin files' items for their place `network` are in it too.
const MENU_ID: &str = "network";
const MENU: Place = Place::Menu(MENU_ID);
/// The URLs the Network menu takes.
const SCHEMES: [&str; 3] = [HTTPS, HTTP, TFTP];
/// How long a link and an address, then the roots, are waited for when the network is asked for; and the roots
/// when it is not but a cable is in.
const ASKED: Duration = Duration::from_secs(30);
const CABLE: Duration = Duration::from_secs(3);
/// A list of entries.
const LIST_MAX: usize = 1 << 20;

/// The files a list pins (`sha256 <file> <hex>`), by their paths below it. They come with the list, so they make
/// no entry more trusted: whoever can change its files can change its pins.
type Pins = BTreeMap<PathBuf, [u8; 32]>;

/// Where a list came from, the URL its files are relative to and its pins; or why there is none.
type Fetched = Result<(String, String, Pins), String>;

struct State {
    url: Option<String>,
    /// psboot.url= or psboot.root=net names it, or a Wi-Fi network was picked: the roots wait for it.
    asked: bool,
    /// The entries, once fetched.
    done: Option<Receiver<Fetched>>,
    started: bool,
    base: Option<String>,
    pins: Pins,
    /// The address typed in the menu, whether all of what it boots is fetched (a unified kernel image), its pins.
    typed: Option<(String, bool, Pins)>,
}

/// Where a root's entries came from.
struct Source {
    /// The URL their files are relative to.
    base: String,
    /// The user named it: psboot.url=, or typed in the menu.
    named: bool,
    /// Nothing more to fetch.
    whole: bool,
    pins: Pins,
}

pub struct Network(Mutex<State>);

const NET_STATE: State =
    State { url: None, asked: false, done: None, started: false, base: None, pins: BTreeMap::new(), typed: None };

pub static NET: Network = Network(Mutex::new(NET_STATE));

#[cfg_attr(not(feature = "wifi"), allow(dead_code))]
impl Network {
    /// Starts it now (Wi-Fi is connecting), if it has not started.
    pub fn bring_up(&self) {
        start(&mut self.0.lock().unwrap());
    }

    /// Starts it again if it gave up (a Wi-Fi network was just picked), and the roots it has already: the menu
    /// takes the rest as they come, without waiting.
    pub fn retry(&self) -> Vec<Root> {
        // The first look may find it gave up before.
        for _ in 0..2 {
            {
                let mut s = self.0.lock().unwrap();
                s.asked = true;
                start(&mut s);
            }
            let r = self.fetched(Duration::ZERO);
            if !r.is_empty() || self.0.lock().unwrap().started {
                return r;
            }
        }
        vec![]
    }

    fn source(&self, root: &Path) -> Option<Source> {
        let s = self.0.lock().unwrap();
        if root == Path::new(TYPED) {
            return s.typed.clone().map(|(base, whole, pins)| Source { base, named: true, whole, pins });
        }
        let base = s.base.clone().filter(|_| root == Path::new(DIR))?;
        Some(Source { base, named: s.url.is_some(), whole: false, pins: s.pins.clone() })
    }

    /// Asks for an address and fetches what is there: the root it makes, or what a plugin makes of one that is
    /// no URL of psboot's own.
    fn other(&self) -> Picked {
        let last = self.0.lock().unwrap().typed.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        let note = "https:// or http://: a list of entries, or a unified kernel image; or one a plugin takes";
        log!("Address?");
        let Some(text) = ui::edit(title(), "Address", note, &last) else { return Picked::Nothing };
        let text = text.trim();
        if text.is_empty() {
            return Picked::Nothing;
        }
        if !SCHEMES.iter().any(|s| text.starts_with(s)) {
            #[cfg(feature = "plugins")]
            if let Some(p) = crate::plugins::address(text) {
                return p;
            }
            ui::tell(title(), "Nothing takes this address", &format!("A URL starts with {}", SCHEMES.join(", ")));
            return Picked::Nothing;
        }
        let busy = ui::busy(title(), &format!("Fetching {text}"), "");
        let got = typed(text);
        drop(busy);
        match got {
            Ok((whole, pins)) => {
                log!("network: entries from {text}");
                self.0.lock().unwrap().typed = Some((text.into(), whole, pins));
                let look = Look::system("network", "Network", ui::accent::NETWORK);
                Picked::Roots(disk::dir_root(Path::new(TYPED), origin(text), &look).into_iter().collect())
            }
            Err(e) => {
                log!("network: {e}");
                ui::tell(title(), "Nothing to boot there", &e);
                Picked::Nothing
            }
        }
    }

    /// Its root, when the entries are fetched within `wait`; a later look finds what is still on its way.
    fn fetched(&self, wait: Duration) -> Vec<Root> {
        let Some(rx) = self.0.lock().unwrap().done.take() else { return vec![] };
        match rx.recv_timeout(wait) {
            Ok(Ok((from, base, pins))) => {
                log!("network: entries from {from}");
                let mut s = self.0.lock().unwrap();
                (s.base, s.pins) = (Some(base), pins);
                drop(s);
                let look = Look::system("network", "Network", ui::accent::NETWORK);
                disk::dir_root(Path::new(DIR), "Network", &look)
                    .map(|r| Root { spec: "net".into(), ..r })
                    .into_iter()
                    .collect()
            }
            Ok(Err(e)) => {
                log!("network: {e}");
                self.0.lock().unwrap().started = false;
                vec![]
            }
            Err(_) => {
                self.0.lock().unwrap().done = Some(rx);
                vec![]
            }
        }
    }
}

fn start(s: &mut State) {
    if s.started {
        return;
    }
    let (tx, rx) = channel();
    let url = s.url.clone();
    (s.started, s.done) = (true, Some(rx));
    thread::spawn(move || {
        load_modules("net");
        let _ = tx.send(entries(url));
    });
}

/// A file the server names and where it goes: below `dir`, whatever the name.
fn local<'a>(dir: &Path, f: &'a str) -> Result<(&'a str, PathBuf), String> {
    let f = f.trim_start_matches('/');
    let to = cpio::under(dir, f).ok_or_else(|| format!("{f}: not a path below the list"))?;
    Ok((f, to))
}

/// Where the list at `base` has its file `f`. https vouches for a list and for what it names on https: a file
/// it names elsewhere it must pin.
fn file_url(base: &str, f: &str, pinned: bool) -> Result<String, String> {
    let url = http::join(base, f);
    if base.starts_with(HTTPS) && !url.starts_with(HTTPS) && !pinned {
        return Err(format!("{url}: not https:// as its list is, and the list does not pin it"));
    }
    Ok(url)
}

/// The entry files a list names, into `dir`; the files it pins.
fn listed(url: &str, list: &str, dir: &Path) -> Result<Pins, String> {
    let (files, pins) = parse(list, dir)?;
    for f in files {
        let (f, to) = local(dir, f)?;
        file(&file_url(url, f, pins.contains_key(&below(dir, &to)))?, &to)?;
        pinned(&pins, dir, f, &to)?;
    }
    Ok(pins)
}

/// A list's entry files and pins, for files below `dir`.
fn parse<'a>(list: &'a str, dir: &Path) -> Result<(Vec<&'a str>, Pins), String> {
    let mut pins = Pins::new();
    let mut files = vec![];
    for l in list.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let Some(pin) = l.strip_prefix("sha256 ") else {
            files.push(l);
            continue;
        };
        let bad = || format!("{l}: not sha256 <file> <64 hex digits>");
        let [f, hex] = pin.split_whitespace().collect::<Vec<_>>()[..] else { return Err(bad()) };
        let (_, to) = local(dir, f)?;
        pins.insert(below(dir, &to), sha256_hex(hex).ok_or_else(bad)?);
    }
    Ok((files, pins))
}

fn below(dir: &Path, to: &Path) -> PathBuf {
    to.strip_prefix(dir).unwrap_or(to).into()
}

fn sha256_hex(h: &str) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    if h.len() != 64 || !h.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    for (o, i) in out.iter_mut().zip((0..64).step_by(2)) {
        *o = u8::from_str_radix(&h[i..i + 2], 16).ok()?;
    }
    Some(out)
}

/// Whether the file `f`, fetched to `to` below `dir`, is what `pins` say if they name it; one that is not goes.
fn pinned(pins: &Pins, dir: &Path, f: &str, to: &Path) -> Result<(), String> {
    let Some(want) = pins.get(&below(dir, to)) else { return Ok(()) };
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    let mut r = std::fs::File::open(to).map_err(|e| format!("{f}: {e}"))?;
    let mut b = vec![0u8; 1 << 16];
    loop {
        match std::io::Read::read(&mut r, &mut b).map_err(|e| format!("{f}: {e}"))? {
            0 => break,
            n => h.update(&b[..n]),
        }
    }
    if h.finalize()[..] != want[..] {
        let _ = std::fs::remove_file(to);
        return Err(format!("{f}: not what the list pins (sha256)"));
    }
    Ok(())
}

/// The file name a unified kernel image at `url` gets.
fn uki_name(url: &str) -> String {
    let last = url.split(['?', '#']).next().unwrap_or(url).rsplit('/').next().unwrap_or_default();
    let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    let name: String = last.trim_end_matches(".efi").chars().filter(|c| ok(*c)).collect();
    format!("{}.efi", if name.trim_matches('.').is_empty() { "typed" } else { &name })
}

/// What is at a URL typed in the menu, into TYPED in place of what was there: a unified kernel image is its one
/// entry (true), else it is a list of entries as psboot.url= names one (with its pins).
fn typed(url: &str) -> Result<(bool, Pins), String> {
    let new = Path::new(scratch::NET_TYPING);
    let _ = std::fs::remove_dir_all(new);
    let to = new.join("EFI/Linux").join(uki_name(url));
    file(url, &to)?;
    let whole = psboot_core::uki::info(&to).is_ok();
    let mut pins = Pins::new();
    if !whole {
        let neither = || format!("{url}: neither a unified kernel image nor a list of entries");
        let list = std::fs::read(&to).ok().filter(|t| t.len() <= LIST_MAX).and_then(|t| String::from_utf8(t).ok());
        let _ = std::fs::remove_dir_all(new);
        pins = listed(url, &list.ok_or_else(neither)?, new)?;
        if !crate::bls::Root(new).found() {
            return Err(format!("{url}: no entries in its list"));
        }
    }
    let _ = std::fs::remove_dir_all(TYPED);
    std::fs::rename(new, TYPED).map_err(|e| e.to_string())?;
    Ok((whole, pins))
}

/// Brings the network up and fetches the entries into DIR.
fn entries(url: Option<String>) -> Fetched {
    let (i, lease) = net::up(ASKED).ok_or("no network")?;
    let Some(url) = url.or(lease.bootfile.clone().filter(|b| b.contains("://"))) else { return pxe(&i, &lease) };
    let pins = listed(&url, &text(&url)?, Path::new(DIR))?;
    Ok((url.clone(), url, pins))
}

/// PXELINUX's configuration from the boot server, in the boot file's directory, as PXELINUX looks for it.
fn pxe(i: &str, l: &net::Lease) -> Fetched {
    let (Some(server), Some(boot)) = (&l.next, &l.bootfile) else {
        return Err("no psboot.url and no boot file".into());
    };
    let root = format!("tftp://{server}/");
    let dir = boot.trim_start_matches('/').rsplit_once('/').map_or(String::new(), |(d, _)| format!("{d}/"));
    let mac = net::mac(i).map_err(|e| e.to_string())?;
    let mut found = None;
    for n in syslinux::pxe_names(mac, l.ip.octets()) {
        let url = format!("{root}{dir}pxelinux.cfg/{n}");
        match tftp::text(&url) {
            Ok(t) => {
                found = Some((url, t));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => return Err(format!("{url}: {e}")),
            Err(_) => {}
        }
    }
    let (url, cfg) = found.ok_or_else(|| format!("{root}{dir}pxelinux.cfg/: none for this machine"))?;
    // Relative to the boot file's directory; `/` and `::` start at the server's root.
    let path = |p: &str| match p.strip_prefix("::").or(p.strip_prefix('/')) {
        Some(a) => format!("/{a}"),
        None => format!("/{dir}{p}"),
    };
    let mut n = 0;
    let mut include = |f: &str| tftp::text(&format!("{root}{}", &path(f)[1..])).ok();
    for e in syslinux::entries(&cfg, &mut include) {
        if e.kernel.contains("://") || e.initrd.iter().any(|i| i.contains("://")) {
            log!("network: {}: a URL, not a file on the server", e.label);
            continue;
        }
        let id: String = e.label.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '-' }).collect();
        let mut options = e.append.clone();
        if e.bootif {
            let m: Vec<String> = mac.iter().map(|b| format!("{b:02x}")).collect();
            options = format!("{options} BOOTIF=01-{}", m.join("-")).trim().to_string();
        }
        let mut conf = format!("title {}\nsort-key pxe-{n:03}\nlinux {}\n", e.title, path(&e.kernel));
        conf.extend(e.initrd.iter().map(|i| format!("initrd {}\n", path(i))));
        conf.push_str(&format!("options {options}\n"));
        let (_, to) = local(Path::new(DIR), &format!("loader/entries/pxe-{id}.conf"))?;
        std::fs::create_dir_all(to.parent().unwrap_or(Path::new(DIR))).map_err(|e| e.to_string())?;
        std::fs::write(&to, conf).map_err(|e| e.to_string())?;
        n += 1;
    }
    if n == 0 {
        return Err(format!("{url}: no Linux entries"));
    }
    Ok((url, root, Pins::new()))
}

/// `url` into the file `to`, in memory: by HTTP, else by a plugin.
fn file(url: &str, to: &Path) -> Result<u64, String> {
    download(url, to, u64::MAX, &[])
}

/// `url` into the file `to`, in memory, the network up for it first: an entry's uki-url.
pub fn fetch(url: &str, to: &Path) -> Result<u64, String> {
    if net::lease().is_none() {
        // What the menu started, else a link now.
        let _ = NET.fetched(ASKED);
        if net::lease().is_none() {
            load_modules("net");
            net::up(ASKED).ok_or("no network")?;
        }
    }
    file(url, to)
}

/// `url` into the file `to`, in memory, `max` bytes at most, asked with `headers`: by HTTP or TFTP, else by a
/// plugin.
pub fn download(url: &str, to: &Path, max: u64, headers: &[String]) -> Result<u64, String> {
    get(url, to, max, headers).map_err(|e| format!("{url}: {e}"))
}

/// [`download`], a server's refusal an [`http::Status`] in the error.
pub fn get(url: &str, to: &Path, max: u64, headers: &[String]) -> std::io::Result<u64> {
    let max = max.min(psboot_core::room());
    if url.starts_with(HTTP) {
        return http::file(url, to, max, headers);
    }
    if url.starts_with(TFTP) {
        return tftp::file(url, to, max);
    }
    if let Some(d) = to.parent() {
        std::fs::create_dir_all(d)?;
    }
    #[cfg(feature = "plugins")]
    if let Some(r) = crate::plugins::get(url, to, max, headers) {
        return r;
    }
    Err(std::io::Error::other("no plugin takes it"))
}

/// A list of entries.
fn text(url: &str) -> Result<String, String> {
    if url.starts_with(HTTP) {
        return http::text(url).map_err(|e| format!("{url}: {e}"));
    }
    if url.starts_with(TFTP) {
        return tftp::text(url).map_err(|e| format!("{url}: {e}"));
    }
    let to = Path::new(scratch::NET_LIST);
    file(url, to)?;
    let t = std::fs::read(to).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(to);
    if t.len() > LIST_MAX {
        return Err(format!("{url}: too big"));
    }
    String::from_utf8(t).map_err(|_| format!("{url}: not text"))
}

/// A URL's scheme and server.
fn origin(url: &str) -> &str {
    let host = url.find("://").map_or(0, |i| i + 3);
    &url[..url[host..].find('/').map_or(url.len(), |i| host + i)]
}

/// Why an entry whose files come from `base` is not to be trusted. One is when the user named its server
/// (`named`: psboot.url=) and https vouches for that server, or when Secure Boot checks all of it: a unified
/// kernel image (`uki`), locked down (`locked`).
fn doubt(base: &str, named: bool, uki: bool, locked: bool) -> Option<String> {
    let https = base.starts_with(HTTPS);
    if (uki && locked) || (named && https) {
        return None;
    }
    let from = origin(base);
    let mut why = match https {
        true => {
            format!("{from} is a server this network named, not psboot.url=:\nanyone on it can have named another.")
        }
        false => format!("Nothing checks what comes from {from}:\nanyone on this network can have put it there."),
    };
    if locked {
        why += "\nSecure Boot checks its kernel, not its initrd or arguments.";
    }
    Some(why)
}

/// [`doubt`] of an entry: `source` is where its root's files come from and whether the user named that (none: a
/// disk), `url` its uki-url. A uki-url is where what boots comes from, named by an entry that is the user's own
/// when its source is one to trust.
fn entry_doubt(source: Option<(String, bool)>, url: Option<&str>, uki: bool, locked: bool) -> Option<String> {
    match (source, url) {
        (source, Some(url)) => {
            let named = source.is_none_or(|(base, named)| doubt(&base, named, false, false).is_none());
            doubt(url, named, true, locked)
        }
        (Some((base, named)), None) => doubt(&base, named, uki, locked),
        (None, None) => None,
    }
}

/// A host boots the entry itself (psboot.handoff=, a browser's page): the network is its own.
fn host_boots() -> bool {
    #[cfg(feature = "handoff")]
    return crate::handoff::port().is_some();
    #[cfg(not(feature = "handoff"))]
    false
}

impl Plugin for Network {
    fn name(&self) -> &'static str {
        "net"
    }

    fn options(&self) -> &'static [&'static str] {
        &["url"]
    }

    fn early(&self, o: &Opts) {
        let url = crate::signed_option("url");
        let asked = url.is_some() || o.root.as_deref() == Some("net");
        let mut s = self.0.lock().unwrap();
        (s.url, s.asked) = (url, asked);
        if asked || has_modules("net") {
            start(&mut s);
        }
    }

    /// psboot.root=net boots an entry from the network without waiting for disks.
    fn find_root(&self, o: &Opts) -> Option<PathBuf> {
        (o.root.as_deref() == Some("net")).then(|| DIR.into())
    }

    /// The menu waits for them only when the network is asked for, and a moment when a cable is in.
    fn roots(&self) -> Vec<Root> {
        let asked = {
            let mut s = self.0.lock().unwrap();
            // A plugin on a disk may have brought the drivers.
            if has_modules("net") {
                start(&mut s);
            }
            s.asked
        };
        let wait = match asked {
            true => ASKED,
            false if net::wired().is_some() => CABLE,
            false => Duration::ZERO,
        };
        self.fetched(wait)
    }

    /// What was still on its way then.
    fn late(&self) -> Vec<Root> {
        self.fetched(Duration::ZERO)
    }

    /// The Network menu, last in Advanced: with an address, or entries from before there was one.
    fn submenu(&self) -> Option<Submenu> {
        let from = {
            let s = self.0.lock().unwrap();
            s.base.clone().or(s.typed.clone().map(|t| t.0))
        };
        let root = match (net::lease(), from) {
            (Some((_, l)), _) => l.ip.to_string(),
            (None, Some(from)) => origin(&from).into(),
            (None, None) => return None,
        };
        let look = Look::system("network", "Network", ui::accent::NETWORK);
        Some(Submenu { id: MENU_ID, item: ui::Item { title: "Network".into(), root, look, ..Default::default() } })
    }

    fn behind(&self, root: &Root) -> bool {
        [DIR, TYPED].iter().any(|d| root.dev == Path::new(d))
    }

    fn untrusted(&self, root: &Root, n: usize) -> Option<String> {
        let url = root.entries.get(n).and_then(|e| e.uki_url.as_deref());
        let behind = self.behind(root);
        if host_boots() || (!behind && url.is_none()) {
            return None;
        }
        let uki = behind && crate::bls::Root(&root.dev).entries().get(n).is_some_and(|(_, e)| e.linux.is_empty());
        let source = || self.source(&root.dev).map_or(("the network".into(), false), |s| (s.base, s.named));
        entry_doubt(behind.then(source), url, uki, crate::policy().locked)
    }

    fn fetch(&self, root: &Path, files: &[String]) -> Result<(), String> {
        let Some(from) = self.source(root).filter(|s| !s.whole) else { return Ok(()) };
        for f in files {
            let (f, to) = local(root, f)?;
            log!("network: {f}");
            file(&file_url(&from.base, f, from.pins.contains_key(&below(root, &to)))?, &to)?;
            pinned(&from.pins, root, f, &to)?;
        }
        Ok(())
    }

    /// Its icon: with a cable in, or when there is no Wi-Fi to show instead;
    /// also when it was started without drivers of its own (built in, as in a browser).
    fn items(&self, place: Place) -> Vec<ui::Item> {
        if place == MENU {
            let look = Look::system("network", "Other", ui::accent::NETWORK);
            return vec![ui::Item {
                title: "Other…".into(),
                root: "Type an address".into(),
                look,
                ..Default::default()
            }];
        }
        {
            let s = self.0.lock().unwrap();
            if place != Place::Corner || !(s.started || s.base.is_some() || has_modules("net")) {
                return vec![];
            }
        }
        let wired = net::wired();
        #[cfg(feature = "wifi")]
        if wired.is_none() && crate::wifi::WIFI.running() {
            return vec![];
        }
        let ip = net::lease().filter(|(i, _)| Some(i) == wired.as_ref()).map(|(_, l)| l.ip.to_string());
        let root = match (&wired, ip) {
            (Some(_), Some(ip)) => ip,
            (Some(i), None) => format!("{i}: no address yet"),
            (None, _) => "No cable".into(),
        };
        let look = Look::system("wired", "Wired network", ui::accent::NETWORK);
        vec![ui::Item {
            title: "Wired network".into(),
            root,
            look,
            tool: true,
            off: wired.is_none(),
            ..Default::default()
        }]
    }

    fn picked(&self, place: Place, _n: usize) -> Picked {
        if place == MENU {
            return self.other();
        }
        let s = net::status();
        ui::tell(title(), "Wired network", if s.is_empty() { "No cable" } else { &s });
        Picked::Nothing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_stay_below() {
        let local = |f| local(Path::new(DIR), f);
        assert_eq!(local("/loader/entries/a.conf").unwrap().1, Path::new(DIR).join("loader/entries/a.conf"));
        assert!(local("../../usr/lib/psboot/plugins/x.so").is_err());
        assert!(local("a/../../x").is_err());
    }

    #[test]
    fn trust() {
        assert_eq!(origin("http://10.0.2.2:8088/a/entries.txt"), "http://10.0.2.2:8088");
        assert_eq!(origin("tftp://10.0.2.2/"), "tftp://10.0.2.2");
        assert_eq!(origin("https://boot.example"), "https://boot.example");
        // The user's own https server; a signed unified kernel image under Secure Boot, wherever it is from.
        assert_eq!(doubt("https://boot.example/list", true, false, true), None);
        assert_eq!(doubt("tftp://10.0.2.2/", false, true, true), None);
        // A server DHCP named, http and TFTP, and a unified kernel image nothing checks.
        assert!(doubt("https://boot.example/list", false, false, false).unwrap().contains("https://boot.example is"));
        assert!(doubt("http://10.0.2.2:8088/list", true, false, false).unwrap().contains("from http://10.0.2.2:8088:"));
        assert!(doubt("tftp://10.0.2.2/", false, true, false).is_some());
        assert!(doubt("tftp://10.0.2.2/", false, false, true).unwrap().ends_with("not its initrd or arguments."));
        // A uki-url decides for its entry: a disk's or a trusted list's names it as psboot.url= names a list.
        let list = |base: &str, named| Some((base.to_string(), named));
        assert_eq!(entry_doubt(None, None, false, false), None);
        assert_eq!(entry_doubt(None, Some("https://boot.example/a.efi"), true, false), None);
        let http = entry_doubt(None, Some("http://10.0.2.2/a.efi"), true, false);
        assert!(http.unwrap().contains("from http://10.0.2.2:"));
        assert_eq!(entry_doubt(None, Some("http://10.0.2.2/a.efi"), true, true), None);
        let https = list("https://boot.example/list", true);
        assert!(entry_doubt(https.clone(), Some("tftp://10.0.2.2/a.efi"), true, false).is_some());
        assert_eq!(entry_doubt(https, Some("https://other.example/a.efi"), true, false), None);
        let dhcp = entry_doubt(list("tftp://10.0.2.2/", false), Some("https://boot.example/a.efi"), true, false);
        assert!(dhcp.unwrap().contains("https://boot.example is"));
        // An https list's files are on https, or pinned.
        let base = "https://boot.example/p/list";
        assert_eq!(file_url(base, "e/a.conf", false).unwrap(), "https://boot.example/p/e/a.conf");
        assert_eq!(file_url(base, "https://other.example/k", false).unwrap(), "https://other.example/k");
        assert!(file_url(base, "http://boot.example/k", false).unwrap_err().contains("does not pin it"));
        assert!(file_url(base, "tftp://10.0.2.2/k", false).is_err());
        assert_eq!(file_url(base, "http://boot.example/k", true).unwrap(), "http://boot.example/k");
        assert_eq!(file_url("http://10.0.2.2/list", "tftp://10.0.2.2/k", false).unwrap(), "tftp://10.0.2.2/k");
        let state = State { started: true, ..NET_STATE };
        let n = Network(Mutex::new(state));
        let root = |dev: &str| Root { dev: dev.into(), spec: String::new(), name: String::new(), entries: vec![] };
        assert!(!n.behind(&root("/dev/vda1")) && n.untrusted(&root("/dev/vda1"), 0).is_none());
        n.0.lock().unwrap().base = Some("tftp://10.0.2.2/".into());
        assert!(n.behind(&root(DIR)) && n.untrusted(&root(DIR), 0).is_some());
        // An address typed in the menu is named as psboot.url= names one; one fetched whole has no more to fetch.
        n.0.lock().unwrap().typed = Some(("https://boot.example/a.efi".into(), true, Pins::new()));
        assert!(n.behind(&root(TYPED)) && n.untrusted(&root(TYPED), 0).is_none());
        assert_eq!(n.fetch(Path::new(TYPED), &["../a".into()]), Ok(()));
        assert!(n.fetch(Path::new(DIR), &["../a".into()]).is_err());
        n.0.lock().unwrap().typed = Some(("http://10.0.2.2/list".into(), false, Pins::new()));
        assert!(n.untrusted(&root(TYPED), 0).unwrap().contains("from http://10.0.2.2:"));
        assert_eq!(n.items(MENU).len(), 1);
        assert_eq!(uki_name("https://boot.example/a/fedora 43.efi?x=1"), "fedora43.efi");
        assert_eq!(uki_name("https://boot.example/"), "typed.efi");
        assert_eq!(uki_name("https://boot.example/.."), "typed.efi");
    }

    #[test]
    fn pins() {
        let dir = std::env::temp_dir().join(format!("psboot-pins-{}", std::process::id()));
        let sum = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"; // hello
        let list = format!("loader/entries/a.conf\n# sha256 x y\nsha256 /images/vmlinuz {sum}\n");
        let (files, pins) = parse(&list, &dir).unwrap();
        assert_eq!(files, ["loader/entries/a.conf"]);
        assert_eq!(pins.keys().collect::<Vec<_>>(), [Path::new("images/vmlinuz")]);
        for bad in [
            "sha256 a",
            "sha256 a 2cf2",
            &format!("sha256 a +{}", &sum[1..]),
            &format!("sha256 ../a {sum}"),
            &format!("sha256 a {sum} b"),
        ] {
            assert!(parse(bad, &dir).is_err(), "{bad}");
        }
        let to = dir.join("images/vmlinuz");
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::write(&to, "hello").unwrap();
        assert_eq!(pinned(&pins, &dir, "/images/vmlinuz", &to), Ok(()));
        assert_eq!(pinned(&pins, &dir, "other", &dir.join("other")), Ok(()), "not pinned");
        std::fs::write(&to, "hullo").unwrap();
        assert!(pinned(&pins, &dir, "/images/vmlinuz", &to).unwrap_err().contains("not what the list pins"));
        assert!(!to.exists(), "a file that is not what the list pins goes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn late_answer() {
        let (tx, rx) = channel();
        let state = State { done: Some(rx), started: true, ..NET_STATE };
        let n = Network(Mutex::new(state));
        assert!(n.late().is_empty());
        assert!(n.0.lock().unwrap().done.is_some(), "still on its way");
        tx.send(Err("no network".into())).unwrap();
        assert!(n.late().is_empty());
        let s = n.0.lock().unwrap();
        assert!(!s.started && s.done.is_none(), "it gave up");
    }
}
