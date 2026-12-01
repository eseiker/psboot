//! Wi-Fi for network boot: wpa_supplicant (from the wifi addon) on each
//! wireless interface, with the networks the OSes on the disks know
//! (NetworkManager and iwd) and the NetworkManager files in `psboot/wifi/`
//! on any file system; DHCP and the rest are the network's.
use crate::{Feature, Platform, log, network};
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant};

const SUPPLICANT: &str = "/usr/sbin/wpa_supplicant";
const CONF: &str = "/run/psboot-wifi.conf";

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

/// wpa_supplicant's configuration for them: SAE (WPA3) where a passphrase allows, else WPA2.
fn conf(known: &[Known]) -> String {
    let mut s = String::from("ctrl_interface=/run/wpa_supplicant\n");
    for k in known {
        let ssid: String = k.ssid.iter().map(|b| format!("{b:02x}")).collect();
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
        let known = self.known.lock().unwrap().clone();
        if known.is_empty() || !Path::new(SUPPLICANT).exists() {
            log!("Wi-Fi: {}", if known.is_empty() { "no network known" } else { "no wpa_supplicant" });
            return;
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
        if !self.running.lock().unwrap().is_empty() {
            network::NET.bring_up(p);
        }
    }

    fn notes(&self) -> Vec<String> {
        self.running
            .lock()
            .unwrap()
            .iter()
            .map(|(i, _)| {
                let up = fs::read_to_string(format!("/sys/class/net/{i}/operstate")).is_ok_and(|s| s.trim() == "up");
                format!("Wi-Fi: {i} {}", if up { "connected" } else { "connecting" })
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
