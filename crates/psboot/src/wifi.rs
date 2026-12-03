//! Wi-Fi for network boot: wpa_supplicant (from the wifi plugin) on each
//! wireless interface, with the networks a payload handed over in memory or
//! the connection.json in psboot's own directory holds, or one picked in the menu, which
//! is not kept. DHCP and the rest are the network's.
use crate::connection::texts;
use crate::{Picked, Place, Plugin, Root, has_modules, log, network, title, ui};
use psboot_json::Json;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

const SUPPLICANT: &str = "/usr/sbin/wpa_supplicant";
const CONF: &str = "/run/psboot-wifi.conf";
const CTRL: &str = "/run/wpa_supplicant";
const COLOR: u32 = 0x2463b5;

/// A network: its SSID, and a passphrase or a 64-digit hex key (none: open).
#[derive(Debug, PartialEq, Clone)]
pub struct Known {
    ssid: Vec<u8>,
    psk: Option<String>,
}

/// wpa_supplicant on an interface.
struct Run {
    link: String,
    child: Child,
    /// Its control socket once it has made one, kept for what the menu asks each second.
    ctrl: Option<Ctrl>,
    /// Its last STATUS and LIST_NETWORKS.
    status: String,
    networks: String,
}

impl Run {
    /// The network it is connected to: as it says now, or as it last said when it is slow to.
    fn on(&mut self) -> Option<Vec<u8>> {
        if let Some(c) = &self.ctrl {
            c.refresh("STATUS", &mut self.status);
        }
        connected(&self.status)
    }

    /// Whether it has networks to try.
    fn trying(&mut self) -> bool {
        if let Some(c) = &self.ctrl {
            c.refresh("LIST_NETWORKS", &mut self.networks);
        }
        self.networks.lines().count() > 1
    }
}

pub struct Wifi {
    running: Mutex<Vec<Run>>,
    /// Its thread is looking for the interfaces.
    starting: AtomicBool,
}

pub static WIFI: Wifi = Wifi { running: Mutex::new(vec![]), starting: AtomicBool::new(false) };

/// The networks in a connection.json: `{"networks": [{"ssid": .., "psk": ..}]}` (no psk: open).
fn known(text: &str) -> Vec<Known> {
    let Some(j) = Json::parse(text) else { return vec![] };
    let net = |n: &Json| Some(Known { ssid: n.str("ssid")?.as_bytes().to_vec(), psk: n.str("psk").map(String::from) });
    j.list("networks").iter().filter_map(net).collect()
}

/// wpa_supplicant's configuration for them: SAE (WPA3) where a passphrase allows, else WPA2; hidden ones too.
fn conf(known: &[Known]) -> String {
    let mut s = format!("ctrl_interface={CTRL}\n");
    for k in known {
        let ssid = hex(&k.ssid);
        let key = match &k.psk {
            None => "key_mgmt=NONE".to_string(),
            Some(p) if p.len() == 64 && p.bytes().all(|b| b.is_ascii_hexdigit()) => {
                format!("psk={p}\n\tkey_mgmt=WPA-PSK WPA-PSK-SHA256")
            }
            Some(p) if (8..=63).contains(&p.len()) && !p.contains('\n') => {
                format!("psk=\"{p}\"\n\tkey_mgmt=WPA-PSK WPA-PSK-SHA256 SAE\n\tieee80211w=1")
            }
            Some(_) => continue,
        };
        s += &format!("network={{\n\tssid={ssid}\n\tscan_ssid=1\n\t{key}\n}}\n");
    }
    s
}

/// Wireless interfaces nothing else has an address on.
fn wireless() -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir("/sys/class/net")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("wireless").exists())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|i| !psboot_net::addressed(i))
        .collect();
    v.sort();
    v
}

/// wpa_supplicant's control socket for an interface.
struct Ctrl(UnixDatagram, PathBuf);

