//! A Bluetooth game pad in the menu. psboot reads no OS's pairings and makes none: it takes the ones the
//! platform or a payload hands over in memory (/psboot/connection.json), and ones exported from an OS by
//! hand to `connection.json` in psboot's own directory.
use crate::connection::{HANDOFF, texts};
use crate::{Picked, Place, Plugin, has_modules, load_modules, title, ui};
use psboot_bt as bt;
use psboot_json::Json;
use std::sync::Mutex;

const COLOR: u32 = 0x2463b5;

pub struct Bluetooth {
    kmsg: Mutex<Option<bt::Kmsg>>,
}

pub static BT: Bluetooth = Bluetooth { kmsg: Mutex::new(None) };

/// The pairings in a connection.json: `{"devices": [{"peer": .., "name": .., "type": .., "key": ..}]}`.
fn keys(text: &str) -> Vec<bt::Key> {
    let Some(j) = Json::parse(text) else { return vec![] };
    let key = |d: &Json| {
        let kind = d.num("type").unwrap_or(4.0) as u8;
        bt::Key::parse(d.str("peer")?, d.str("key")?, kind, d.str("name").unwrap_or_default())
    };
    j.list("devices").iter().filter_map(key).collect()
}

impl Bluetooth {
    /// What it is doing, on its screens.
    fn notes(&self) -> Vec<String> {
        let mut k = self.kmsg.lock().unwrap();
        let Some(k) = k.as_mut() else { return vec![] };
        k.read();
        let (status, failed) = (bt::status(), bt::failed());
        let before = bt::before();
        (!status.is_empty())
            .then(|| format!("Bluetooth: {status}"))
            .into_iter()
            .chain((!before.is_empty()).then_some(before))
            .chain(k.1.iter().filter(|_| failed).cloned())
            .chain(bt::trace())
            .collect()
    }
}

impl Plugin for Bluetooth {
    fn name(&self) -> &'static str {
        "bt"
    }

    fn start(&self) {
        if !has_modules("bt") {
            return;
        }
        let mut all: Vec<bt::Key> = vec![];
        for k in texts().iter().flat_map(|t| keys(t)) {
            if !all.iter().any(|x| x.peer == k.peer) {
                all.push(k);
            }
        }
        *self.kmsg.lock().unwrap() = Some(bt::Kmsg::open());
        bt::start(all, || load_modules("bt"));
    }

    fn items(&self, place: Place) -> Vec<ui::Item> {
        if place != Place::Corner || self.kmsg.lock().unwrap().is_none() {
            return vec![];
        }
        let (root, off) = if bt::pads() > 0 {
            ("Connected", false)
        } else if bt::paired() == 0 {
            ("No pad paired", true)
        } else if bt::failed() {
            ("Not connected", true)
        } else {
            ("Waiting for a pad", true)
        };
        let look = ui::Look::system("bluetooth", "Bluetooth", COLOR);
        vec![ui::Item { title: "Bluetooth".into(), root: root.into(), look, tool: true, off, ..Default::default() }]
    }

    /// What it is doing, and where pairings come from.
    fn picked(&self, _place: Place, _n: usize) -> Picked {
        let lines = self.notes();
        let (first, rest) = lines.split_first().map_or(("Bluetooth", &[][..]), |(f, r)| (f.as_str(), r));
        let rest = [
            rest.join("\n"),
            format!("Pairings come from connection.json next to psboot's image, or {HANDOFF} in memory."),
        ];
        ui::tell(title(), first, rest.join("\n").trim_start());
        Picked::Nothing
    }

    fn stop(&self) {
        bt::stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices() {
        let loader = r#"{"version":2,"adapter":null,"devices":[{"peer":"A0:5A:5E:01:02:03","name":"Wireless Controller","class":9480,"type":4,"key":"00112233445566778899AABBCCDDEEFF"},{"peer": "bad","key":"00"}],"skipped":0,
            "networks":[{"ssid":"Home","psk":"a\"b"},{"ssid":"Cafe"}]}"#;
        let k = keys(loader);
        assert_eq!((k.len(), k[0].peer[5], k[0].val[15], k[0].kind), (1, 0xa0, 0xff, 4));
        assert_eq!(k[0].name, "Wireless Controller");
    }
}
