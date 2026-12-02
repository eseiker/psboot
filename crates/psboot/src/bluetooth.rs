//! A Bluetooth game pad in the menu. psboot reads no OS's pairings: it takes the ones the platform or a
//! payload hands over in memory (/psboot/connection.json), ones exported from an OS by hand to
//! `psboot/connection.json` on a disk, and keeps the ones made in the menu there.
use crate::{Feature, Platform, bt, disk, log, ui};
use psboot_core::disk::Root;
use psboot_core::json::{Json, quote};
use psboot_core::{CONNECTION, HANDOFF};
use std::fs;
use std::sync::Mutex;

const COLOR: u32 = 0x2463b5;
const HOLD: &str = "On a DualSense, hold Create and the PS button until the light blinks.";

pub struct Bluetooth {
    kmsg: Mutex<Option<bt::Kmsg>>,
}

pub static BT: Bluetooth = Bluetooth { kmsg: Mutex::new(None) };

/// The pairings in a ps5-bt-sync.json: `{"devices": [{"peer": .., "name": .., "type": .., "key": ..}]}`.
fn keys(text: &str) -> Vec<bt::Key> {
    let Some(j) = Json::parse(text) else { return vec![] };
    let key = |d: &Json| bt::Key::parse(d.str("peer")?, d.str("key")?, d.num("type").unwrap_or(4.0) as u8);
    j.list("devices").iter().filter_map(key).collect()
}

/// `old` with `k` in place of the pad's pairing before; its networks as they were.
fn kept(old: &str, k: &bt::Key, name: &str) -> String {
    let entry = |peer: &str, name: &str, kind: u8, key: &str| {
        format!("{{\"peer\": {}, \"name\": {}, \"type\": {kind}, \"key\": {}}}", quote(peer), quote(name), quote(key))
    };
    let peer = bt::show(k.peer);
    let j = Json::parse(old);
    let mut devs: Vec<String> = j
        .iter()
        .flat_map(|j| j.list("devices"))
        .filter(|d| d.str("peer") != Some(&peer))
        .filter_map(|d| {
            Some(entry(d.str("peer")?, d.str("name").unwrap_or(""), d.num("type").unwrap_or(4.0) as u8, d.str("key")?))
        })
        .collect();
    devs.push(entry(&peer, name, k.kind, &bt::hex(k)));
    let nets: Vec<String> = j
        .iter()
        .flat_map(|j| j.list("networks"))
        .filter_map(|n| {
            let psk = n.str("psk").map(|p| format!(", \"psk\": {}", quote(p))).unwrap_or_default();
            Some(format!("{{\"ssid\": {}{psk}}}", quote(n.str("ssid")?)))
        })
        .collect();
    let nets = if nets.is_empty() { String::new() } else { format!(",\n\"networks\": [\n  {}\n]", nets.join(",\n  ")) };
    format!("{{\"version\": 2, \"devices\": [\n  {}\n]{nets}}}\n", devs.join(",\n  "))
}

impl Bluetooth {
    /// What it is doing, on its screens.
    fn notes(&self) -> Vec<String> {
        let mut k = self.kmsg.lock().unwrap();
        let Some(k) = k.as_mut() else { return vec![] };
        k.read();
        let (status, failed) = (bt::status(), bt::failed());
        (!status.is_empty())
            .then(|| format!("Bluetooth: {status}"))
            .into_iter()
            .chain(k.1.iter().filter(|_| failed).cloned())
            .chain(bt::trace())
            .collect()
    }
}

