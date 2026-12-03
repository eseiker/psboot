//! Plugins in `.psb` files ([`psboot_psb`]): unpacked from psboot's own directories ([`home`]) when the scan of the
//! disks comes to them; the drivers of a feature are there when the initramfs or one of them names it. Their shared
//! objects ([`psboot_plugin`]) are loaded into psboot as the menu comes up, their items in the Advanced menu; psboot
//! shows what they ask for once one is picked, and boots what they hand it.
use crate::so;
use crate::{Boot, Picked, Place, Root, launch, log, title, ui};
use psboot_blk::probe::probe;
use psboot_blk::root::{Disks, Sysfs};
use psboot_core::{cpio, disk, firmware, home, kexec, modules, uki};
use psboot_plugin::{DIR, Disk, FromPlugin, Host, Item, ToPlugin, VERSION};
use std::alloc::{Layout, alloc, dealloc};
use std::cell::RefCell;
use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

const COLOR: u32 = 0x2463b5;
/// Where plugins mount disks.
const MOUNTS: &str = "/run/psboot-plugins";

type Start = unsafe extern "C" fn(*const Host) -> u32;
type Pick = unsafe extern "C" fn(*const u8, usize);

struct Object {
    name: String,
    pick: Pick,
    items: Vec<Item>,
}

static PLUGINS: Mutex<Vec<Object>> = Mutex::new(vec![]);
static MOUNTED: Mutex<Vec<String>> = Mutex::new(vec![]);
static HOST: Host = Host { version: VERSION, alloc: host_alloc, free: host_free, call: host_call };

/// The plugin psboot is in, and whether one of its items was picked.
struct In {
    k: usize,
    picked: bool,
    busy: Option<ui::Busy>,
}

thread_local! {
    static IN: RefCell<Option<In>> = const { RefCell::new(None) };
}

unsafe extern "C" fn host_alloc(n: usize, align: usize) -> *mut u8 {
    Layout::from_size_align(n.max(1), align).map_or(std::ptr::null_mut(), |l| unsafe { alloc(l) })
}

unsafe extern "C" fn host_free(p: *mut u8, n: usize, align: usize) {
    if let Ok(l) = Layout::from_size_align(n.max(1), align) {
        unsafe { dealloc(p, l) }
    }
}

unsafe extern "C" fn host_call(p: *const u8, n: usize, len: *mut usize) -> *mut u8 {
    let line = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(p, n) }).into_owned();
    let Some(m) = FromPlugin::parse(&line) else {
        log!("a plugin said: {line}");
        return std::ptr::null_mut();
    };
    let answer = answer(m).line();
    let out = unsafe { host_alloc(answer.len(), 1) };
    if !out.is_null() {
        unsafe {
            std::ptr::copy_nonoverlapping(answer.as_ptr(), out, answer.len());
            *len = answer.len();
        }
    }
    out
}

/// What psboot exports to plugins, besides [`Host`]: what core and alloc call for.
fn export(name: &str) -> Option<usize> {
    unsafe extern "C" fn never() -> ! {
        std::process::abort()
    }
    Some(match name {
        "memcpy" => libc::memcpy as *const () as usize,
        "memmove" => libc::memmove as *const () as usize,
        "memset" => libc::memset as *const () as usize,
        "memcmp" | "bcmp" => libc::memcmp as *const () as usize,
        "strlen" => libc::strlen as *const () as usize,
        // core's prebuilt landing pads name these; a plugin never unwinds.
        "_Unwind_Resume" | "rust_eh_personality" => never as *const () as usize,
        _ => return None,
    })
}

pub struct Files {
    new: AtomicBool,
}

pub static FILES: Files = Files { new: AtomicBool::new(false) };

