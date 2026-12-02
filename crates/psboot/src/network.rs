//! Network boot: a wired link up by DHCP, BLS entries from an HTTP server.
//! `<prefix>.url=` (or a DHCP boot file that is an http URL) names a list
//! of entry files, one a line, relative to it; the files the entries name
//! are relative to it too, and are fetched when one boots.
use crate::{Feature, Opts, Platform, log};
use psboot_core::disk::{self, Root};
use psboot_core::icon::Look;
use psboot_net::{self as net, http};
use std::path::Path;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Duration;

const DIR: &str = "/run/psboot-net";

struct State {
    p: Option<&'static dyn Platform>,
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
    Network(Mutex::new(State { p: None, url: None, wait: Duration::ZERO, done: None, started: false, base: None }));

#[cfg_attr(not(feature = "wifi"), allow(dead_code))]
impl Network {
    /// Starts it now (Wi-Fi is connecting), if it has not started.
    pub fn bring_up(&self, p: &'static dyn Platform) {
        let mut s = self.0.lock().unwrap();
        s.p.get_or_insert(p);
        start(&mut s);
    }

    /// Starts it again if it gave up (a Wi-Fi network was just picked), and its roots once up.
    pub fn retry(&self, p: &'static dyn Platform) -> Vec<Root> {
        // The first look may find it gave up before.
        for _ in 0..2 {
            {
                let mut s = self.0.lock().unwrap();
                (s.p, s.wait) = (Some(p), Duration::from_secs(30));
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
    let Some(p) = s.p.filter(|_| !s.started) else { return };
    let (tx, rx) = channel();
    let url = s.url.clone();
    (s.started, s.done) = (true, Some(rx));
    thread::spawn(move || {
        p.load_modules("net");
        let _ = tx.send(entries(url));
    });
}

/// Brings the network up and fetches the list's entries into DIR.
fn entries(url: Option<String>) -> Result<String, String> {
    let (_, lease) = net::up(Duration::from_secs(30)).ok_or("no network")?;
    let url = url.or(lease.bootfile.filter(|b| b.starts_with("http://"))).ok_or("no psboot.url and no boot file")?;
    let list = http::text(&url).map_err(|e| e.to_string())?;
    for f in list.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let f = f.trim_start_matches('/');
        http::file(&http::join(&url, f), &Path::new(DIR).join(f)).map_err(|e| e.to_string())?;
    }
    Ok(url)
}

impl Feature for Network {
    fn name(&self) -> &'static str {
        "net"
    }

    fn early(&self, p: &'static dyn Platform, o: &Opts) {
        let asked = o.url.is_some() || o.root.as_deref() == Some("net");
        let mut s = self.0.lock().unwrap();
        (s.p, s.url) = (Some(p), o.url.clone());
        s.wait = Duration::from_secs(if asked { 30 } else { 3 });
        if asked || p.has_modules("net") {
            start(&mut s);
        }
    }

    fn roots(&self) -> Vec<Root> {
        let (rx, wait) = {
            let mut s = self.0.lock().unwrap();
            // An addon on a disk may have brought the drivers.
            if s.p.is_some_and(|p| p.has_modules("net")) {
                start(&mut s);
            }
            (s.done.take(), s.wait)
        };
        let Some(rx) = rx else { return vec![] };
        match rx.recv_timeout(wait) {
            Ok(Ok(url)) => {
                log!("network: entries from {url}");
                self.0.lock().unwrap().base = Some(url);
                let look = Look::system("network", "Network", 0x2f7d6d);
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
            let f = f.trim_start_matches('/');
            log!("network: {f}");
            http::file(&http::join(&base, f), &Path::new(DIR).join(f)).map_err(|e| format!("{f}: {e}"))?;
        }
        Ok(())
    }

    fn notes(&self) -> Vec<String> {
        let s = net::status();
        (!s.is_empty()).then(|| format!("Network: {s}")).into_iter().collect()
    }
}
