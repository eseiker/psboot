//! psboot's plugins: shared objects in plugins (.psb), under `usr/lib/psboot/plugins/<name>.so`, that psboot loads
//! into itself as GRUB loads its modules. A plugin is `no_std`: what it needs from psboot, it asks for through
//! [`Host::call`] in JSON. psboot draws everything; a plugin offers items and, once one is picked, asks psboot to
//! show lists and prompts, until it returns or asks for a boot. [`plugin!`] makes one.
#![no_std]
extern crate alloc;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use psboot_json::{Json, quote};

/// Where plugins are, under the initramfs' root.
pub const DIR: &str = "usr/lib/psboot/plugins";

/// Raised when [`Host`] changes.
pub const VERSION: u32 = 1;

/// What psboot hands a plugin as it starts it.
#[repr(C)]
pub struct Host {
    pub version: u32,
    pub alloc: unsafe extern "C" fn(usize, usize) -> *mut u8,
    pub free: unsafe extern "C" fn(*mut u8, usize, usize),
    /// A [`FromPlugin`] line; its [`ToPlugin`] answer, allocated by `alloc` with align 1, its length in the last
    /// argument.
    pub call: unsafe extern "C" fn(*const u8, usize, *mut usize) -> *mut u8,
}

/// Something to pick: in a plugin's [`Item`]s, or in a list it shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    pub id: String,
    /// "advanced" (in the Advanced menu), "entries" (after the boot entries) or "corner" (a small icon).
    pub place: String,
    pub title: String,
    /// The line under the title.
    pub sub: String,
    /// A theme's icon id ("folder", "disk", "wifi"...).
    pub icon: String,
    /// Grey.
    pub off: bool,
}

/// A disk psboot found a file system on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Disk {
    pub dev: String,
    pub label: String,
    /// "ext4", "vfat"...
    pub kind: String,
}

/// psboot's answers.
#[derive(Debug, PartialEq)]
pub enum ToPlugin {
    /// Item n of the list shown.
    Chose(usize),
    Typed(String),
    /// Esc on a list or prompt.
    Back,
    Ok,
    Error(String),
    Disks(Vec<Disk>),
    /// Where a disk was mounted, a UKI's cmdline.
    Text(String),
}

/// What a plugin says.
#[derive(Debug, PartialEq)]
pub enum FromPlugin {
    /// Its item, new or changed (by id).
    Item(Item),
    /// A list to pick one of; answered by Chose or Back.
    Choose {
        head: String,
        items: Vec<Item>,
        default: usize,
    },
    /// Text to type, starting as `text`; `secret` shows dots. Answered by Typed or Back.
    Ask {
        label: String,
        note: String,
        text: String,
        secret: bool,
    },
    /// Shown until the next message.
    Busy {
        text: String,
        note: String,
    },
    /// Shown until a key; answered by Ok.
    Tell {
        label: String,
        note: String,
    },
    /// Text to read; answered by Ok.
    Show {
        head: String,
        text: String,
    },
    /// The disks with a file system.
    Disks,
    /// Mounts a disk read-only (unmounted as psboot ends); answered by Text or Error.
    Mount(String),
    /// A UKI's cmdline; answered by Text or Error.
    Uki(String),
    /// Boot this; answered by Error when it cannot.
    Boot {
        title: String,
        kernel: String,
        initrd: String,
        cmdline: String,
        root: String,
    },
    Log(String),
    /// The plugin panicked: psboot ends.
    Panic(String),
}

fn fields(pairs: &[(&str, String)]) -> String {
    let v: Vec<String> = pairs.iter().map(|(k, v)| format!("{}:{v}", quote(k))).collect();
    format!("{{{}}}", v.join(","))
}

fn q(s: &str) -> String {
    quote(s)
}

impl Item {
    fn json(&self) -> String {
        let mut f = vec![("id", q(&self.id)), ("title", q(&self.title))];
        for (k, v) in [("place", &self.place), ("sub", &self.sub), ("icon", &self.icon)] {
            if !v.is_empty() {
                f.push((k, q(v)));
            }
        }
        if self.off {
            f.push(("off", "true".into()));
        }
        fields(&f)
    }

