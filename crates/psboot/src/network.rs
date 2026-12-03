//! Network boot: a wired link up by DHCP, BLS entries from an HTTP server.
//! `psboot.url=` (or a DHCP boot file that is a URL) names a list
//! of entry files, one a line, relative to it; the files the entries name
//! are relative to it too, and are fetched when one boots. A plugin takes
//! URLs other than http:// (https://).
use crate::{Opts, Picked, Place, Plugin, Root, has_modules, load_modules, log, title, ui};
use psboot_core::cpio;
use psboot_core::disk;
use psboot_core::icon::Look;
use psboot_net::{self as net, http};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Duration;

const DIR: &str = "/run/psboot-net";
const COLOR: u32 = 0x2f7d6d;

struct State {
    url: Option<String>,
    /// How long the roots wait for it: longer when it is asked for.
    wait: Duration,
    /// The list's URL once the entries are fetched, or why not.
    done: Option<Receiver<Result<String, String>>>,
    started: bool,
    base: Option<String>,
}

pub struct Network(Mutex<State>);

pub static NET: Network =
    Network(Mutex::new(State { url: None, wait: Duration::ZERO, done: None, started: false, base: None }));

#[cfg_attr(not(feature = "wifi"), allow(dead_code))]
impl Network {
    /// Starts it now (Wi-Fi is connecting), if it has not started.
    pub fn bring_up(&self) {
        start(&mut self.0.lock().unwrap());
    }

    /// Starts it again if it gave up (a Wi-Fi network was just picked), and its roots once up.
    pub fn retry(&self) -> Vec<Root> {
        // The first look may find it gave up before.
        for _ in 0..2 {
            {
                let mut s = self.0.lock().unwrap();
                s.wait = Duration::from_secs(30);
                start(&mut s);
            }
            let r = self.roots();
            if !r.is_empty() || self.0.lock().unwrap().started {
                return r;
            }
        }
        vec![]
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

/// A file the server names and where it goes: below DIR, whatever the name.
fn local(f: &str) -> Result<(&str, PathBuf), String> {
    let f = f.trim_start_matches('/');
    let to = cpio::under(Path::new(DIR), f).ok_or_else(|| format!("{f}: not a path below the list"))?;
    Ok((f, to))
}

/// Brings the network up and fetches the list's entries into DIR.
fn entries(url: Option<String>) -> Result<String, String> {
    let (_, lease) = net::up(Duration::from_secs(30)).ok_or("no network")?;
    let url = url.or(lease.bootfile.filter(|b| b.contains("://"))).ok_or("no psboot.url and no boot file")?;
    let list = text(&url)?;
    for f in list.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (f, to) = local(f)?;
        file(&http::join(&url, f), &to)?;
    }
    Ok(url)
}

/// `url` into the file `to`, in memory: by HTTP, else by a plugin.
fn file(url: &str, to: &Path) -> Result<u64, String> {
    if url.starts_with("http://") {
        return http::file(url, to).map_err(|e| format!("{url}: {e}"));
    }
    if let Some(d) = to.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    #[cfg(feature = "plugins")]
    if let Some(r) = crate::plugins::get(url, to, http::room()) {
        return r.map_err(|e| format!("{url}: {e}"));
    }
    Err(format!("{url}: no plugin takes it"))
}

/// A list of entries: 1 MiB at most.
fn text(url: &str) -> Result<String, String> {
    if url.starts_with("http://") {
        return http::text(url).map_err(|e| format!("{url}: {e}"));
    }
    let to = Path::new("/run/psboot-list");
    file(url, to)?;
    let t = std::fs::read(to).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(to);
    if t.len() > 1 << 20 {
        return Err(format!("{url}: too big"));
    }
    String::from_utf8(t).map_err(|_| format!("{url}: not text"))
}

impl Plugin for Network {
    fn name(&self) -> &'static str {
        "net"
    }

    fn early(&self, o: &Opts) {
        let url = psboot_core::option("url");
        let asked = url.is_some() || o.root.as_deref() == Some("net");
        let mut s = self.0.lock().unwrap();
        s.url = url;
        s.wait = Duration::from_secs(if asked { 30 } else { 3 });
        if asked || has_modules("net") {
            start(&mut s);
        }
    }

    /// psboot.root=net boots an entry from the network without waiting for disks.
    fn find_root(&self, o: &Opts) -> Option<PathBuf> {
        (o.root.as_deref() == Some("net")).then(|| DIR.into())
    }

    fn roots(&self) -> Vec<Root> {
        let (rx, wait) = {
            let mut s = self.0.lock().unwrap();
            // A plugin on a disk may have brought the drivers.
            if has_modules("net") {
                start(&mut s);
            }
            (s.done.take(), s.wait)
        };
        let Some(rx) = rx else { return vec![] };
        match rx.recv_timeout(wait) {
            Ok(Ok(url)) => {
                log!("network: entries from {url}");
                self.0.lock().unwrap().base = Some(url);
                let look = Look::system("network", "Network", COLOR);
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
            // Still trying: a later look.
            Err(_) => {
                self.0.lock().unwrap().done = Some(rx);
                vec![]
            }
        }
    }

    fn fetch(&self, root: &Path, files: &[String]) -> Result<(), String> {
        let Some(base) = self.0.lock().unwrap().base.clone().filter(|_| root == Path::new(DIR)) else { return Ok(()) };
        for f in files {
            let (f, to) = local(f)?;
            log!("network: {f}");
            file(&http::join(&base, f), &to)?;
        }
        Ok(())
    }

    /// Its icon: with a cable in, or when there is no Wi-Fi to show instead;
    /// also when it was started without drivers of its own (built in, as in a browser).
    fn items(&self, place: Place) -> Vec<ui::Item> {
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
        let look = Look::system("wired", "Wired network", COLOR);
        vec![ui::Item {
            title: "Wired network".into(),
            root,
            look,
            tool: true,
            off: wired.is_none(),
            ..Default::default()
        }]
    }

    fn picked(&self, _place: Place, _n: usize) -> Picked {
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
        assert_eq!(local("/loader/entries/a.conf").unwrap().1, Path::new(DIR).join("loader/entries/a.conf"));
        assert!(local("../../usr/lib/psboot/plugins/x.so").is_err());
        assert!(local("a/../../x").is_err());
    }
}
