//! Wi-Fi for network boot: wpa_supplicant (from the wifi addon) on each
//! wireless interface, with the networks the OSes on the disks know
//! (NetworkManager and iwd) and the NetworkManager files in `psboot/wifi/`
//! on any file system, or one picked in the menu; DHCP and the rest are the
//! network's.
use crate::{Feature, Platform, disk, log, network, ui};
use psboot_core::disk::Root;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::sleep;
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

pub struct Wifi {
    known: Mutex<Vec<Known>>,
    running: Mutex<Vec<(String, Child)>>,
}

pub static WIFI: Wifi = Wifi { known: Mutex::new(vec![]), running: Mutex::new(vec![]) };

/// key=value lines by [section], as NetworkManager and iwd write them.
fn ini(text: &str) -> Vec<(String, String, String)> {
    let mut section = String::new();
    let mut out = vec![];
    for l in text.lines().map(str::trim) {
        if let Some(s) = l.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = s.to_string();
        } else if let Some((k, v)) = l.split_once('=') {
            out.push((section.clone(), k.trim().to_string(), v.trim().to_string()));
        }
    }
    out
}

/// A NetworkManager connection file's Wi-Fi network, unless its secret is in a keyring.
fn nm(text: &str) -> Option<Known> {
    let kv = ini(text);
    let get = |s: &str, k: &str| kv.iter().find(|(a, b, _)| a == s && b == k).map(|x| x.2.as_str());
    if get("connection", "type").is_some_and(|t| t != "wifi" && t != "802-11-wireless")
        || get("wifi", "mode") == Some("ap")
    {
        return None;
    }
    let raw = get("wifi", "ssid")?;
    // Old files list the bytes: 77;121;
    let bytes: Option<Vec<u8>> = raw.strip_suffix(';').and_then(|r| r.split(';').map(|b| b.parse().ok()).collect());
    let ssid = bytes.unwrap_or_else(|| raw.as_bytes().to_vec());
    let psk = match get("wifi-security", "key-mgmt") {
        None | Some("none") => None,
        Some("wpa-psk" | "sae") => Some(get("wifi-security", "psk")?.to_string()),
        Some(_) => return None,
    };
    Some(Known { ssid, psk })
}

/// An iwd network file: its name is the SSID, or `=` and the SSID in hex.
fn iwd(name: &str, text: &str) -> Option<Known> {
    let (ssid, kind) = name.rsplit_once('.')?;
    let ssid = match ssid.strip_prefix('=') {
        Some(hex) => {
            (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok()).collect::<Option<_>>()?
        }
        None => ssid.as_bytes().to_vec(),
    };
    let kv = ini(text);
    let get = |k: &str| kv.iter().find(|(s, key, _)| s == "Security" && key == k).map(|x| x.2.clone());
    match kind {
        "open" => Some(Known { ssid, psk: None }),
        "psk" => Some(Known { ssid, psk: Some(get("Passphrase").or_else(|| get("PreSharedKey"))?) }),
        _ => None,
    }
}

/// The networks known on the file system mounted at `top`, and in its ostree deployments.
fn known(top: &Path) -> Vec<Known> {
    let dirs = |p: PathBuf| fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    let osdirs = dirs(top.join("ostree/deploy"));
    let etcs = [top.join("etc")]
        .into_iter()
        .chain(osdirs.iter().flat_map(|os| dirs(os.join("deploy"))).map(|d| d.join("etc")));
    let vars = [top.join("var")].into_iter().chain(osdirs.iter().map(|os| os.join("var")));
    let read = |p: &Path| fs::read_to_string(p).ok().filter(|_| fs::metadata(p).is_ok_and(|m| m.len() < 65536));
    let mut out = vec![];
    for d in etcs.map(|e| e.join("NetworkManager/system-connections")).chain([top.join("psboot/wifi")]) {
        out.extend(dirs(d).iter().filter_map(|f| nm(&read(f)?)));
    }
    let files = vars.flat_map(|v| dirs(v.join("lib/iwd")));
    out.extend(files.filter_map(|f| iwd(&f.file_name()?.to_string_lossy(), &read(&f)?)));
    out
}

/// A network joined from the menu, as a NetworkManager file in psboot/wifi, which [`known`] reads.
fn keep(ssid: &[u8], psk: Option<&str>) {
    let (file, text) = nm_file(ssid, psk);
    let r = disk::keep(&mut |dir| {
        fs::create_dir_all(dir.join("wifi"))?;
        fs::write(dir.join("wifi").join(&file), &text)
    });
    match r {
        Ok(()) => log!("Wi-Fi: psboot keeps {}", name(ssid)),
        Err(e) => log!("Wi-Fi: cannot keep {}: {e}", name(ssid)),
    }
}