    fn from(j: &Json) -> Item {
        let s = |k| j.str(k).unwrap_or_default().to_string();
        Item {
            id: s("id"),
            place: s("place"),
            title: s("title"),
            sub: s("sub"),
            icon: s("icon"),
            off: j.get("off") == Some(&Json::Bool(true)),
        }
    }
}

fn str_of(j: &Json, k: &str) -> String {
    j.str(k).unwrap_or_default().to_string()
}

impl Disk {
    fn json(&self) -> String {
        fields(&[("dev", q(&self.dev)), ("label", q(&self.label)), ("kind", q(&self.kind))])
    }
}

impl ToPlugin {
    pub fn line(&self) -> String {
        match self {
            ToPlugin::Chose(n) => fields(&[("chose", n.to_string())]),
            ToPlugin::Typed(t) => fields(&[("typed", q(t))]),
            ToPlugin::Back => fields(&[("back", "true".into())]),
            ToPlugin::Ok => fields(&[("ok", "true".into())]),
            ToPlugin::Error(e) => fields(&[("error", q(e))]),
            ToPlugin::Disks(d) => {
                let list: Vec<String> = d.iter().map(Disk::json).collect();
                fields(&[("disks", format!("[{}]", list.join(",")))])
            }
            ToPlugin::Text(t) => fields(&[("text", q(t))]),
        }
    }

    pub fn parse(line: &str) -> Option<ToPlugin> {
        let j = Json::parse(line)?;
        Some(if let Some(n) = j.num("chose") {
            ToPlugin::Chose(n as usize)
        } else if let Some(t) = j.str("typed") {
            ToPlugin::Typed(t.into())
        } else if let Some(e) = j.str("error") {
            ToPlugin::Error(e.into())
        } else if let Some(t) = j.str("text") {
            ToPlugin::Text(t.into())
        } else if j.get("disks").is_some() {
            let d = |v: &Json| Disk { dev: str_of(v, "dev"), label: str_of(v, "label"), kind: str_of(v, "kind") };
            ToPlugin::Disks(j.list("disks").iter().map(d).collect())
        } else if j.get("back").is_some() {
            ToPlugin::Back
        } else if j.get("ok").is_some() {
            ToPlugin::Ok
        } else {
            return None;
        })
    }
}

impl FromPlugin {
    pub fn line(&self) -> String {
        match self {
            FromPlugin::Item(i) => fields(&[("item", i.json())]),
            FromPlugin::Disks => fields(&[("disks", "true".into())]),
            FromPlugin::Mount(d) => fields(&[("mount", q(d))]),
            FromPlugin::Uki(p) => fields(&[("uki", q(p))]),
            FromPlugin::Panic(t) => fields(&[("panic", q(t))]),
            FromPlugin::Choose { head, items, default } => {
                let list: Vec<String> = items.iter().map(Item::json).collect();
                let c = fields(&[
                    ("head", q(head)),
                    ("items", format!("[{}]", list.join(","))),
                    ("default", default.to_string()),
                ]);
                fields(&[("choose", c)])
            }
            FromPlugin::Ask { label, note, text, secret } => {
                let a = fields(&[
                    ("label", q(label)),
                    ("note", q(note)),
                    ("text", q(text)),
                    ("secret", secret.to_string()),
                ]);
                fields(&[("ask", a)])
            }
            FromPlugin::Busy { text, note } => fields(&[("busy", fields(&[("text", q(text)), ("note", q(note))]))]),
            FromPlugin::Tell { label, note } => fields(&[("tell", fields(&[("label", q(label)), ("note", q(note))]))]),
            FromPlugin::Show { head, text } => fields(&[("show", fields(&[("head", q(head)), ("text", q(text))]))]),
            FromPlugin::Boot { title, kernel, initrd, cmdline, root } => {
                let b = fields(&[
                    ("title", q(title)),
                    ("kernel", q(kernel)),
                    ("initrd", q(initrd)),
                    ("cmdline", q(cmdline)),
                    ("root", q(root)),
                ]);
                fields(&[("boot", b)])
            }
            FromPlugin::Log(t) => fields(&[("log", q(t))]),
        }
    }