impl Ctrl {
    fn open(i: &str) -> io::Result<Ctrl> {
        static N: AtomicU32 = AtomicU32::new(0);
        let me = PathBuf::from(format!("/run/psboot-wpa-{}", N.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_file(&me);
        let c = Ctrl(UnixDatagram::bind(&me)?, me);
        c.0.connect(Path::new(CTRL).join(i))?;
        Ok(c)
    }

    /// A command's reply, of `max` bytes at most, within `wait`; a late reply to the command before is dropped.
    fn reply(&self, cmd: &str, max: usize, wait: Duration) -> io::Result<String> {
        let mut b = vec![0; max];
        self.drain();
        self.0.set_write_timeout(Some(wait))?;
        self.0.set_read_timeout(Some(wait))?;
        let n = self.0.send(cmd.as_bytes()).and_then(|_| self.0.recv(&mut b))?;
        Ok(String::from_utf8_lossy(&b[..n]).into_owned())
    }

    /// A command's reply; empty when there is none.
    fn ask(&self, cmd: &str) -> String {
        self.reply(cmd, 65536, Duration::from_secs(3)).unwrap_or_default()
    }

    /// A command's reply for the menu, which asks each second and does not wait for it: `last` stays when
    /// the reply is slow, and is empty when wpa_supplicant is not there.
    fn refresh(&self, cmd: &str, last: &mut String) {
        match self.reply(cmd, 4096, Duration::from_millis(100)) {
            Ok(r) => *last = r,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(_) => last.clear(),
        }
    }

    /// The first event with one of `want` in it, within `secs`; after ATTACH.
    fn wait(&self, want: &[&str], secs: u64) -> Option<String> {
        let end = Instant::now() + Duration::from_secs(secs);
        let mut b = vec![0; 4096];
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() || self.0.set_read_timeout(Some(left)).is_err() {
                return None;
            }
            let n = self.0.recv(&mut b).ok()?;
            let e = String::from_utf8_lossy(&b[..n]);
            if want.iter().any(|w| e.contains(w)) {
                return Some(e.into_owned());
            }
        }
    }

    /// Drops the events and replies so far.
    fn drain(&self) {
        let mut b = vec![0; 4096];
        let _ = self.0.set_nonblocking(true);
        while self.0.recv(&mut b).is_ok() {}
        let _ = self.0.set_nonblocking(false);
    }

    /// The id of the network it has for `ssid`.
    fn listed(&self, ssid: &[u8]) -> Option<String> {
        self.ask("LIST_NETWORKS").lines().skip(1).find_map(|l| {
            let mut f = l.split('\t');
            let id = f.next()?;
            (unescape(f.next()?) == ssid).then(|| id.to_string())
        })
    }

    fn set(&self, id: &str, k: &str, v: &str) -> bool {
        self.ask(&format!("SET_NETWORK {id} {k} {v}")).starts_with("OK")
    }
}

impl Drop for Ctrl {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.1);
    }
}

/// The network a STATUS says it is connected to.
fn connected(status: &str) -> Option<Vec<u8>> {
    let get = |k: &str| status.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('='));
    (get("wpa_state") == Some("COMPLETED")).then(|| unescape(get("ssid").unwrap_or_default()))
}

/// An SSID as wpa_supplicant prints it: \\, \", \e, \n, \r, \t and \xNN escaped.
fn unescape(s: &str) -> Vec<u8> {
    let (b, mut out, mut i) = (s.as_bytes(), vec![], 0);
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            i += 1;
            match b[i] {
                b'x' if let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) => {
                    out.push(v);
                    i += 2;
                }
                b'e' => out.push(0x1b),
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                c => out.push(c),
            }
        } else {
            out.push(b[i]);
        }
        i += 1;
    }
    out
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// A network a scan found: "WPA3", "WPA2", or open (None).
#[derive(Debug, PartialEq, Clone)]
struct Seen {
    ssid: Vec<u8>,
    signal: i32,
    kind: Option<&'static str>,
    hidden: bool,
}

/// SCAN_RESULTS: the networks it can join, the strongest first, each once.
fn seen(results: &str) -> Vec<Seen> {
    let mut v: Vec<Seen> = results
        .lines()
        .skip(1)
        .filter_map(|l| {
            let [_, _, signal, flags, ssid] = l.splitn(5, '\t').collect::<Vec<_>>()[..] else { return None };
            let kind = if flags.contains("SAE") {
                Some("WPA3")
            } else if flags.contains("PSK") {
                Some("WPA2")
            } else if ["WPA", "RSN", "WEP", "OWE"].iter().any(|k| flags.contains(k)) {
                return None;
            } else {
                None
            };
            Some(Seen { ssid: unescape(ssid), signal: signal.parse().unwrap_or(-100), kind, hidden: false })
        })
        .filter(|s| !s.ssid.is_empty() && !s.ssid.contains(&0))
        .collect();
    v.sort_by_key(|s| -s.signal);
    let mut had = vec![];
    v.retain(|s| {
        !had.contains(&s.ssid) && {
            had.push(s.ssid.clone());
            true
        }
    });
    v
}

