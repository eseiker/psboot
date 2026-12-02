//! A Bluetooth game pad in the menu, paired with the OS on a root (BlueZ),
//! by the platform, or from the menu.
use crate::{Feature, Platform, bt, disk, log, ui};
use psboot_core::disk::Root;
use std::path::Path;
use std::sync::Mutex;

const COLOR: u32 = 0x2463b5;
const HOLD: &str = "On a DualSense, hold Create and the PS button until the light blinks.";
const KEPT: &str = "The OS you start keeps the pairing.";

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
        Some(ui::Item { title: "Bluetooth".into(), root: root.into(), look, tool: true, off })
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
            let mut items: Vec<ui::Item> = found
                .iter()
                .map(|f| ui::Item {
                    title: name(f),
                    root: bt::show(f.addr),
                    look: ui::Look::system("bluetooth", &name(f), COLOR),
                    ..Default::default()
                })
                .collect();
            log!("Bluetooth devices: {}", items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>().join(", "));
            let again = items.len();
            let look = ui::Look::system("refresh", "Search again", 0x6b7280);
            items.push(ui::Item { title: "Search again".into(), look, tool: true, ..Default::default() });
            match ui::choose(title, &items, 0, None, &notes, true) {
                ui::Choice::Boot(k) if k == again => {}
                ui::Choice::Boot(k) => {
                    let f = &found[k];
                    let r = {
                        let _b = ui::busy(title, &format!("Pairing with {}…", name(f)), "");
                        bt::pair(f)
                    };
                    match r {
                        Ok(()) => {
                            ui::tell(title, &format!("{} is connected", name(f)), KEPT);
                            return vec![];
                        }
                        Err(e) => ui::tell(title, &format!("Could not pair with {}", name(f)), &e.to_string()),
                    }
                }
                _ => return vec![],
            }
        }
    }

    /// Pairings made here, into the OS's BlueZ store.
    fn booting(&self, root: &Path) {
        let new = bt::paired();
        if new.is_empty() {
            return;
        }
        if !disk::remount_rw() {
            log!("Bluetooth: {} is read-only; the OS will not know the new pad", root.display());
            return;
        }
        for p in &new {
            match bt::save_bluez(root, p) {
                Ok(0) => log!("Bluetooth: no var/lib to keep {} in", bt::show(p.key.peer)),
                Ok(_) => log!("Bluetooth: {} paired for the OS too", bt::show(p.key.peer)),
                Err(e) => log!("Bluetooth: cannot keep {}: {e}", bt::show(p.key.peer)),
            }
        }
        disk::remount_ro();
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