impl crate::Plugin for Files {
    fn name(&self) -> &'static str {
        "plugins"
    }

    fn has_modules(&self, group: &str) -> bool {
        psboot_psb::has(group)
    }

    /// The ones no device asks for, such as Bluetooth HID.
    fn load_modules(&self, group: &str) -> Vec<String> {
        modules::modprobe(&psboot_psb::modules(group));
        vec![]
    }

    fn scanning(&self, dev: &Path, root: &Path) {
        let dirs: Vec<PathBuf> = home::on(dev, root).iter().map(|d| root.join(d)).collect();
        if !psboot_psb::load(&dirs).is_empty() {
            self.new.store(true, Ordering::Relaxed);
        }
    }

    fn scanned(&self, roots: &[Root]) {
        if self.new.swap(false, Ordering::Relaxed) {
            // Drivers from a .psb (Wi-Fi's) ask for their firmware as they load.
            firmware::from(&roots.iter().map(|r| r.dev.clone()).collect::<Vec<_>>());
            modules::coldplug();
        }
    }

    fn start(&self) {
        start();
    }

    fn items(&self, place: Place) -> Vec<ui::Item> {
        if place == Place::Advanced { items().iter().map(|(_, i)| ui_item(i)).collect() } else { vec![] }
    }

    /// Shows what the plugin asks for until it returns, boots what it hands over.
    fn picked(&self, _place: Place, n: usize) -> Picked {
        if let Some((k, item)) = items().get(n)
            && let Some(f) = PLUGINS.lock().unwrap().get(*k).map(|p| p.pick)
        {
            inside(*k, true, || unsafe { f(item.id.as_ptr(), item.id.len()) });
        }
        Picked::Nothing
    }

    /// Unmounts what plugins mounted.
    fn stop(&self) {
        let Ok(mut mounted) = MOUNTED.lock() else { return };
        for at in mounted.drain(..).rev() {
            if let Ok(c) = CString::new(at) {
                disk::umount(&c);
            }
        }
    }
}

/// Loads the shared objects in DIR that are not loaded yet.
fn start() {
    let mut files: Vec<PathBuf> =
        fs::read_dir(Path::new("/").join(DIR)).into_iter().flatten().flatten().map(|e| e.path()).collect();
    files.sort();
    for f in files {
        let name = f.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        if PLUGINS.lock().unwrap().iter().any(|p| p.name == name) {
            continue;
        }
        let loaded = fs::read(&f).and_then(|b| so::load(&b, &export));
        let found = loaded.map(|o| (o.symbol("psboot_plugin_start"), o.symbol("psboot_plugin_pick")));
        let (start, pick) = match found {
            Ok((Some(s), Some(p))) => unsafe {
                (std::mem::transmute::<usize, Start>(s), std::mem::transmute::<usize, Pick>(p))
            },
            Ok(_) => {
                log!("plugin {name}.so: not a psboot plugin");
                continue;
            }
            Err(e) => {
                log!("plugin {name}.so: {e}");
                continue;
            }
        };
        let k = {
            let mut list = PLUGINS.lock().unwrap();
            list.push(Object { name: name.clone(), pick, items: vec![] });
            list.len() - 1
        };
        let v = inside(k, false, || unsafe { start(&HOST) });
        if v != VERSION {
            log!("plugin {name}.so: made for psboot's plugin version {v}, not {VERSION}");
            PLUGINS.lock().unwrap()[k].items.clear();
            continue;
        }
        log!("plugin {name}.so");
    }
}

/// Runs `f` as plugin `k`.
fn inside<T>(k: usize, picked: bool, f: impl FnOnce() -> T) -> T {
    IN.with(|i| *i.borrow_mut() = Some(In { k, picked, busy: None }));
    let r = f();
    IN.with(|i| *i.borrow_mut() = None);
    r
}

/// The plugins' items for the Advanced menu, by plugin.
fn items() -> Vec<(usize, Item)> {
    let list = PLUGINS.lock().unwrap();
    let all = list.iter().enumerate().flat_map(|(k, p)| p.items.iter().map(move |i| (k, i)));
    all.filter(|(_, i)| i.place == "advanced").map(|(k, i)| (k, i.clone())).collect()
}

fn ui_item(i: &Item) -> ui::Item {
    let icon = if i.icon.is_empty() { "file" } else { &i.icon };
    ui::Item {
        title: i.title.clone(),
        root: i.sub.clone(),
        look: ui::Look::system(icon, &i.title, COLOR),
        off: i.off,
        ..Default::default()
    }
}

