//! Plugins in `.psb` files ([`psboot_psb`]) from psboot's directory: drivers and firmware, and shared objects
//! ([`psboot_plugin`]) loaded into psboot that get its hooks, show what they ask for and hand over what to boot.
use crate::{Boot, Picked, Place, Root, launch, log, title, ui};
use crate::{scratch, so};
use psboot_blk::probe::probe;
use psboot_blk::root::{Disks, Sysfs};
use psboot_core::{disk, firmware, home, modules, uki};
#[cfg(feature = "net")]
use psboot_net::http;
use psboot_plugin::{self as abi, Answer, DIR, Disk, FromPlugin, Hook, Host, Item, ToPlugin, VERSION};
use std::alloc::{Layout, alloc, dealloc};
use std::cell::RefCell;
use std::ffi::CString;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};

type Start = unsafe extern "C" fn(*const Host) -> u32;
type HookFn = unsafe extern "C" fn(*const u8, usize, *mut usize) -> *mut u8;

struct Object {
    name: String,
    hook: HookFn,
}

static PLUGINS: Mutex<Vec<Object>> = Mutex::new(vec![]);
/// The disks are scanned: every .psb's plugins are loaded.
static SCANNED: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());
/// How long a fetch waits for that.
#[cfg(feature = "net")]
const SCAN_WAIT: std::time::Duration = std::time::Duration::from_secs(60);
/// The items shown last, by place: their plugin and id.
static SHOWN: Mutex<Vec<(Place, usize, String)>> = Mutex::new(vec![]);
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

static STACK_GUARD: OnceLock<usize> = OnceLock::new();

/// A canary for code built with a stack protector; its low byte 0, as glibc's, ends a string overflow.
fn stack_guard() -> &'static usize {
    STACK_GUARD.get_or_init(|| {
        let mut b = [0u8; 8];
        if fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
            log!("no /dev/urandom: the plugins' stack guard is the clock's");
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            b = (now.as_nanos() as u64).to_le_bytes();
        }
        u64::from_le_bytes(b) as usize & !0xff
    })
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
        // getrandom's; ring's on arm64; C code built with a stack protector.
        "syscall" => libc::syscall as *const () as usize,
        "__errno_location" => libc::__errno_location as *const () as usize,
        "getauxval" => libc::getauxval as *const () as usize,
        "__stack_chk_fail" => never as *const () as usize,
        "__stack_chk_guard" => stack_guard() as *const usize as usize,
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

    fn early(&self, _o: &crate::Opts) {
        load();
    }

    fn scanning(&self, dev: &Path, root: &Path) {
        let dirs: Vec<PathBuf> = home::on(dev, root).map(|d| root.join(d)).into_iter().collect();
        if !psboot_psb::load(&dirs).is_empty() {
            self.new.store(true, Ordering::Relaxed);
        }
        let (dev, root) = (dev.display().to_string(), root.display().to_string());
        all(|| Hook::Scanning { dev: dev.clone(), root: root.clone() });
    }

    fn scanned(&self, roots: &[Root]) {
        if self.new.swap(false, Ordering::Relaxed) {
            // Drivers from a .psb (Wi-Fi's) ask for their firmware as they load.
            firmware::from(&roots.iter().map(|r| r.dev.clone()).collect::<Vec<_>>());
            modules::coldplug();
            load();
        }
        all(|| Hook::Scanned(roots.iter().map(info).collect()));
        *SCANNED.0.lock().unwrap() = true;
        SCANNED.1.notify_all();
    }

    fn roots(&self) -> Vec<Root> {
        all(|| Hook::Roots).into_iter().flat_map(|(_, a)| roots(a)).collect()
    }

    fn arguments(&self, roots: &[Root]) -> Vec<String> {
        let words = all(|| Hook::Arguments(roots.iter().map(info).collect())).into_iter();
        words.flat_map(|(_, a)| if let Answer::Words(w) = a { w } else { vec![] }).collect()
    }

    fn start(&self) {
        all(|| Hook::Start);
    }

    fn items(&self, place: Place) -> Vec<ui::Item> {
        let mut shown = SHOWN.lock().unwrap();
        shown.retain(|s| s.0 != place);
        let Some(at) = abi_place(place) else { return vec![] };
        let mut list = vec![];
        for (k, a) in all(|| Hook::Items(at)) {
            for i in if let Answer::Items(i) = a { i } else { vec![] } {
                list.push(ui_item(&i));
                shown.push((place, k, i.id));
            }
        }
        list
    }

    /// Shows what the plugin asks for until it returns, boots what it hands over.
    fn picked(&self, place: Place, n: usize) -> Picked {
        let Some((_, k, id)) = SHOWN.lock().unwrap().iter().filter(|s| s.0 == place).nth(n).cloned() else {
            return Picked::Nothing;
        };
        let Some(at) = abi_place(place) else { return Picked::Nothing };
        match call(k, true, Hook::Picked(at, id)) {
            Answer::Roots(r) => Picked::Roots(roots(Answer::Roots(r))),
            Answer::Rescan => Picked::Rescan,
            _ => Picked::Nothing,
        }
    }

    fn prepare(&self, b: &mut Boot) {
        let n = PLUGINS.lock().unwrap().len();
        for k in 0..n {
            let given = abi::Boot {
                dev: b.dev.display().to_string(),
                spec: b.spec.clone(),
                id: b.id.clone(),
                title: b.title.clone(),
                kernel: b.kernel.display().to_string(),
                initrd: b.initrd.display().to_string(),
                options: b.options.clone(),
                extra: b.extra.clone(),
            };
            if let Answer::Boot(c) = call(k, false, Hook::Prepare(given)) {
                (b.kernel, b.initrd, b.options, b.extra) = (c.kernel.into(), c.initrd.into(), c.options, c.extra);
            }
        }
    }

    /// Unmounts what plugins mounted.
    fn stop(&self) {
        all(|| Hook::Stop);
        let Ok(mut mounted) = MOUNTED.lock() else { return };
        for at in mounted.drain(..).rev() {
            if let Ok(c) = CString::new(at) {
                disk::umount(&c);
            }
        }
    }
}

