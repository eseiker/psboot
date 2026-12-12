//! The ABI of psboot's plugins: no_std shared objects that psboot loads and calls with JSON lines; they ask psboot
//! for what they need through [`Host::call`]. [`plugin!`] makes one.
#![no_std]
extern crate alloc;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use psboot_json::{Json, quote};

/// Where plugins are, under the initramfs' root.
pub const DIR: &str = "usr/lib/psboot/plugins";

/// Raised when [`Host`] or what the lines say changes.
pub const VERSION: u32 = 3;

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
    pub title: String,
    /// The line under the title.
    pub sub: String,
    /// A theme's icon id ("folder", "disk", "wifi"...).
    pub icon: String,
    /// Grey.
    pub off: bool,
}

/// Where in the menu items go.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    /// After the entries.
    Entries,
    Advanced,
    /// Small icons in the corner; asked again each second.
    Corner,
    /// Behind the power icon.
    Power,
    /// In the Network menu, after its entries.
    Network,
}

const PLACES: [(Place, &str); 5] = [
    (Place::Entries, "entries"),
    (Place::Advanced, "advanced"),
    (Place::Corner, "corner"),
    (Place::Power, "power"),
    (Place::Network, "network"),
];

impl Place {
    /// As the hooks name it: "entries", "network"...
    pub fn name(self) -> &'static str {
        PLACES.iter().find(|p| p.0 == self).map_or("", |p| p.1)
    }

    /// The place `s` names.
    pub fn from(s: &str) -> Option<Place> {
        PLACES.iter().find(|p| p.1 == s).map(|p| p.0)
    }
}

/// A root: one psboot found (`dev` its device, `spec` as psboot.root= names it), or one a plugin adds, `dev` a
/// directory of BLS entries (loader/entries/*.conf) and the files they name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Root {
    pub dev: String,
    pub spec: String,
    pub name: String,
    /// A theme's icon id, for one a plugin adds.
    pub icon: String,
}

/// The entry about to boot.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Boot {
    pub dev: String,
    pub spec: String,
    pub id: String,
    pub title: String,
    pub kernel: String,
    pub initrd: String,
    /// The entry's own, as edited in the menu.
    pub options: Vec<String>,
    /// From psboot's command line and the plugins.
    pub extra: Vec<String>,
}

/// What picking an item brought.
#[derive(Debug, PartialEq)]
pub enum Picked {
    Nothing,
    Roots(Vec<Root>),
    /// The disks changed: psboot scans them again.
    Rescan,
}

/// A plugin; every hook defaults to doing nothing. Hooks run on psboot's main thread, [`Plugin::thread`] on its
/// own, [`Plugin::get`] on any.
pub trait Plugin: Sync {
    /// First thing, before the disks are looked for; for one that comes in a plugin file, as psboot loads it.
    fn early(&self) {}
    /// Each file system while the disks are scanned: `dev` mounted on `root`.
    fn scanning(&self, _dev: &str, _root: &str) {}
    fn scanned(&self, _roots: &[Root]) {}
    /// Roots besides the disks'.
    fn roots(&self) -> Vec<Root> {
        vec![]
    }
    /// Kernel arguments for the entry.
    fn arguments(&self, _roots: &[Root]) -> Vec<String> {
        vec![]
    }
    /// The menu is up.
    fn start(&self) {}
    fn items(&self, _place: Place) -> Vec<Item> {
        vec![]
    }
    /// Its item `id` was picked: the only hook that may show anything.
    fn picked(&self, _place: Place, _id: &str) -> Picked {
        Picked::Nothing
    }
    /// The entry is about to load: change it.
    fn prepare(&self, _b: &mut Boot) {}
    /// The kexec is next.
    fn stop(&self) {}
    /// On its own thread, from [`spawn`].
    fn thread(&self, _id: &str) {}
    /// `url` into the file `to` if it takes such URLs (https://): `max` bytes at most, `headers` to its host only.
    /// The size.
    fn get(&self, _url: &str, _to: &str, _max: u64, _headers: &[String]) -> Option<Result<u64, GetError>> {
        None
    }
    /// An address typed in the Network menu that is no http://, https:// or tftp:// URL (an image's name,
    /// say): None when it does not take such a one, else as [`Plugin::picked`], and it may show what it needs to.
    fn address(&self, _text: &str) -> Option<Picked> {
        None
    }
    /// A file picked in another plugin's file browser that it does not start itself: None when it does not take
    /// such a one, else as [`Plugin::picked`].
    fn open(&self, _file: &str) -> Option<Picked> {
        None
    }
}