    pub fn parse(line: &str) -> Option<FromPlugin> {
        let j = Json::parse(line)?;
        let Json::Obj(m) = &j else { return None };
        let (k, v) = m.iter().next()?;
        let s = |k| str_of(v, k);
        let text = || match v {
            Json::Str(t) => t.clone(),
            _ => String::new(),
        };
        Some(match k.as_str() {
            "item" => FromPlugin::Item(Item::from(v)),
            "disks" => FromPlugin::Disks,
            "mount" => FromPlugin::Mount(text()),
            "uki" => FromPlugin::Uki(text()),
            "panic" => FromPlugin::Panic(text()),
            "choose" => FromPlugin::Choose {
                head: s("head"),
                items: v.list("items").iter().map(Item::from).collect(),
                default: v.num("default").unwrap_or(0.0) as usize,
            },
            "ask" => FromPlugin::Ask {
                label: s("label"),
                note: s("note"),
                text: s("text"),
                secret: v.get("secret") == Some(&Json::Bool(true)),
            },
            "busy" => FromPlugin::Busy { text: s("text"), note: s("note") },
            "tell" => FromPlugin::Tell { label: s("label"), note: s("note") },
            "show" => FromPlugin::Show { head: s("head"), text: s("text") },
            "boot" => FromPlugin::Boot {
                title: s("title"),
                kernel: s("kernel"),
                initrd: s("initrd"),
                cmdline: s("cmdline"),
                root: s("root"),
            },
            "log" => FromPlugin::Log(text()),
            _ => return None,
        })
    }
}

static mut HOST: *const Host = core::ptr::null();

/// Keeps psboot's [`Host`]; [`plugin!`] does.
///
/// # Safety
/// `h` lives as long as the plugin.
pub unsafe fn set_host(h: *const Host) {
    unsafe { HOST = h };
}

fn host() -> &'static Host {
    unsafe { &*HOST }
}

/// Asks psboot; its answer, None when it makes no sense.
pub fn call(m: &FromPlugin) -> Option<ToPlugin> {
    let line = m.line();
    let mut n = 0;
    let h = host();
    let p = unsafe { (h.call)(line.as_ptr(), line.len(), &mut n) };
    if p.is_null() {
        return None;
    }
    let answer = core::str::from_utf8(unsafe { core::slice::from_raw_parts(p, n) }).ok().and_then(ToPlugin::parse);
    unsafe { (h.free)(p, n, 1) };
    answer
}

/// Adds or changes (by id) one of its items.
pub fn item(i: Item) {
    call(&FromPlugin::Item(i));
}

/// The item picked, None for Esc.
pub fn choose(head: &str, items: Vec<Item>, default: usize) -> Option<usize> {
    match call(&FromPlugin::Choose { head: head.into(), items, default })? {
        ToPlugin::Chose(n) => Some(n),
        _ => None,
    }
}

/// The text typed, starting as `text`; None for Esc.
pub fn ask(label: &str, note: &str, text: &str) -> Option<String> {
    let ask = FromPlugin::Ask { label: label.into(), note: note.into(), text: text.into(), secret: false };
    match call(&ask)? {
        ToPlugin::Typed(t) => Some(t),
        _ => None,
    }
}

pub fn tell(label: &str, note: &str) {
    call(&FromPlugin::Tell { label: label.into(), note: note.into() });
}

/// Shown until the next call.
pub fn busy(text: &str) {
    call(&FromPlugin::Busy { text: text.into(), note: String::new() });
}

pub fn log(text: &str) {
    call(&FromPlugin::Log(text.into()));
}

pub fn disks() -> Vec<Disk> {
    match call(&FromPlugin::Disks) {
        Some(ToPlugin::Disks(d)) => d,
        _ => vec![],
    }
}

fn text(m: FromPlugin) -> Result<String, String> {
    match call(&m) {
        Some(ToPlugin::Text(t)) => Ok(t),
        Some(ToPlugin::Error(e)) => Err(e),
        _ => Err("psboot did not answer".into()),
    }
}