/// Loads the shared objects in DIR that are not loaded yet.
fn load() {
    let mut files: Vec<PathBuf> =
        fs::read_dir(Path::new("/").join(DIR)).into_iter().flatten().flatten().map(|e| e.path()).collect();
    files.sort();
    for f in files {
        let name = f.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        if PLUGINS.lock().unwrap().iter().any(|p| p.name == name) {
            continue;
        }
        let loaded = fs::read(&f).and_then(|b| so::load(&b, &export));
        let found = loaded.map(|o| (o.symbol("psboot_plugin_start"), o.symbol("psboot_plugin_hook")));
        let (start, hook) = match found {
            Ok((Some(s), Some(h))) => unsafe {
                (std::mem::transmute::<usize, Start>(s), std::mem::transmute::<usize, HookFn>(h))
            },
            Ok(_) => {
                log!("plugin {name}.so: not a psboot plugin of version {VERSION}");
                continue;
            }
            Err(e) => {
                log!("plugin {name}.so: {e}");
                continue;
            }
        };
        let k = PLUGINS.lock().unwrap().len();
        let v = inside(k, false, || unsafe { start(&HOST) });
        if v != VERSION {
            log!("plugin {name}.so: made for psboot's plugin version {v}, not {VERSION}");
            continue;
        }
        PLUGINS.lock().unwrap().push(Object { name: name.clone(), hook });
        log!("plugin {name}.so");
        call(k, false, Hook::Early);
    }
}

/// Calls the hook of plugin `k`; `picked`: it may show things.
fn call(k: usize, picked: bool, h: Hook) -> Answer {
    let Some(f) = PLUGINS.lock().unwrap().get(k).map(|p| p.hook) else { return Answer::Done };
    let line = h.line();
    inside(k, picked, || {
        let mut n = 0;
        let p = unsafe { f(line.as_ptr(), line.len(), &mut n) };
        if p.is_null() {
            return Answer::Done;
        }
        let a = std::str::from_utf8(unsafe { std::slice::from_raw_parts(p, n) }).ok().and_then(Answer::parse);
        unsafe { host_free(p, n, 1) };
        a.unwrap_or(Answer::Done)
    })
}

/// `url` into `to` by the plugin that takes it, `max` bytes at most: its size, None when none does. Waits for the
/// plugins of .psb files first.
#[cfg(feature = "net")]
pub fn get(url: &str, to: &Path, max: u64, headers: &[String]) -> Option<std::io::Result<u64>> {
    use std::io::Error;
    drop(SCANNED.1.wait_timeout_while(SCANNED.0.lock().unwrap(), SCAN_WAIT, |scanned| !*scanned));
    let n = PLUGINS.lock().unwrap().len();
    (0..n).find_map(|k| {
        let to = to.display().to_string();
        match call(k, false, Hook::Get { url: url.into(), to, max, headers: headers.to_vec() }) {
            Answer::Size(n) => Some(Ok(n)),
            Answer::Error(e) => Some(Err(Error::other(e))),
            Answer::Status(s) => Some(Err(Error::other(http::Status { code: s.code, authenticate: s.authenticate }))),
            _ => None,
        }
    })
}