/// Its name and text.
fn nm_file(ssid: &[u8], psk: Option<&str>) -> (String, String) {
    let file: String =
        ssid.iter().map(|&b| if b.is_ascii_alphanumeric() || b == b'-' { b as char } else { '_' }).collect();
    let bytes: String = ssid.iter().map(|b| format!("{b};")).collect();
    let mut text = format!("[connection]\nid={}\ntype=wifi\n\n[wifi]\nssid={bytes}\n", name(ssid));
    if let Some(p) = psk {
        text += &format!("\n[wifi-security]\nkey-mgmt=wpa-psk\npsk={p}\n");
    }
    (format!("{file}.nmconnection"), text)
}

/// wpa_supplicant's configuration for them: SAE (WPA3) where a passphrase allows, else WPA2.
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
        s += &format!("network={{\n\tssid={ssid}\n\t{key}\n}}\n");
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

    /// A command's reply; empty when there is none.
    fn ask(&self, cmd: &str) -> String {
        let mut b = vec![0; 65536];
        let _ = self.0.set_read_timeout(Some(Duration::from_secs(3)));
        match self.0.send(cmd.as_bytes()).and_then(|_| self.0.recv(&mut b)) {
            Ok(n) => String::from_utf8_lossy(&b[..n]).into_owned(),
            Err(_) => String::new(),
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

    /// Drops the events so far.
    fn drain(&self) {
        let mut b = vec![0; 4096];
        let _ = self.0.set_nonblocking(true);
        while self.0.recv(&mut b).is_ok() {}
        let _ = self.0.set_nonblocking(false);
    }

    /// The network it is connected to.
    fn connected(&self) -> Option<Vec<u8>> {
        let st = self.ask("STATUS");
        let get = |k: &str| st.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('='));
        (get("wpa_state") == Some("COMPLETED")).then(|| unescape(get("ssid").unwrap_or_default()))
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
#[derive(Debug, PartialEq)]
struct Seen {
    ssid: Vec<u8>,
    signal: i32,
    kind: Option<&'static str>,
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
            Some(Seen { ssid: unescape(ssid), signal: signal.parse().unwrap_or(-100), kind })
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

fn name(ssid: &[u8]) -> String {
    String::from_utf8_lossy(ssid).into_owned()
}

impl Wifi {
    /// The interface the menu's picks go to.
    fn first(&self) -> Option<String> {
        self.running.lock().unwrap().first().map(|r| r.0.clone())
    }

    /// Connects to `s`, asking its passphrase when it has none or the one it has is wrong.
    fn join(&self, c: &Ctrl, ev: &Ctrl, s: &Seen, title: &str) -> bool {
        let n = name(&s.ssid);
        if c.connected().as_deref() == Some(&s.ssid[..]) {
            return true;
        }
        let (mut id, mut added, mut note) = (c.listed(&s.ssid), false, String::new());
        // What was set here, for psboot to keep: the passphrase, or none for an open network.
        let mut set: Option<Option<String>> = None;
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
                        let key = vec![
                            ("psk", format!("\"{p}\"")),
                            ("key_mgmt", "WPA-PSK WPA-PSK-SHA256 SAE".into()),
                            ("ieee80211w", "1".into()),
                        ];
                        set = Some(Some(p));
                        key
                    }
                    None => {
                        set = Some(None);
                        vec![("key_mgmt", "NONE".into())]
                    }
                };
                let i = match id.take() {
                    Some(i) => i,
                    None => {
                        added = true;
                        c.ask("ADD_NETWORK").trim().to_string()
                    }
                };
                let ok = c.set(&i, "ssid", &hex(&s.ssid)) && key.iter().all(|(k, v)| c.set(&i, k, v));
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
                if let Some(psk) = set {
                    keep(&s.ssid, psk.as_deref());
                }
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

impl Feature for Wifi {
    fn name(&self) -> &'static str {
        "wifi"
    }

    fn scanning(&self, root: &Path) {
        let mut k = self.known.lock().unwrap();
        for n in known(root) {
            if !k.iter().any(|x| x.ssid == n.ssid) {
                k.push(n);
            }
        }
    }

    fn scanned(&self, p: &'static dyn Platform) {
        if !p.has_modules("wifi") {
            return;
        }
        if !Path::new(SUPPLICANT).exists() {
            log!("Wi-Fi: no wpa_supplicant");
            return;
        }
        let known = self.known.lock().unwrap().clone();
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
        for i in links {
            let c = Command::new(SUPPLICANT)
                .args(["-i", &i, "-c", CONF, "-D", "nl80211"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            match c {
                Ok(c) => {
                    log!("Wi-Fi: {i}, {} networks known", known.len());
                    self.running.lock().unwrap().push((i, c));
                }
                Err(e) => log!("Wi-Fi: {e}"),
            }
        }
        if !known.is_empty() && !self.running.lock().unwrap().is_empty() {
            network::NET.bring_up(p);
        }
    }

    fn item(&self) -> Option<ui::Item> {
        let i = self.first()?;
        let on = Ctrl::open(&i).ok().and_then(|c| c.connected());
        Some(ui::Item {
            title: "Wi-Fi".into(),
            root: on.as_deref().map_or_else(|| "Not connected".into(), name),
            look: ui::Look::system("wifi", "Wi-Fi", COLOR),
            tool: true,
            off: on.is_none(),
        })
    }

    /// The networks around, until one is joined or Esc; then the network's entries.
    fn picked(&self, p: &'static dyn Platform, title: &str) -> Vec<Root> {
        let Some(i) = self.first() else { return vec![] };
        let (Ok(c), Ok(ev)) = (Ctrl::open(&i), Ctrl::open(&i)) else {
            log!("Wi-Fi: no control socket for {i}");
            return vec![];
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
            log!("Wi-Fi networks: {}", items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>().join(", "));
            let again = items.len();
            let look = ui::Look::system("refresh", "Search again", 0x6b7280);
            items.push(ui::Item { title: "Search again".into(), look, tool: true, ..Default::default() });
            match ui::choose(title, &items, 0, None, &notes, true) {
                ui::Choice::Boot(k) if k == again => {}
                ui::Choice::Boot(k) => {
                    if self.join(&c, &ev, &found[k], title) {
                        let _b = ui::busy(
                            title,
                            &format!("Connected to {}; looking for boot entries…", name(&found[k].ssid)),
                            "",
                        );
                        return network::NET.retry(p);
                    }
                }
                _ => return vec![],
            }
        }
    }

    fn notes(&self) -> Vec<String> {
        self.running
            .lock()
            .unwrap()
            .iter()
            .map(|(i, _)| {
                let c = Ctrl::open(i).ok();
                match c.as_ref().and_then(|c| c.connected()) {
                    Some(s) => format!("Wi-Fi: {}", name(&s)),
                    None if c.is_some_and(|c| c.ask("LIST_NETWORKS").lines().count() > 1) => {
                        format!("Wi-Fi: {i} connecting")
                    }
                    None => format!("Wi-Fi: {i} not connected"),
                }
            })
            .collect()
    }

    fn stop(&self) {
        for (_, mut c) in self.running.lock().unwrap().drain(..) {
            unsafe { libc::kill(c.id() as i32, libc::SIGTERM) };
            let _ = c.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept() {
        let (file, text) = nm_file("Café 5G".as_bytes(), Some("pass word"));
        assert_eq!(file, "Caf___5G.nmconnection");
        assert_eq!(nm(&text), Some(Known { ssid: "Café 5G".into(), psk: Some("pass word".into()) }));
        assert_eq!(nm(&nm_file(b"open", None).1), Some(Known { ssid: b"open".into(), psk: None }));
    }

    #[test]
    fn files() {
        let k = |s: &str, p: Option<&str>| Known { ssid: s.as_bytes().to_vec(), psk: p.map(String::from) };
        let home = "[connection]\nid=Home\ntype=wifi\n[wifi]\nmode=infrastructure\nssid=Home Net\n[wifi-security]\nkey-mgmt=sae\npsk=correct horse\n";
        assert_eq!(nm(home), Some(k("Home Net", Some("correct horse"))));
        assert_eq!(nm("[wifi]\nssid=77;121;\n"), Some(k("My", None)));
        assert_eq!(nm("[wifi]\nssid=Ent\n[wifi-security]\nkey-mgmt=wpa-psk\npsk-flags=1\n"), None);
        assert_eq!(nm("[connection]\ntype=ethernet\n"), None);
        assert_eq!(iwd("Cafe.psk", "[Security]\nPassphrase=latte123\n"), Some(k("Cafe", Some("latte123"))));
        assert_eq!(iwd("=4869.open", ""), Some(k("Hi", None)));
        let c = conf(&[k("Home Net", Some("correct horse")), k("Hi", None), k("Bad", Some("short"))]);
        assert!(c.contains("ssid=486f6d65204e6574\n\tpsk=\"correct horse\"\n\tkey_mgmt=WPA-PSK WPA-PSK-SHA256 SAE"));
        assert!(c.contains("ssid=4869\n\tkey_mgmt=NONE"));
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
        let s = |ssid: &str, signal, kind| Seen { ssid: ssid.into(), signal, kind };
        assert_eq!(seen(r), [s("Home", -40, Some("WPA3")), s("Cafe", -50, None)]);
    }

    #[test]
    fn deployments() {
        let top = std::env::temp_dir().join(format!("psboot-wifi-{}", std::process::id()));
        let nmdir = top.join("ostree/deploy/default/deploy/abc.0/etc/NetworkManager/system-connections");
        fs::create_dir_all(&nmdir).unwrap();
        fs::write(nmdir.join("a.nmconnection"), "[wifi]\nssid=A\n").unwrap();
        fs::create_dir_all(top.join("ostree/deploy/default/var/lib/iwd")).unwrap();
        fs::write(top.join("ostree/deploy/default/var/lib/iwd/B.open"), "").unwrap();
        let mut got: Vec<_> = known(&top).into_iter().map(|k| k.ssid).collect();
        got.sort();
        assert_eq!(got, [b"A".to_vec(), b"B".to_vec()]);
        fs::remove_dir_all(top).unwrap();
    }
}