/// For the screen and the console: no control characters.
fn name(ssid: &[u8]) -> String {
    String::from_utf8_lossy(ssid).chars().map(|c| if c.is_control() { '?' } else { c }).collect()
}

impl Wifi {
    /// What it is doing, on its screens.
    fn notes(&self) -> Vec<String> {
        let note = |r: &mut Run| match r.on() {
            Some(s) => format!("Wi-Fi: {}", name(&s)),
            None if r.trying() => format!("Wi-Fi: {} connecting", r.link),
            None => format!("Wi-Fi: {} not connected", r.link),
        };
        self.running.lock().unwrap().iter_mut().map(note).collect()
    }

    /// Whether it runs on some interface, and answers there.
    pub fn running(&self) -> bool {
        self.first().is_some()
    }

    /// The interface the menu's picks go to.
    fn first(&self) -> Option<String> {
        self.running.lock().unwrap().iter().find(|r| r.ctrl.is_some()).map(|r| r.link.clone())
    }

    /// Starts wpa_supplicant on each wireless interface, with the networks handed over.
    fn start(&self) {
        if !Path::new(SUPPLICANT).exists() {
            log!("Wi-Fi: no wpa_supplicant");
            return;
        }
        let mut known: Vec<Known> = vec![];
        for k in texts().iter().flat_map(|t| self::known(t)) {
            if !known.iter().any(|x| x.ssid == k.ssid) {
                known.push(k);
            }
        }
        // Drivers load as the disks are scanned, and take a moment for their firmware.
        let end = Instant::now() + Duration::from_secs(3);
        let mut links = wireless();
        while links.is_empty() && Instant::now() < end {
            sleep(Duration::from_millis(100));
            links = wireless();
        }
        fs::create_dir_all("/run").ok();
        let written = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(CONF)
            .and_then(|mut f| f.write_all(conf(&known).as_bytes()));
        if let Err(e) = written {
            log!("Wi-Fi: {CONF}: {e}");
            return;
        }
        for link in links {
            let c = Command::new(SUPPLICANT)
                .args(["-i", &link, "-c", CONF, "-D", "nl80211"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            match c {
                Ok(child) => {
                    let (ctrl, status, networks) = (None, String::new(), String::new());
                    self.running.lock().unwrap().push(Run { link, child, ctrl, status, networks });
                }
                Err(e) => log!("Wi-Fi: {e}"),
            }
        }
        // It makes its control socket once it has the interface; the icon is there from then.
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let (last, mut waiting) = (Instant::now() > end, false);
            for r in self.running.lock().unwrap().iter_mut().filter(|r| r.ctrl.is_none()) {
                r.ctrl = Ctrl::open(&r.link).ok();
                match r.ctrl {
                    Some(_) => log!("Wi-Fi: {}, {} networks known", r.link, known.len()),
                    None if last => log!("Wi-Fi: no control socket for {}", r.link),
                    None => waiting = true,
                }
            }
            if !waiting {
                break;
            }
            sleep(Duration::from_millis(100));
        }
        if !known.is_empty() && !self.running.lock().unwrap().is_empty() {
            network::NET.bring_up();
        }
    }

    /// Connects to `s`, asking its passphrase when it has none or the one it has is wrong.
    fn join(&self, c: &Ctrl, ev: &Ctrl, s: &Seen, title: &str) -> bool {
        let n = name(&s.ssid);
        if connected(&c.ask("STATUS")).as_deref() == Some(&s.ssid[..]) {
            return true;
        }
        let (mut id, mut added, mut note) = (c.listed(&s.ssid), false, String::new());
        for _ in 0..5 {
            if id.is_none() || !note.is_empty() {
                let key = match s.kind {
                    Some(_) => {
                        let label = format!("Passphrase for {n}");
                        log!("{label}?");
                        let Some(p) = ui::ask(title, &label, &note) else { break };
                        if !(8..=63).contains(&p.len()) {
                            note = "A passphrase has 8 to 63 characters".into();
                            continue;
                        }
                        vec![
                            ("psk", format!("\"{p}\"")),
                            ("key_mgmt", "WPA-PSK WPA-PSK-SHA256 SAE".into()),
                            ("ieee80211w", "1".into()),
                        ]
                    }
                    None => vec![("key_mgmt", "NONE".into())],
                };
                let i = match id.take() {
                    Some(i) => i,
                    None => {
                        added = true;
                        c.ask("ADD_NETWORK").trim().to_string()
                    }
                };
                let ok = c.set(&i, "ssid", &hex(&s.ssid))
                    && (!s.hidden || c.set(&i, "scan_ssid", "1"))
                    && key.iter().all(|(k, v)| c.set(&i, k, v));
                id = Some(i);
                if !ok {
                    log!("Wi-Fi: wpa_supplicant did not take {n}");
                    break;
                }
            }
            let Some(i) = &id else { break };
            let _b = ui::busy(title, &format!("Connecting to {n}…"), "");
            ev.drain();
            c.ask(&format!("SELECT_NETWORK {i}"));
            let e = ev.wait(&["CTRL-EVENT-CONNECTED", "CTRL-EVENT-SSID-TEMP-DISABLED"], 20).unwrap_or_default();
            if e.contains("CTRL-EVENT-CONNECTED") {
                log!("Wi-Fi: connected to {n}");
                return true;
            }
            // A wrong SAE (WPA3) password shows as a failed connection.
            note = match (e.contains("WRONG_KEY"), e.is_empty() || s.kind.is_none()) {
                (true, _) => "Wrong passphrase",
                (false, false) => "Could not connect: is the passphrase right?",
                (false, true) => "Could not connect",
            }
            .into();
            let why = e.split_whitespace().find(|w| w.starts_with("reason=")).unwrap_or("no answer");
            log!("Wi-Fi: {n}: {note} ({why})");
            if s.kind.is_none() {
                break;
            }
        }
        if let Some(i) = id.filter(|_| added) {
            c.ask(&format!("REMOVE_NETWORK {i}"));
        }
        c.ask("ENABLE_NETWORK all");
        false
    }
}

/// A network that does not show its name, typed in: WPA2 or WPA3, as the passphrase is asked for.
fn hidden(title: &str) -> Option<Seen> {
    log!("Network name?");
    let ssid = ui::ask_text(title, "Network name", "Of a network that does not show it")?;
    (!ssid.is_empty() && ssid.len() <= 32).then(|| Seen {
        ssid: ssid.into_bytes(),
        signal: 0,
        kind: Some("WPA"),
        hidden: true,
    })
}

impl Plugin for Wifi {
    fn name(&self) -> &'static str {
        "wifi"
    }