/// An address typed in the Network menu that is no URL psboot fetches itself, for the first plugin that takes
/// it (`{"address":…}`): None when none does, else what picking it brought.
#[cfg_attr(not(feature = "net"), allow(dead_code))]
pub fn address(text: &str) -> Option<Picked> {
    let n = PLUGINS.lock().unwrap().len();
    (0..n).find_map(|k| match call(k, true, Hook::Address(text.into())) {
        Answer::Roots(r) if r.is_empty() => Some(Picked::Nothing),
        Answer::Roots(r) => Some(Picked::Roots(roots(Answer::Roots(r)))),
        Answer::Rescan => Some(Picked::Rescan),
        _ => None,
    })
}

/// Calls the hook of every plugin, in the order they loaded.
fn all(h: impl Fn() -> Hook) -> Vec<(usize, Answer)> {
    let n = PLUGINS.lock().unwrap().len();
    (0..n).map(|k| (k, call(k, false, h()))).collect()
}

/// A place as plugin files know it: a plugin's own menu by its id, when they have a place of that name.
fn abi_place(p: Place) -> Option<abi::Place> {
    Some(match p {
        Place::Entries => abi::Place::Entries,
        Place::Advanced => abi::Place::Advanced,
        Place::Corner => abi::Place::Corner,
        Place::Power => abi::Place::Power,
        Place::Menu(id) => return abi::Place::from(id),
    })
}

fn info(r: &Root) -> abi::Root {
    abi::Root { dev: r.dev.display().to_string(), spec: r.spec.clone(), name: r.name.clone(), icon: String::new() }
}

/// The roots a plugin added: directories of BLS entries.
fn roots(a: Answer) -> Vec<Root> {
    let Answer::Roots(list) = a else { return vec![] };
    let root = |r: abi::Root| {
        let icon = if r.icon.is_empty() { "disk" } else { &r.icon };
        let found = disk::dir_root(Path::new(&r.dev), &r.name, &ui::Look::system(icon, &r.name, ui::accent::DEVICE));
        found.map(|f| if r.spec.is_empty() { f } else { Root { spec: r.spec.clone(), ..f } })
    };
    list.into_iter().filter_map(root).collect()
}

/// Runs `f` as plugin `k`.
fn inside<T>(k: usize, picked: bool, f: impl FnOnce() -> T) -> T {
    let outer = IN.with(|i| i.borrow_mut().replace(In { k, picked, busy: None }));
    let r = f();
    IN.with(|i| *i.borrow_mut() = outer);
    r
}

fn ui_item(i: &Item) -> ui::Item {
    let icon = if i.icon.is_empty() { "file" } else { &i.icon };
    ui::Item {
        title: i.title.clone(),
        root: i.sub.clone(),
        look: ui::Look::system(icon, &i.title, ui::accent::DEVICE),
        off: i.off,
        // One that systemd-boot has too, by its name there.
        id: Some(&i.id).filter(|id| id.starts_with("auto-")).cloned().unwrap_or_default(),
        ..Default::default()
    }
}