/// Where `dev` is mounted, read-only.
pub fn mount(dev: &str) -> Result<String, String> {
    text(FromPlugin::Mount(dev.into()))
}

/// The cmdline of the UKI `path`; an error when it is none.
pub fn uki(path: &str) -> Result<String, String> {
    text(FromPlugin::Uki(path.into()))
}

/// Asks psboot to boot; returns why it did not.
pub fn boot(title: &str, kernel: &str, initrd: &str, cmdline: &str, root: &str) -> String {
    let b = FromPlugin::Boot {
        title: title.into(),
        kernel: kernel.into(),
        initrd: initrd.into(),
        cmdline: cmdline.into(),
        root: root.into(),
    };
    match call(&b) {
        Some(ToPlugin::Error(e)) => e,
        _ => "psboot did not boot it".into(),
    }
}

/// A plugin's allocator: psboot's.
pub struct Alloc;

unsafe impl GlobalAlloc for Alloc {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        unsafe { (host().alloc)(l.size(), l.align()) }
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { (host().free)(p, l.size(), l.align()) }
    }
}

/// A plugin's panic: psboot logs it and ends.
pub fn panicked(i: &core::panic::PanicInfo) -> ! {
    // psboot ends on it.
    call(&FromPlugin::Panic(format!("{i}")));
    loop {
        core::hint::spin_loop()
    }
}

/// The plugin's entry points: `$start()` as psboot loads it (it adds its items), `$pick(id)` once one of its items
/// is picked (it returns to go back to the menu); its allocator and panic handler.
#[macro_export]
macro_rules! plugin {
    ($start:path, $pick:path) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn psboot_plugin_start(h: *const $crate::Host) -> u32 {
            unsafe { $crate::set_host(h) };
            $start();
            $crate::VERSION
        }

        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn psboot_plugin_pick(id: *const u8, n: usize) {
            let id = unsafe { core::slice::from_raw_parts(id, n) };
            $pick(core::str::from_utf8(id).unwrap_or_default())
        }

        #[cfg(not(test))]
        #[global_allocator]
        static ALLOC: $crate::Alloc = $crate::Alloc;

        #[cfg(not(test))]
        #[panic_handler]
        fn panic(i: &core::panic::PanicInfo) -> ! {
            $crate::panicked(i)
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn round_trips() {
        let item =
            Item { id: "a".into(), place: "advanced".into(), title: "Browse \"files\"".into(), ..Default::default() };
        let from = [
            FromPlugin::Item(item.clone()),
            FromPlugin::Disks,
            FromPlugin::Mount("/dev/vda1".into()),
            FromPlugin::Uki("/a b.efi".into()),
            FromPlugin::Panic("at x".into()),
            FromPlugin::Choose { head: "kroot: /".into(), items: vec![item.clone(), Item::default()], default: 1 },
            FromPlugin::Ask { label: "Arguments".into(), note: String::new(), text: "quiet".into(), secret: true },
            FromPlugin::Busy { text: "x".into(), note: "y".into() },
            FromPlugin::Tell { label: "x".into(), note: String::new() },
            FromPlugin::Show { head: "h".into(), text: "a\nb".into() },
            FromPlugin::Boot {
                title: "t".into(),
                kernel: "/k".into(),
                initrd: String::new(),
                cmdline: "c=1".into(),
                root: "/dev/vda".into(),
            },
            FromPlugin::Log("hi".into()),
        ];
        for m in from {
            assert_eq!(FromPlugin::parse(&m.line()), Some(m));
        }
        let to = [
            ToPlugin::Chose(3),
            ToPlugin::Typed("a b".into()),
            ToPlugin::Back,
            ToPlugin::Ok,
            ToPlugin::Error("no".into()),
            ToPlugin::Disks(vec![Disk { dev: "/dev/vda".into(), label: "a".into(), kind: "ext4".into() }]),
            ToPlugin::Text("/run/x".into()),
        ];
        for m in to {
            assert_eq!(ToPlugin::parse(&m.line()), Some(m));
        }
        assert_eq!(FromPlugin::parse("{\"what\":1}"), None);
    }
}