#[derive(Debug, PartialEq)]
pub enum Hook {
    Early,
    Scanning { dev: String, root: String },
    Scanned(Vec<Root>),
    Roots,
    Arguments(Vec<Root>),
    Start,
    Items(Place),
    Picked(Place, String),
    Prepare(Boot),
    Stop,
    Thread(String),
    Get { url: String, to: String, max: u64, headers: Vec<String> },
    Address(String),
    Open(String),
}

#[derive(Debug, PartialEq)]
pub enum Answer {
    Done,
    Roots(Vec<Root>),
    Words(Vec<String>),
    Items(Vec<Item>),
    Rescan,
    Boot(Boot),
    Size(u64),
    Error(String),
    Status(Status),
}

/// A server's answer that is no success.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub code: u16,
    /// Its WWW-Authenticate header.
    pub authenticate: Option<String>,
}

/// Why a download failed; the URL is not in it.
#[derive(Clone, Debug, PartialEq)]
pub enum GetError {
    Status(Status),
    Other(String),
}

impl core::fmt::Display for GetError {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match self {
            GetError::Status(s) => write!(f, "HTTP {}", s.code),
            GetError::Other(e) => f.write_str(e),
        }
    }
}

impl From<String> for GetError {
    fn from(e: String) -> GetError {
        GetError::Other(e)
    }
}

impl From<&str> for GetError {
    fn from(e: &str) -> GetError {
        GetError::Other(e.into())
    }
}

impl From<GetError> for String {
    fn from(e: GetError) -> String {
        e.to_string()
    }
}

/// A disk psboot found a file system on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Disk {
    pub dev: String,
    pub label: String,
    /// "ext4", "vfat"...
    pub kind: String,
    pub uuid: String,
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
    /// A download the server refused.
    Status(Status),
    Disks(Vec<Disk>),
    /// Where a disk was mounted, a UKI's cmdline.
    Text(String),
}

/// What a plugin says.
#[derive(Debug, PartialEq)]
pub enum FromPlugin {
    /// Runs [`Plugin::thread`] with this id on a thread of its own.
    Spawn(String),
    /// A host's IPv4 address, once the network is up; answered by Text or Error.
    Resolve(String),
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
    /// Mounts a disk read-only (unmounted as psboot ends), or an image file on a disk it mounted (an ISO);
    /// answered by Text or Error.
    Mount(String),
    /// A UKI's cmdline; answered by Text or Error.
    Uki(String),
    /// Boot this; answered by Error when it cannot.
    Boot {
        title: String,
        kernel: String,
        /// One a line, put one after another.
        initrd: String,
        cmdline: String,
        root: String,
    },
    /// [`Plugin::get`] by psboot or the plugin that takes the URL: http://, tftp://, https:// with that plugin.
    /// Answered by Text (the size), Status or Error.
    Get {
        url: String,
        to: String,
        max: u64,
        headers: Vec<String>,
    },
    Log(String),
    /// Stops psboot and restarts the machine; answered by Error when it cannot.
    Restart,
    /// Has another plugin open a file ([`Plugin::open`]); answered by Ok when one took it, else Error.
    Open(String),
    /// The plugin panicked: psboot ends.
    Panic(String),
}

fn fields(pairs: &[(&str, String)]) -> String {
    let v: Vec<String> = pairs.iter().map(|(k, v)| format!("{}:{v}", quote(k))).collect();
    format!("{{{}}}", v.join(","))
}

/// A message's one key, which says what it is, and the object.
fn message(line: &str) -> Option<(String, Json)> {
    let j = Json::parse(line)?;
    let Json::Obj(m) = &j else { return None };
    let k = (m.len() == 1).then(|| m.keys().next().cloned())??;
    Some((k, j))
}

fn q(s: &str) -> String {
    quote(s)
}

