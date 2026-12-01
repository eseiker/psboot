//! A Bluetooth game pad in the menu, paired with the OS on a root (BlueZ)
//! or by the platform.
use crate::{Feature, Platform, bt};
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