    /// In a thread: the menu does not wait for an interface the machine may not have.
    fn scanned(&self, _roots: &[Root]) {
        let started = !self.running.lock().unwrap().is_empty();
        if started || !has_modules("wifi") || self.starting.swap(true, Ordering::Relaxed) {
            return;
        }
        thread::spawn(|| {
            WIFI.start();
            WIFI.starting.store(false, Ordering::Relaxed);
        });
    }

    /// Only while no cable is in: the wired network's icon is there then.
    fn items(&self, place: Place) -> Vec<ui::Item> {
        if place != Place::Corner || psboot_net::wired().is_some() {
            return vec![];
        }
        let mut running = self.running.lock().unwrap();
        let Some(r) = running.iter_mut().find(|r| r.ctrl.is_some()) else { return vec![] };
        let on = r.on();
        vec![ui::Item {
            title: "Wi-Fi".into(),
            root: on.as_deref().map_or_else(|| "Not connected".into(), name),
            look: ui::Look::system("wifi", "Wi-Fi", COLOR),
            tool: true,
            off: on.is_none(),
            ..Default::default()
        }]
    }

    /// The networks around, until one is joined or Esc; then the network's entries.
    fn picked(&self, _place: Place, _n: usize) -> Picked {
        let title = title();
        let Some(i) = self.first() else { return Picked::Nothing };
        let (Ok(c), Ok(ev)) = (Ctrl::open(&i), Ctrl::open(&i)) else {
            log!("Wi-Fi: no control socket for {i}");
            return Picked::Nothing;
        };
        ev.ask("ATTACH");
        let notes = || ["Choose a Wi-Fi network".to_string()].into_iter().chain(self.notes()).collect();
        loop {
            let found = {
                let _b = ui::busy(title, "Looking for Wi-Fi networks…", "");
                ev.drain();
                // FAIL-BUSY: it is scanning already.
                c.ask("SCAN");
                ev.wait(&["CTRL-EVENT-SCAN-RESULTS"], 10);
                seen(&c.ask("SCAN_RESULTS"))
            };
            let found: Vec<Seen> = found.into_iter().take(15).collect();
            let mut items: Vec<ui::Item> = found
                .iter()
                .map(|s| ui::Item {
                    title: name(&s.ssid),
                    root: s.kind.unwrap_or("Open").into(),
                    look: ui::Look::system("wifi", &name(&s.ssid), COLOR),
                    ..Default::default()
                })
                .collect();
            items.push(ui::Item {
                title: "Other network…".into(),
                root: "Hidden".into(),
                look: ui::Look::system("wifi", "Other network", COLOR),
                ..Default::default()
            });
            log!("Wi-Fi networks: {}", items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>().join(", "));
            match ui::choose(ui::Menu {
                title,
                entries: &items,
                tools: &ui::again,
                notes: &notes,
                back: true,
                ..Default::default()
            }) {
                ui::Choice::Tool(_) => {}
                ui::Choice::Boot(k) => {
                    let Some(s) = found.get(k).cloned().or_else(|| hidden(title)) else { continue };
                    if self.join(&c, &ev, &s, title) {
                        let _b =
                            ui::busy(title, &format!("Connected to {}; looking for boot entries…", name(&s.ssid)), "");
                        return Picked::Roots(network::NET.retry());
                    }
                }
                _ => return Picked::Nothing,
            }
        }
    }