impl Item {
    fn json(&self) -> String {
        let mut f = vec![("id", q(&self.id)), ("title", q(&self.title))];
        for (k, v) in [("sub", &self.sub), ("icon", &self.icon)] {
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

fn list<T>(v: &[T], f: impl Fn(&T) -> String) -> String {
    format!("[{}]", v.iter().map(f).collect::<Vec<_>>().join(","))
}

fn words(j: &Json, k: &str) -> Vec<String> {
    j.list(k).iter().filter_map(|w| if let Json::Str(s) = w { Some(s.clone()) } else { None }).collect()
}

fn get_json(url: &str, to: &str, max: u64, headers: &[String]) -> String {
    let mut f = vec![("url", q(url)), ("to", q(to)), ("max", max.to_string())];
    if !headers.is_empty() {
        f.push(("headers", list(headers, |h| q(h))));
    }
    fields(&f)
}

fn get_from(v: &Json) -> (String, String, u64, Vec<String>) {
    (str_of(v, "url"), str_of(v, "to"), v.num("max").unwrap_or(0.0) as u64, words(v, "headers"))
}

impl Root {
    fn json(&self) -> String {
        fields(&[("dev", q(&self.dev)), ("spec", q(&self.spec)), ("name", q(&self.name)), ("icon", q(&self.icon))])
    }

    fn from(j: &Json) -> Root {
        Root { dev: str_of(j, "dev"), spec: str_of(j, "spec"), name: str_of(j, "name"), icon: str_of(j, "icon") }
    }
}

impl Boot {
    fn json(&self) -> String {
        fields(&[
            ("dev", q(&self.dev)),
            ("spec", q(&self.spec)),
            ("id", q(&self.id)),
            ("title", q(&self.title)),
            ("kernel", q(&self.kernel)),
            ("initrd", q(&self.initrd)),
            ("options", list(&self.options, |w| q(w))),
            ("extra", list(&self.extra, |w| q(w))),
        ])
    }

    fn from(j: &Json) -> Boot {
        let s = |k| str_of(j, k);
        Boot {
            dev: s("dev"),
            spec: s("spec"),
            id: s("id"),
            title: s("title"),
            kernel: s("kernel"),
            initrd: s("initrd"),
            options: words(j, "options"),
            extra: words(j, "extra"),
        }
    }
}

impl Hook {
    pub fn line(&self) -> String {
        let roots = |r: &[Root]| list(r, Root::json);
        match self {
            Hook::Early => fields(&[("early", "true".into())]),
            Hook::Scanning { dev, root } => fields(&[("scanning", fields(&[("dev", q(dev)), ("root", q(root))]))]),
            Hook::Scanned(r) => fields(&[("scanned", roots(r))]),
            Hook::Roots => fields(&[("roots", "true".into())]),
            Hook::Arguments(r) => fields(&[("arguments", roots(r))]),
            Hook::Start => fields(&[("start", "true".into())]),
            Hook::Items(p) => fields(&[("items", q(p.name()))]),
            Hook::Picked(p, id) => fields(&[("picked", fields(&[("place", q(p.name())), ("id", q(id))]))]),
            Hook::Prepare(b) => fields(&[("prepare", b.json())]),
            Hook::Stop => fields(&[("stop", "true".into())]),
            Hook::Thread(id) => fields(&[("thread", q(id))]),
            Hook::Get { url, to, max, headers } => fields(&[("get", get_json(url, to, *max, headers))]),
            Hook::Address(t) => fields(&[("address", q(t))]),
            Hook::Open(f) => fields(&[("open", q(f))]),
        }
    }

    pub fn parse(line: &str) -> Option<Hook> {
        let (k, j) = message(line)?;
        let v = j.get(&k)?;
        let roots = || match v {
            Json::List(l) => l.iter().map(Root::from).collect(),
            _ => vec![],
        };
        let text = || if let Json::Str(t) = v { t.clone() } else { String::new() };
        Some(match k.as_str() {
            "early" => Hook::Early,
            "scanning" => Hook::Scanning { dev: str_of(v, "dev"), root: str_of(v, "root") },
            "scanned" => Hook::Scanned(roots()),
            "roots" => Hook::Roots,
            "arguments" => Hook::Arguments(roots()),
            "start" => Hook::Start,
            "items" => Hook::Items(Place::from(&text())?),
            "picked" => Hook::Picked(Place::from(&str_of(v, "place"))?, str_of(v, "id")),
            "prepare" => Hook::Prepare(Boot::from(v)),
            "stop" => Hook::Stop,
            "thread" => Hook::Thread(text()),
            "get" => {
                let (url, to, max, headers) = get_from(v);
                Hook::Get { url, to, max, headers }
            }
            "address" => Hook::Address(text()),
            "open" => Hook::Open(text()),
            _ => return None,
        })
    }

    pub fn call(self, p: &dyn Plugin) -> Answer {
        match self {
            Hook::Early => p.early(),
            Hook::Scanning { dev, root } => p.scanning(&dev, &root),
            Hook::Scanned(r) => p.scanned(&r),
            Hook::Roots => return Answer::Roots(p.roots()),
            Hook::Arguments(r) => return Answer::Words(p.arguments(&r)),
            Hook::Start => p.start(),
            Hook::Items(place) => return Answer::Items(p.items(place)),
            Hook::Picked(place, id) => {
                return match p.picked(place, &id) {
                    Picked::Nothing => Answer::Done,
                    Picked::Roots(r) => Answer::Roots(r),
                    Picked::Rescan => Answer::Rescan,
                };
            }
            Hook::Prepare(mut b) => {
                p.prepare(&mut b);
                return Answer::Boot(b);
            }
            Hook::Stop => p.stop(),
            Hook::Thread(id) => p.thread(&id),
            Hook::Get { url, to, max, headers } => {
                return match p.get(&url, &to, max, &headers) {
                    None => Answer::Done,
                    Some(Ok(n)) => Answer::Size(n),
                    Some(Err(GetError::Status(s))) => Answer::Status(s),
                    Some(Err(GetError::Other(e))) => Answer::Error(e),
                };
            }
            Hook::Address(t) => return taken(p.address(&t)),
            Hook::Open(f) => return taken(p.open(&f)),
        }
        Answer::Done
    }
}

/// What [`Plugin::address`] or [`Plugin::open`] said.
fn taken(p: Option<Picked>) -> Answer {
    match p {
        None => Answer::Done,
        Some(Picked::Nothing) => Answer::Roots(vec![]),
        Some(Picked::Roots(r)) => Answer::Roots(r),
        Some(Picked::Rescan) => Answer::Rescan,
    }
}

impl Answer {
    pub fn line(&self) -> String {
        match self {
            Answer::Done => "{}".into(),
            Answer::Roots(r) => fields(&[("roots", list(r, Root::json))]),
            Answer::Words(w) => fields(&[("words", list(w, |w| q(w)))]),
            Answer::Items(i) => fields(&[("items", list(i, Item::json))]),
            Answer::Rescan => fields(&[("rescan", "true".into())]),
            Answer::Boot(b) => fields(&[("boot", b.json())]),
            Answer::Size(n) => fields(&[("size", n.to_string())]),
            Answer::Error(e) => fields(&[("error", q(e))]),
            Answer::Status(s) => fields(&[("status", s.json())]),
        }
    }

    pub fn parse(line: &str) -> Option<Answer> {
        if Json::parse(line)? == Json::Obj(BTreeMap::new()) {
            return Some(Answer::Done);
        }
        let (k, j) = message(line)?;
        Some(match k.as_str() {
            "roots" => Answer::Roots(j.list("roots").iter().map(Root::from).collect()),
            "words" => Answer::Words(words(&j, "words")),
            "items" => Answer::Items(j.list("items").iter().map(Item::from).collect()),
            "rescan" => Answer::Rescan,
            "boot" => Answer::Boot(Boot::from(j.get("boot")?)),
            "size" => Answer::Size(j.num("size")? as u64),
            "error" => Answer::Error(j.str("error")?.into()),
            "status" => Answer::Status(Status::from(j.get("status")?)?),
            _ => return None,
        })
    }
}

impl Status {
    fn json(&self) -> String {
        let mut f = vec![("code", self.code.to_string())];
        if let Some(a) = &self.authenticate {
            f.push(("authenticate", q(a)));
        }
        fields(&f)
    }

    fn from(v: &Json) -> Option<Status> {
        Some(Status { code: v.num("code")? as u16, authenticate: v.str("authenticate").map(Into::into) })
    }
}

impl Disk {
    fn json(&self) -> String {
        fields(&[("dev", q(&self.dev)), ("label", q(&self.label)), ("kind", q(&self.kind)), ("uuid", q(&self.uuid))])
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
            ToPlugin::Status(s) => fields(&[("status", s.json())]),
            ToPlugin::Disks(d) => {
                let list: Vec<String> = d.iter().map(Disk::json).collect();
                fields(&[("disks", format!("[{}]", list.join(",")))])
            }
            ToPlugin::Text(t) => fields(&[("text", q(t))]),
        }
    }

    pub fn parse(line: &str) -> Option<ToPlugin> {
        let (k, j) = message(line)?;
        let disk = |v: &Json| Disk {
            dev: str_of(v, "dev"),
            label: str_of(v, "label"),
            kind: str_of(v, "kind"),
            uuid: str_of(v, "uuid"),
        };
        Some(match k.as_str() {
            "chose" => ToPlugin::Chose(j.num("chose")? as usize),
            "typed" => ToPlugin::Typed(j.str("typed")?.into()),
            "error" => ToPlugin::Error(j.str("error")?.into()),
            "status" => ToPlugin::Status(Status::from(j.get("status")?)?),
            "text" => ToPlugin::Text(j.str("text")?.into()),
            "disks" => ToPlugin::Disks(j.list("disks").iter().map(disk).collect()),
            "back" => ToPlugin::Back,
            "ok" => ToPlugin::Ok,
            _ => return None,
        })
    }
}

impl FromPlugin {
    pub fn line(&self) -> String {
        match self {
            FromPlugin::Spawn(id) => fields(&[("spawn", q(id))]),
            FromPlugin::Resolve(h) => fields(&[("resolve", q(h))]),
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
            FromPlugin::Get { url, to, max, headers } => fields(&[("get", get_json(url, to, *max, headers))]),
            FromPlugin::Log(t) => fields(&[("log", q(t))]),
            FromPlugin::Restart => fields(&[("restart", "true".into())]),
            FromPlugin::Open(f) => fields(&[("open", q(f))]),
        }
    }

    pub fn parse(line: &str) -> Option<FromPlugin> {
        let (k, j) = message(line)?;
        let v = j.get(&k)?;
        let s = |k| str_of(v, k);
        let text = || match v {
            Json::Str(t) => t.clone(),
            _ => String::new(),
        };
        Some(match k.as_str() {
            "spawn" => FromPlugin::Spawn(text()),
            "resolve" => FromPlugin::Resolve(text()),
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
            "get" => {
                let (url, to, max, headers) = get_from(v);
                FromPlugin::Get { url, to, max, headers }
            }
            "log" => FromPlugin::Log(text()),
            "restart" => FromPlugin::Restart,
            "open" => FromPlugin::Open(text()),
            _ => return None,
        })
    }
}

static HOST: AtomicPtr<Host> = AtomicPtr::new(core::ptr::null_mut());

/// Keeps psboot's [`Host`]; [`plugin!`] does.
///
/// # Safety
/// `h` lives as long as the plugin.
pub unsafe fn set_host(h: *const Host) {
    HOST.store(h.cast_mut(), Ordering::Release);
}

fn host() -> &'static Host {
    let h = HOST.load(Ordering::Acquire);
    assert!(!h.is_null(), "psboot_plugin_start was not called");
    unsafe { &*h }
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

/// Runs [`Plugin::thread`] with `id` on a thread of its own.
pub fn spawn(id: &str) {
    call(&FromPlugin::Spawn(id.into()));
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
    typed(FromPlugin::Ask { label: label.into(), note: note.into(), text: text.into(), secret: false })
}

/// A passphrase typed, shown as dots; None for Esc.
pub fn secret(label: &str, note: &str) -> Option<String> {
    typed(FromPlugin::Ask { label: label.into(), note: note.into(), text: String::new(), secret: true })
}

fn typed(ask: FromPlugin) -> Option<String> {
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

/// Where `dev` (or an image file on a disk it mounted) is mounted, read-only.
pub fn mount(dev: &str) -> Result<String, String> {
    text(FromPlugin::Mount(dev.into()))
}

/// `url` into the file `to`, `max` bytes at most, asked with `headers`; its size. See [`Plugin::get`].
pub fn get(url: &str, to: &str, max: u64, headers: &[String]) -> Result<u64, GetError> {
    match call(&FromPlugin::Get { url: url.into(), to: to.into(), max, headers: headers.to_vec() }) {
        Some(ToPlugin::Text(t)) => t.parse().map_err(|_| "psboot did not say the size".into()),
        Some(ToPlugin::Status(s)) => Err(GetError::Status(s)),
        Some(ToPlugin::Error(e)) => Err(e.into()),
        _ => Err("psboot did not answer".into()),
    }
}

/// `host`'s IPv4 address.
pub fn resolve(host: &str) -> Result<String, String> {
    text(FromPlugin::Resolve(host.into()))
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

/// Restarts the machine; returns why it did not.
pub fn restart() -> String {
    match call(&FromPlugin::Restart) {
        Some(ToPlugin::Error(e)) => e,
        _ => "psboot did not restart".into(),
    }
}

/// Has another plugin open `file`: whether one took it.
pub fn open(file: &str) -> bool {
    matches!(call(&FromPlugin::Open(file.into())), Some(ToPlugin::Ok))
}

/// The file at `path`, `max` bytes at most: a bigger one is an error.
pub fn read_file(path: &str, max: usize) -> Result<Vec<u8>, String> {
    let err = |e: rustix::io::Errno| format!("{path}: {e}");
    let flags = rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC;
    let fd = rustix::fs::open(path, flags, rustix::fs::Mode::empty()).map_err(err)?;
    let (mut b, mut chunk) = (Vec::new(), vec![0u8; 64 << 10]);
    loop {
        let n = rustix::io::read(&fd, &mut chunk).map_err(err)?;
        if n == 0 {
            return Ok(b);
        }
        if b.len() + n > max {
            return Err(format!("{path}: too big"));
        }
        b.extend_from_slice(&chunk[..n]);
    }
}

/// psboot's own console= arguments, so that a kernel it boots writes where psboot does.
pub fn consoles() -> Vec<String> {
    let own = read_file("/proc/cmdline", 1 << 16).ok().and_then(|b| String::from_utf8(b).ok());
    console_arguments(&own.unwrap_or_default())
}

fn console_arguments(cmdline: &str) -> Vec<String> {
    cmdline.split_whitespace().filter(|a| a.starts_with("console=")).map(String::from).collect()
}

/// What a plugin keeps between hooks: one caller at a time has it. Not for the time of a call that comes back to it.
pub struct Lock<T> {
    held: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: `with` gives the value to one caller at a time.
unsafe impl<T: Send> Sync for Lock<T> {}

impl<T> Lock<T> {
    pub const fn new(value: T) -> Self {
        Lock { held: AtomicBool::new(false), value: UnsafeCell::new(value) }
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        while self.held.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        let r = f(unsafe { &mut *self.value.get() });
        self.held.store(false, Ordering::Release);
        r
    }
}

/// A plugin's allocator: psboot's.
pub struct Alloc;

unsafe impl GlobalAlloc for Alloc {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if HOST.load(Ordering::Acquire).is_null() {
            return core::ptr::null_mut();
        }
        unsafe { (host().alloc)(l.size(), l.align()) }
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { (host().free)(p, l.size(), l.align()) }
    }
}

/// A plugin's panic: psboot logs it and ends.
pub fn panicked(i: &core::panic::PanicInfo) -> ! {
    // psboot ends on it; with no host there is no one to tell.
    if !HOST.load(Ordering::Acquire).is_null() {
        call(&FromPlugin::Panic(format!("{i}")));
    }
    loop {
        core::hint::spin_loop()
    }
}

/// The plugin's entry points for `$p`, a static [`Plugin`]; its allocator and panic handler.
#[macro_export]
macro_rules! plugin {
    ($p:expr) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn psboot_plugin_start(h: *const $crate::Host) -> u32 {
            unsafe { $crate::set_host(h) };
            $crate::VERSION
        }

        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn psboot_plugin_hook(p: *const u8, n: usize, len: *mut usize) -> *mut u8 {
            unsafe { $crate::hook(&$p, core::slice::from_raw_parts(p, n), len) }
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

/// A [`Hook`] line for `p`; its [`Answer`], allocated by psboot, its length in `len`.
///
/// # Safety
/// `len` is writable; [`set_host`] was called.
pub unsafe fn hook(p: &dyn Plugin, line: &[u8], len: *mut usize) -> *mut u8 {
    let answer = match core::str::from_utf8(line).ok().and_then(Hook::parse) {
        Some(h) => h.call(p).line(),
        None => Answer::Done.line(),
    };
    let out = unsafe { (host().alloc)(answer.len(), 1) };
    if !out.is_null() {
        unsafe {
            core::ptr::copy_nonoverlapping(answer.as_ptr(), out, answer.len());
            *len = answer.len();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn files() {
        extern crate std;
        use alloc::format;
        let dir = std::env::temp_dir().join(format!("psboot-plugin-{}", std::process::id()));
        std::fs::write(&dir, [7u8; 70_000]).unwrap();
        let p = dir.to_str().unwrap();
        assert_eq!(read_file(p, 70_000).map(|b| b.len()), Ok(70_000));
        assert_eq!(read_file(p, 69_999), Err(format!("{p}: too big")));
        std::fs::remove_file(&dir).unwrap();
        assert!(read_file(p, 1).is_err());
        let args = console_arguments("root=x console=tty0 quiet console=ttyS0,115200 xconsole=y");
        assert_eq!(args, ["console=tty0", "console=ttyS0,115200"]);
    }

    #[test]
    fn lock() {
        extern crate std;
        static N: Lock<u32> = Lock::new(0);
        let threads: Vec<_> =
            (0..4).map(|_| std::thread::spawn(|| (0..10_000).for_each(|_| N.with(|n| *n += 1)))).collect();
        threads.into_iter().for_each(|t| t.join().unwrap());
        assert_eq!(N.with(|n| *n), 40_000);
    }

    #[test]
    fn round_trips() {
        let item = Item { id: "a".into(), title: "Browse \"files\"".into(), ..Default::default() };
        let from = [
            FromPlugin::Spawn("scan".into()),
            FromPlugin::Resolve("boot.lan".into()),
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
            FromPlugin::Get { url: "http://r/v2/".into(), to: "/x".into(), max: 9, headers: vec!["A: b".into()] },
            FromPlugin::Log("hi".into()),
            FromPlugin::Restart,
            FromPlugin::Open("/run/a/b.wim".into()),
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
            ToPlugin::Status(Status { code: 404, authenticate: None }),
            ToPlugin::Disks(vec![Disk {
                dev: "/dev/vda".into(),
                label: "a".into(),
                kind: "ext4".into(),
                uuid: "u".into(),
            }]),
            ToPlugin::Text("/run/x".into()),
        ];
        for m in to {
            assert_eq!(ToPlugin::parse(&m.line()), Some(m));
        }
        assert_eq!(FromPlugin::parse("{\"what\":1}"), None);
        // One key, which says what it is.
        assert_eq!(FromPlugin::parse(r#"{"log":"a","restart":true}"#), None);
        assert_eq!(Hook::parse(r#"{"early":true,"stop":true}"#), None);
        assert_eq!(ToPlugin::parse(r#"{"back":true,"ok":true}"#), None);
        assert_eq!((Answer::parse("{ }"), Answer::parse(r#"{"what":1}"#)), (Some(Answer::Done), None));
        let root = Root { dev: "/run/net".into(), spec: "net".into(), name: "a \"b\"".into(), icon: "net".into() };
        let boot = Boot {
            kernel: "/k".into(),
            options: vec!["quiet".into(), "a=\"b c\"".into()],
            extra: vec![],
            ..Default::default()
        };
        let hooks = [
            Hook::Early,
            Hook::Scanning { dev: "/dev/vda1".into(), root: "/mnt".into() },
            Hook::Scanned(vec![root.clone(), Root::default()]),
            Hook::Roots,
            Hook::Arguments(vec![]),
            Hook::Start,
            Hook::Items(Place::Corner),
            Hook::Picked(Place::Advanced, "browse".into()),
            Hook::Prepare(boot.clone()),
            Hook::Stop,
            Hook::Thread("t".into()),
            Hook::Get { url: "https://a/b".into(), to: "/run/x".into(), max: 1 << 40, headers: vec![] },
            Hook::Get { url: "https://a".into(), to: "/x".into(), max: 1, headers: vec!["Accept: a/b".into()] },
            Hook::Items(Place::Network),
            Hook::Address("quay.io/fedora/fedora-bootc:43".into()),
            Hook::Open("/run/a/b.vhdx".into()),
        ];
        for h in hooks {
            assert_eq!(Hook::parse(&h.line()), Some(h));
        }
        let answers = [
            Answer::Done,
            Answer::Roots(vec![root]),
            Answer::Words(vec!["ip=dhcp".into()]),
            Answer::Items(vec![item]),
            Answer::Rescan,
            Answer::Boot(boot),
            Answer::Size(5 << 30),
            Answer::Error("no".into()),
            Answer::Status(Status { code: 401, authenticate: Some("Bearer realm=\"https://r/t\"".into()) }),
        ];
        for a in answers {
            assert_eq!(Answer::parse(&a.line()), Some(a));
        }
    }
}