fn answer(m: FromPlugin) -> ToPlugin {
    let busy = matches!(m, FromPlugin::Busy { .. });
    let (k, picked) = IN.with(|i| {
        let mut i = i.borrow_mut();
        let i = i.as_mut().expect("a plugin called outside of psboot's calls");
        if !busy && !matches!(m, FromPlugin::Log(_) | FromPlugin::Item(_)) {
            i.busy = None;
        }
        (i.k, i.picked)
    });
    if !picked {
        // Loading: only its items.
        return match m {
            FromPlugin::Item(i) => {
                note(k, i);
                ToPlugin::Ok
            }
            FromPlugin::Log(t) => {
                log!("{t}");
                ToPlugin::Ok
            }
            _ => ToPlugin::Error("not while psboot loads plugins".into()),
        };
    }
    let title = title();
    match m {
        FromPlugin::Item(i) => {
            note(k, i);
            ToPlugin::Ok
        }
        FromPlugin::Log(t) => {
            log!("{t}");
            ToPlugin::Ok
        }
        FromPlugin::Panic(t) => {
            log!("a plugin panicked: {t}");
            std::process::exit(1);
        }
        FromPlugin::Choose { head, items, default } => {
            log!("{head}");
            let shown: Vec<ui::Item> = items.iter().map(ui_item).collect();
            if shown.is_empty() {
                return ToPlugin::Back;
            }
            let d = default.min(shown.len() - 1);
            match ui::choose(&head, &shown, &Vec::new, d, None, &Vec::new, true) {
                ui::Choice::Boot(i) => ToPlugin::Chose(i),
                _ => ToPlugin::Back,
            }
        }
        FromPlugin::Ask { label, note, text, secret } => {
            log!("{label}?");
            let typed = match (secret, text.is_empty()) {
                (true, _) => ui::ask(title, &label, &note),
                (false, true) => ui::ask_text(title, &label, &note),
                (false, false) => ui::edit(title, &label, &note, &text),
            };
            typed.map_or(ToPlugin::Back, ToPlugin::Typed)
        }
        FromPlugin::Busy { text, note } => {
            let b = ui::busy(title, &text, &note);
            IN.with(|i| i.borrow_mut().as_mut().map(|i| i.busy = Some(b)));
            ToPlugin::Ok
        }
        FromPlugin::Tell { label, note } => {
            ui::tell(title, &label, &note);
            ToPlugin::Ok
        }
        FromPlugin::Show { head, text } => {
            ui::show(title, &head, &text);
            ToPlugin::Ok
        }
        FromPlugin::Disks => ToPlugin::Disks(disks()),
        FromPlugin::Mount(dev) => mount(&dev).map_or_else(ToPlugin::Error, ToPlugin::Text),
        FromPlugin::Uki(path) => match uki::info(Path::new(&path)) {
            Ok(i) => ToPlugin::Text(i.cmdline),
            Err(e) => ToPlugin::Error(e.to_string()),
        },
        FromPlugin::Boot { title: what, kernel, initrd, cmdline, root } => {
            ToPlugin::Error(boot(what, &kernel, &initrd, &cmdline, &root))
        }
    }
}

fn note(k: usize, i: Item) {
    if let Some(p) = PLUGINS.lock().unwrap().get_mut(k) {
        match p.items.iter_mut().find(|x| x.id == i.id) {
            Some(x) => *x = i,
            None => p.items.push(i),
        }
    }
}

fn disks() -> Vec<Disk> {
    let found = Sysfs.devices().into_iter().filter_map(|d| probe(&d).map(|f| (d, f)));
    found.map(|(d, f)| Disk { dev: d.display().to_string(), label: f.label, kind: f.kind.into() }).collect()
}

/// Mounts `dev` read-only under MOUNTS, once.
fn mount(dev: &str) -> Result<String, String> {
    let dev = Path::new(dev);
    if !disks().iter().any(|d| Path::new(&d.dev) == dev) {
        return Err(format!("{}: no file system", dev.display()));
    }
    let at = format!("{MOUNTS}/{}", dev.file_name().unwrap_or_default().to_string_lossy());
    let mut mounted = MOUNTED.lock().unwrap();
    if !mounted.contains(&at) {
        fs::create_dir_all(&at).map_err(|e| e.to_string())?;
        disk::peek_at(dev, &at, true).map_err(|e| e.to_string())?;
        mounted.push(at.clone());
    }
    Ok(at)
}

/// Kexecs what a plugin handed over; returns why not.
fn boot(title: String, kernel: &str, initrd: &str, cmdline: &str, root: &str) -> String {
    if kexec::locked_down() {
        return "Secure Boot: only the menu's entries boot".into();
    }
    let given = PathBuf::from(kernel);
    if !given.is_file() {
        return format!("{kernel}: no such file");
    }
    let files = if uki::info(&given).is_ok() {
        uki::split(&given, Path::new("/tmp/psboot-plugin")).map_err(|e| format!("{kernel}: {e}"))
    } else if initrd.is_empty() {
        // kexec takes an empty cpio for none.
        let none = PathBuf::from("/tmp/psboot-no-initrd");
        fs::write(&none, cpio::EMPTY).map(|_| (given.clone(), none)).map_err(|e| e.to_string())
    } else {
        Ok((given.clone(), PathBuf::from(initrd)))
    };
    let (kernel, initrd) = match files {
        Ok(f) => f,
        Err(e) => return e,
    };
    let options = cmdline.split_whitespace().map(String::from).collect();
    let (dev, spec) = (root.into(), root.into());
    launch(Boot { dev, spec, id: String::new(), title, kernel, initrd, options, extra: vec![], file: given })
}