impl Feature for Bluetooth {
    fn name(&self) -> &'static str {
        "bt"
    }

    fn start(&self, p: &'static dyn Platform) {
        if !p.has_modules("bt") {
            return;
        }
        let mut all = p.bt_keys();
        let read = |f: &str| keys(&fs::read_to_string(f).unwrap_or_default());
        for k in read(HANDOFF).into_iter().chain(read(&format!("/etc/{CONNECTION}"))) {
            if !all.iter().any(|x| x.peer == k.peer) {
                all.push(k);
            }
        }
        *self.kmsg.lock().unwrap() = Some(bt::Kmsg::open());
        bt::start(all, move || p.load_modules("bt"));
    }

    fn item(&self) -> Option<ui::Item> {
        self.kmsg.lock().unwrap().as_ref()?;
        let s = bt::status();
        let (root, off) = if bt::pads() > 0 {
            ("Connected", false)
        } else if s.starts_with("no pairings") {
            ("No pad paired", true)
        } else if bt::failed() {
            ("Not connected", true)
        } else {
            ("Waiting for a pad", true)
        };
        let look = ui::Look::system("bluetooth", "Bluetooth", COLOR);
        Some(ui::Item { title: "Bluetooth".into(), root: root.into(), look, tool: true, off, ..Default::default() })
    }

    /// Pairs a pad: the ones in pairing mode nearby, to pick from.
    fn picked(&self, _p: &'static dyn Platform, title: &str) -> Vec<Root> {
        if !bt::ready() {
            let lines = self.notes();
            let (first, rest) = lines.split_first().map_or(("Bluetooth", &[][..]), |(f, r)| (f.as_str(), r));
            ui::tell(title, first, &rest.join("\n"));
            return vec![];
        }
        let notes = || ["Choose the pad to pair".to_string()].into_iter().chain(self.notes()).collect();
        loop {
            let found = {
                let _b = ui::busy(title, "Looking for Bluetooth devices…", HOLD);
                bt::discover(11)
            };
            let found = match found {
                Ok(f) => f,
                Err(e) => {
                    ui::tell(title, "Bluetooth does not work", &e.to_string());
                    return vec![];
                }
            };
            let name = |f: &bt::Found| if f.name.is_empty() { bt::show(f.addr) } else { f.name.clone() };
            let items: Vec<ui::Item> = found
                .iter()
                .map(|f| ui::Item {
                    title: name(f),
                    root: bt::show(f.addr),
                    look: ui::Look::system("bluetooth", &name(f), COLOR),
                    ..Default::default()
                })
                .collect();
            log!("Bluetooth devices: {}", items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>().join(", "));
            match ui::choose(title, &items, &ui::again, 0, None, &notes, true) {
                ui::Choice::Tool(_) => {}
                ui::Choice::Boot(k) => {
                    let f = &found[k];
                    let r = {
                        let _b = ui::busy(title, &format!("Pairing with {}…", name(f)), "");
                        bt::pair(f)
                    };
                    match r {
                        Ok(k) => {
                            let kept = disk::keep(&mut |dir| {
                                let at = dir.join("connection.json");
                                let old = fs::read_to_string(&at).unwrap_or_default();
                                fs::write(&at, kept(&old, &k, &name(f)))
                            });
                            let note = match kept {
                                Ok(()) => "psboot keeps the pairing.".to_string(),
                                Err(e) => format!("psboot cannot keep the pairing: {e}"),
                            };
                            log!("Bluetooth: {} paired; {note}", bt::show(k.peer));
                            ui::tell(title, &format!("{} is connected", name(f)), &note);
                            return vec![];
                        }
                        Err(e) => ui::tell(title, &format!("Could not pair with {}", name(f)), &e.to_string()),
                    }
                }
                _ => return vec![],
            }
        }
    }

    fn stop(&self) {
        bt::stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store() {
        let loader = r#"{"version":2,"adapter":null,"devices":[{"peer":"A0:5A:5E:01:02:03","name":"Wireless Controller","class":9480,"type":4,"key":"00112233445566778899AABBCCDDEEFF"},{"peer": "bad","key":"00"}],"skipped":0,
            "networks":[{"ssid":"Home","psk":"a\"b"},{"ssid":"Cafe"}]}"#;
        let k = keys(loader);
        assert_eq!((k.len(), k[0].peer[5], k[0].val[15]), (1, 0xa0, 0xff));
        let new = bt::Key { peer: k[0].peer, kind: 5, val: [0xab; 16] };
        let text = kept(&kept(loader, &new, "Pad \"1\""), &bt::Key { peer: [1; 6], ..new.clone() }, "Other");
        assert_eq!(keys(&text), [new.clone(), bt::Key { peer: [1; 6], ..new }]);
        assert!(text.contains(r#""name": "Pad \"1\"""#), "{text}");
        assert!(text.contains(r#"{"ssid": "Home", "psk": "a\"b"},"#) && text.contains(r#"{"ssid": "Cafe"}"#), "{text}");
    }
}