    fn stop(&self) {
        for mut r in self.running.lock().unwrap().drain(..) {
            unsafe { libc::kill(r.child.id() as i32, libc::SIGTERM) };
            let _ = r.child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handed() {
        let k = |s: &str, p: Option<&str>| Known { ssid: s.as_bytes().to_vec(), psk: p.map(String::from) };
        let j = r#"{"version": 2, "devices": [], "networks": [{"ssid": "Home Net", "psk": "correct horse"}, {"ssid": "Hi"}, {"psk": "x"}]}"#;
        assert_eq!(known(j), [k("Home Net", Some("correct horse")), k("Hi", None)]);
        let c = conf(&[k("Home Net", Some("correct horse")), k("Hi", None), k("Bad", Some("short"))]);
        assert!(c.contains(
            "ssid=486f6d65204e6574\n\tscan_ssid=1\n\tpsk=\"correct horse\"\n\tkey_mgmt=WPA-PSK WPA-PSK-SHA256 SAE"
        ));
        assert!(c.contains("ssid=4869\n\tscan_ssid=1\n\tkey_mgmt=NONE"));
        assert!(!c.contains("426164"));
    }

    #[test]
    fn scan() {
        assert_eq!(unescape(r#"caf\xc3\xa9 \\ \"x\""#), "café \\ \"x\"".as_bytes());
        let r = "bssid / frequency / signal level / flags / ssid\n\
            02:00:00:00:01:00\t2412\t-60\t[WPA2-PSK-CCMP][ESS]\tHome\n\
            02:00:00:00:02:00\t2412\t-40\t[WPA2-PSK+SAE-CCMP][ESS]\tHome\n\
            02:00:00:00:03:00\t2437\t-50\t[ESS]\tCafe\n\
            02:00:00:00:04:00\t2437\t-30\t[WPA2-EAP-CCMP][ESS]\tWork\n\
            02:00:00:00:05:00\t2437\t-30\t[ESS]\t\n";
        let s = |ssid: &str, signal, kind| Seen { ssid: ssid.into(), signal, kind, hidden: false };
        assert_eq!(seen(r), [s("Home", -40, Some("WPA3")), s("Cafe", -50, None)]);
    }

    #[test]
    fn status() {
        let dir = std::env::temp_dir().join(format!("psboot-wifi-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a"), dir.join("b"));
        let peer = UnixDatagram::bind(&b).unwrap();
        let c = Ctrl(UnixDatagram::bind(&a).unwrap(), a.clone());
        c.0.connect(&b).unwrap();
        let mut last = "old".to_string();
        c.refresh("STATUS", &mut last);
        assert_eq!(last, "old", "no reply in time");
        // Its reply comes late, and is not taken for the next one's.
        let mut q = [0; 16];
        peer.recv(&mut q).unwrap();
        peer.send_to(b"wpa_state=SCANNING\n", &a).unwrap();
        let t = thread::spawn(move || {
            peer.recv(&mut q).unwrap();
            peer.send_to(b"wpa_state=COMPLETED\nssid=Home\n", &a).unwrap();
        });
        c.refresh("STATUS", &mut last);
        t.join().unwrap();
        assert_eq!(connected(&last).as_deref(), Some(&b"Home"[..]));
        // wpa_supplicant is gone.
        c.refresh("STATUS", &mut last);
        assert_eq!(last, "");
        drop(c);
        fs::remove_dir_all(&dir).unwrap();
    }
}