fn answer(m: FromPlugin) -> ToPlugin {
    let Some((k, picked)) = asker(&m) else {
        return ToPlugin::Error("not from a thread psboot did not start".into());
    };
    if on_screen(&m) && !picked {
        return ToPlugin::Error("only once one of its items is picked".into());
    }
    match m {
        FromPlugin::Spawn(id) => {
            std::thread::spawn(move || call(k, false, Hook::Thread(id)));
            ToPlugin::Ok
        }
        FromPlugin::Resolve(host) => resolve(&host),
        FromPlugin::Get { url, to, max, headers } => download(&url, &to, max, &headers),
        FromPlugin::Log(t) => {
            log!("{t}");
            ToPlugin::Ok
        }
        FromPlugin::Panic(t) => {
            log!("a plugin panicked: {t}");
            std::process::exit(1);
        }
        FromPlugin::Choose { head, items, default } => choose(&head, &items, default),
        FromPlugin::Ask { label, note, text, secret } => ask(&label, &note, &text, secret),
        FromPlugin::Busy { text, note } => busy(&text, &note),
        FromPlugin::Tell { label, note } => tell(&label, &note),
        FromPlugin::Show { head, text } => {
            ui::show(title(), &head, &text);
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
        FromPlugin::Restart => ToPlugin::Error(crate::power(crate::Power::Restart)),
        FromPlugin::Open(file) => open(k, file),
    }
}

/// The plugin this thread runs as, and whether one of its items was picked.
fn asker(m: &FromPlugin) -> Option<(usize, bool)> {
    // What is shown stays through a log line or a download.
    let keep = matches!(m, FromPlugin::Busy { .. } | FromPlugin::Get { .. } | FromPlugin::Log(_));
    IN.with(|i| {
        let mut i = i.borrow_mut();
        let i = i.as_mut()?;
        if !keep {
            i.busy = None;
        }
        Some((i.k, i.picked))
    })
}

fn on_screen(m: &FromPlugin) -> bool {
    matches!(
        m,
        FromPlugin::Choose { .. }
            | FromPlugin::Ask { .. }
            | FromPlugin::Busy { .. }
            | FromPlugin::Tell { .. }
            | FromPlugin::Show { .. }
            | FromPlugin::Boot { .. }
            | FromPlugin::Restart
            | FromPlugin::Open(_)
    )
}

fn choose(head: &str, items: &[Item], default: usize) -> ToPlugin {
    log!("{head}");
    let shown: Vec<ui::Item> = items.iter().map(ui_item).collect();
    if shown.is_empty() {
        return ToPlugin::Back;
    }
    let d = default.min(shown.len() - 1);
    match ui::choose(ui::Menu { title: head, entries: &shown, default: d, back: true, ..Default::default() }) {
        ui::Choice::Boot(i) => ToPlugin::Chose(i),
        _ => ToPlugin::Back,
    }
}

fn ask(label: &str, note: &str, text: &str, secret: bool) -> ToPlugin {
    log!("{label}?");
    let typed = match (secret, text.is_empty()) {
        (true, _) => ui::secret(title(), label, note),
        (false, true) => ui::ask(title(), label, note),
        (false, false) => ui::edit(title(), label, note, text),
    };
    typed.map_or(ToPlugin::Back, ToPlugin::Typed)
}

fn busy(text: &str, note: &str) -> ToPlugin {
    IN.with(|i| {
        let mut i = i.borrow_mut();
        let Some(i) = i.as_mut() else { return };
        match &mut i.busy {
            Some(b) => b.say(title(), text, note),
            None => i.busy = Some(ui::busy(title(), text, note)),
        }
    });
    ToPlugin::Ok
}

fn tell(label: &str, note: &str) -> ToPlugin {
    if !note.is_empty() {
        log!("{label}: {note}");
    }
    ui::tell(title(), label, note);
    ToPlugin::Ok
}

/// `file` to the other plugins, until one opens it.
fn open(k: usize, file: String) -> ToPlugin {
    let n = PLUGINS.lock().unwrap().len();
    let took = (0..n)
        .filter(|&o| o != k)
        .any(|o| matches!(call(o, true, Hook::Open(file.clone())), Answer::Roots(_) | Answer::Rescan));
    if took { ToPlugin::Ok } else { ToPlugin::Error("no plugin opens it".into()) }
}

#[cfg(feature = "net")]
fn resolve(host: &str) -> ToPlugin {
    match psboot_net::dns::resolve(host) {
        Ok(a) => ToPlugin::Text(a.to_string()),
        Err(e) => ToPlugin::Error(e.to_string()),
    }
}

#[cfg(not(feature = "net"))]
fn resolve(_: &str) -> ToPlugin {
    ToPlugin::Error("psboot has no network".into())
}

#[cfg(feature = "net")]
fn download(url: &str, to: &str, max: u64, headers: &[String]) -> ToPlugin {
    match crate::network::get(url, Path::new(to), max, headers) {
        Ok(n) => ToPlugin::Text(n.to_string()),
        Err(e) => match http::status(&e) {
            Some(s) => ToPlugin::Status(abi::Status { code: s.code, authenticate: s.authenticate.clone() }),
            None => ToPlugin::Error(e.to_string()),
        },
    }
}

#[cfg(not(feature = "net"))]
fn download(_: &str, _: &str, _: u64, _: &[String]) -> ToPlugin {
    ToPlugin::Error("psboot has no network".into())
}

fn disks() -> Vec<Disk> {
    let found = Sysfs.devices().into_iter().filter_map(|d| probe(&d).map(|f| (d, f)));
    found
        .map(|(d, f)| Disk { dev: d.display().to_string(), label: f.label, kind: f.kind.into(), uuid: f.uuid })
        .collect()
}

/// Mounts `dev` read-only under scratch::PLUGIN_MOUNTS, once; or an image file in a file system mounted there, by a loop device.
fn mount(dev: &str) -> Result<String, String> {
    let image = fs::canonicalize(dev).ok().filter(|p| p.starts_with(scratch::PLUGIN_MOUNTS) && p.is_file());
    // Open until mounted.
    let image = image.map(|i| disk::loop_device(&i).map_err(|e| format!("{dev}: {e}"))).transpose()?;
    let dev = image.as_ref().map_or(Path::new(dev), |(d, _)| d.as_path());
    if image.is_none() && !disks().iter().any(|d| Path::new(&d.dev) == dev) {
        return Err(format!("{}: no file system", dev.display()));
    }
    let at = format!("{}/{}", scratch::PLUGIN_MOUNTS, dev.file_name().unwrap_or_default().to_string_lossy());
    let mut mounted = MOUNTED.lock().unwrap();
    if !mounted.contains(&at) {
        fs::create_dir_all(&at).map_err(|e| e.to_string())?;
        disk::peek_at(dev, &at, true).map_err(|e| e.to_string())?;
        mounted.push(at.clone());
    }
    Ok(at)
}

/// Several initrds one after another, each from a 4-byte boundary, as GRUB puts them.
fn initrds<'a>(files: impl Iterator<Item = &'a str>) -> Result<PathBuf, String> {
    use std::io::Write;
    let to = PathBuf::from(scratch::PLUGIN_INITRD);
    fs::create_dir_all("/tmp").map_err(|e| e.to_string())?;
    let mut out = fs::File::create(&to).map(std::io::BufWriter::new).map_err(|e| e.to_string())?;
    let mut n = 0u64;
    for f in files {
        out.write_all(&[0; 3][..((4 - n % 4) % 4) as usize]).map_err(|e| e.to_string())?;
        n = n.next_multiple_of(4);
        let mut i = fs::File::open(f).map_err(|e| format!("{f}: {e}"))?;
        n += std::io::copy(&mut i, &mut out).map_err(|e| format!("{f}: {e}"))?;
    }
    out.flush().map_err(|e| e.to_string())?;
    Ok(to)
}

