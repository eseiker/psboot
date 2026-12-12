//! The boot menu: a picture through fbdev or KMS, else text on the console; input from evdev and the serial
//! console.
#![allow(clippy::too_many_arguments)]
pub use psboot_core::icon::Look;
use psboot_core::log;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::{self, JoinHandle, sleep};
use std::time::Duration;

mod beep;
mod bind;
mod dialogs;
mod evdev;
mod fb;
mod gfx;
mod icons;
mod input;
pub mod keymap;
mod kms;
mod line;
mod logo;
mod look;
mod menu;
mod osk;
mod out;
pub mod pad;
mod pointer;
mod theme;
mod turn;
mod typing;

pub use beep::beeps;
pub use bind::{Hot, keys};
pub use dialogs::{Busy, busy, confirm, read, show, tell};
pub use input::{held, key_down, key_held};
pub use logo::{now as logo_log_now, start as logo_log};
pub use menu::{Choice, Item, Menu, Typed, again, choose};
pub use typing::{Console, Edited, ask, ask_text, edit, edit_entry};

/// The colours of icons that are no entry's.
pub mod accent {
    /// psboot's own: Advanced, power, the command line.
    pub const SYSTEM: u32 = 0x6b7280;
    /// Devices and what plugins bring: Bluetooth, Wi-Fi, disks.
    pub const DEVICE: u32 = 0x2463b5;
    /// The wired network and its entries.
    pub const NETWORK: u32 = 0x2f7d6d;
}

const TTY: &str = "/dev/tty0";
const CONSOLE: &str = "/dev/console";

/// The menu's modules, loading in the background.
pub struct Screen {
    loading: Option<JoinHandle<bool>>,
    up: bool,
}

/// `load` loads the screen's and the input's drivers; it returns the ones that failed.
pub fn start(load: impl FnOnce() -> Vec<String> + Send + 'static) -> Screen {
    // Kernel messages would write over the menu.
    quiet(true);
    let loading = thread::spawn(move || {
        for m in load() {
            log!("could not load {m}");
        }
        (0..50).any(|_| {
            connected() || {
                sleep(Duration::from_millis(100));
                false
            }
        })
    });
    Screen { loading: Some(loading), up: false }
}

impl Screen {
    /// Whether a TV shows the console, or it is a serial port.
    pub fn up(&mut self) -> bool {
        if let Some(t) = self.loading.take() {
            self.up = t.join().unwrap_or(false);
            if !self.up && serial() {
                log!("no screen; the boot menu on the serial console");
                self.up = true;
            } else if !self.up {
                quiet(false);
                log!("no screen; no boot menu");
            }
        }
        self.up
    }
}

/// /dev/console is a serial port: the last console= is no virtual terminal.
fn serial() -> bool {
    let active = fs::read_to_string("/sys/class/tty/console/active").unwrap_or_default();
    active
        .split_whitespace()
        .last()
        .is_some_and(|c| !c.strip_prefix("tty").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
}

static QUIET: AtomicBool = AtomicBool::new(false);

static POWER: OnceLock<fn()> = OnceLock::new();

/// What the power button (KEY_POWER: ACPI's or a platform driver's) does wherever the menu reads keys.
pub fn on_power(f: fn()) {
    let _ = POWER.set(f);
}

/// Drivers' kernel lines off the console too until the menu or a failure ([`quiet`]), with
/// psboot.quiet=1: a boot logo stays.
pub fn hush() {
    if psboot_core::hushed() && !QUIET.swap(true, Ordering::Relaxed) {
        printk(true);
    }
}

/// Kernel lines off the console while the menu has it; back on for a shell or what went wrong, and then
/// psboot's own lines too ([`psboot_core::loud`]), on a screen that is the console's again ([`logo_log`]).
pub fn quiet(on: bool) {
    if !on {
        logo::stop();
        psboot_core::loud();
    }
    if QUIET.swap(on, Ordering::Relaxed) != on {
        printk(on);
    }
}

/// Only emergencies on the console while `quiet`; else its level as it was before.
fn printk(quiet: bool) {
    const PRINTK: &str = "/proc/sys/kernel/printk";
    static WAS: Mutex<Option<String>> = Mutex::new(None);
    let mut was = WAS.lock().unwrap_or_else(|e| e.into_inner());
    if quiet {
        if was.is_none() {
            *was = fs::read_to_string(PRINTK).ok().and_then(|l| Some(l.split_whitespace().next()?.to_string()));
        }
        let _ = fs::write(PRINTK, "1");
    } else if let Some(level) = was.take() {
        let _ = fs::write(PRINTK, level);
    }
}

fn connected() -> bool {
    // A console on a framebuffer; a kernel without FB_DEVICE has no /proc/fb.
    let fb = fs::read_to_string("/proc/fb");
    let drm: Vec<_> = fs::read_dir("/sys/class/drm").into_iter().flatten().flatten().map(|c| c.path()).collect();
    if drm.iter().any(|c| fs::read_to_string(c.join("status")).is_ok_and(|s| s.trim() == "connected")) {
        return fb.map_or(true, |s| !s.trim().is_empty());
    }
    // No DRM, and a framebuffer of a driver's own, not the firmware's a DRM
    // driver will take over (a browser's: unkernel's kwfb).
    let firmware = ["EFI VGA", "VESA VGA", "simple"];
    !drm.iter().any(|c| c.join("dev").exists())
        && fb.is_ok_and(|s| s.lines().any(|l| l.split_once(' ').is_some_and(|(_, n)| !firmware.contains(&n.trim()))))
}
