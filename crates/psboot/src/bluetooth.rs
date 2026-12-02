//! A Bluetooth game pad in the menu, paired with the OS on a root (BlueZ)
//! or by the platform.
use crate::{Feature, Platform, bt, ui};
use psboot_core::disk::Root;
use std::path::Path;
use std::sync::Mutex;

pub struct Bluetooth {
    stored: Mutex<Vec<bt::Key>>,
    kmsg: Mutex<Option<bt::Kmsg>>,
}

pub static BT: Bluetooth = Bluetooth { stored: Mutex::new(vec![]), kmsg: Mutex::new(None) };

impl Feature for Bluetooth {
    fn name(&self) -> &'static str {
        "bt"
    }

    fn scanning(&self, root: &Path) {
        self.stored.lock().unwrap().extend(bt::keys_bluez(root));
    }

    fn start(&self, p: &'static dyn Platform) {
        if !p.has_modules("bt") {
            return;
        }
        let mut keys = p.bt_keys();
        for k in self.stored.lock().unwrap().drain(..) {
            if !keys.iter().any(|x| x.peer == k.peer) {
                keys.push(k);
            }
        }
        *self.kmsg.lock().unwrap() = Some(bt::Kmsg::open());
        bt::start(keys, move || p.load_modules("bt"));
    }

    fn item(&self) -> Option<ui::Item> {
        self.kmsg.lock().unwrap().as_ref()?;
        let s = bt::status();
        let root = if bt::failed() {
            "Not connected"
        } else if s.ends_with("connected") {
            "Connected"
        } else if s.starts_with("no pairings") {
            "No pad paired"
        } else {
            "Waiting for a pad"
        };
        let look = ui::Look::system("bluetooth", "Bluetooth", 0x2463b5);
        Some(ui::Item { title: "Bluetooth".into(), root: root.into(), look, tool: true, ..Default::default() })
    }

    /// What it is doing, and the trace when it went wrong.
    fn picked(&self, _p: &'static dyn Platform, title: &str) -> Vec<Root> {
        let lines = self.notes();
        let (first, rest) = lines.split_first().map_or(("Bluetooth", &[][..]), |(f, r)| (f.as_str(), r));
        ui::tell(title, first, &rest.join("\n"));
        vec![]
    }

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

    fn stop(&self) {
        bt::stop();
    }
}