/// Kexecs what a plugin handed over; returns why not.
fn boot(title: String, kernel: &str, initrd: &str, cmdline: &str, root: &str) -> String {
    if !crate::policy().typed_boot {
        return crate::typed::REFUSED.into();
    }
    let given = PathBuf::from(kernel);
    if !given.is_file() {
        return format!("{kernel}: no such file");
    }
    let files = if uki::info(&given).is_ok() {
        uki::split(&given, Path::new(scratch::PLUGIN)).map_err(|e| format!("{kernel}: {e}"))
    } else if initrd.is_empty() {
        crate::typed::no_initrd().map(|none| (given.clone(), none))
    } else if initrd.contains('\n') {
        initrds(initrd.lines()).map(|i| (given.clone(), i))
    } else {
        Ok((given.clone(), PathBuf::from(initrd)))
    };
    let (kernel, initrd) = match files {
        Ok(f) => f,
        Err(e) => return e,
    };
    let options = cmdline.split_whitespace().map(String::from).collect();
    let (dev, spec) = (root.into(), root.into());
    let (id, extra, trusted) = (String::new(), vec![], false);
    let stub = crate::stub::Stub::other();
    launch(Boot { dev, spec, id, title, kernel, initrd, options, extra, file: given, trusted, stub })
}

#[cfg(all(test, feature = "net"))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    #[test]
    fn a_refusal_keeps_its_status() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v2/", l.local_addr().unwrap());
        std::thread::spawn(move || {
            let answers = ["401 No\r\nWWW-Authenticate: Bearer realm=\"http://r/token\"\r\n", "404 No\r\n"];
            for (s, a) in l.incoming().zip(answers) {
                let mut s = s.unwrap();
                let mut b = [0u8; 512];
                let _ = s.read(&mut b);
                let _ = s.write_all(format!("HTTP/1.0 {a}\r\n").as_bytes());
            }
        });
        let to = std::env::temp_dir().join(format!("psboot-plugins-{}", std::process::id()));
        let get = || download(&url, to.to_str().unwrap(), 100, &[]);
        let asks = abi::Status { code: 401, authenticate: Some("Bearer realm=\"http://r/token\"".into()) };
        assert_eq!(get(), ToPlugin::Status(asks));
        assert_eq!(get(), ToPlugin::Status(abi::Status { code: 404, authenticate: None }));
        assert!(matches!(download("http://u@h/", to.to_str().unwrap(), 100, &[]), ToPlugin::Error(_)));
    }
}
