//! A plugin with every hook of [`Plugin`], as a machine's own build implements them, driven as far as psboot
//! goes without a disk, a screen or root: a hook added, removed or changed fails here, not in that machine's build.
//! In the menu module to reach what the menu asks of the plugins.
use super::{came, console, item_ids, items, listed, submenus};
use crate::{Boot, Opts, Picked, Place, Plugin, Power, Root, Submenu, bls, disk, ui};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The hooks only [`crate::run`] and [`crate::launch`] call, or the menu's screen, or [`crate::setup`], which
/// unmounts /mnt: implemented below, so their signatures are pinned, but not called.
const PINNED: [&str; 17] = [
    "not_passed",
    "early",
    "home",
    "disk_rank",
    "gpt_at",
    "found",
    "find_root",
    "scanning",
    "scanned",
    "roots",
    "behind",
    "arguments",
    "start",
    "picked",
    "fetch",
    "prepare",
    "boot",
];

static CALLED: Mutex<Vec<&'static str>> = Mutex::new(vec![]);
static OPENED: AtomicBool = AtomicBool::new(false);

fn called(hook: &'static str) {
    CALLED.lock().unwrap().push(hook);
}

fn times(hook: &str) -> usize {
    CALLED.lock().unwrap().iter().filter(|h| **h == hook).count()
}

fn root() -> Root {
    let e = disk::Entry {
        id: "hooks-1".into(),
        name: "hooks-1.conf".into(),
        title: "Hooks".into(),
        look: Default::default(),
        uki_url: None,
        bad: false,
        program: false,
    };
    Root { dev: "/run/hooks".into(), spec: "hooks".into(), name: "hooks".into(), entries: vec![e] }
}

struct Trees;

impl bls::Layout for Trees {
    fn id(&self, _root: &Path, args: &[&str]) -> Option<String> {
        self.tree(args)
    }

    fn tree(&self, args: &[&str]) -> Option<String> {
        args.iter().find_map(|a| a.strip_prefix("hooks.tree=")).map(String::from)
    }
}

struct Hooks;

static HOOKS: Hooks = Hooks;

impl Plugin for Hooks {
    fn name(&self) -> &'static str {
        called("name");
        "hooks"
    }

    fn options(&self) -> &'static [&'static str] {
        called("options");
        &["hooks.test"]
    }

    fn not_passed(&self) -> &'static [&'static str] {
        called("not_passed");
        &["hooks.word"]
    }

    fn layout(&self) -> Option<&'static dyn bls::Layout> {
        called("layout");
        Some(&Trees)
    }

    fn no_menu(&self) -> bool {
        called("no_menu");
        true
    }

    fn has_modules(&self, group: &str) -> bool {
        called("has_modules");
        group == "hooks"
    }

    fn load_modules(&self, group: &str) -> Vec<String> {
        called("load_modules");
        vec![format!("{group}-driver")]
    }

    fn early(&self, _o: &Opts) {
        called("early");
    }

    fn home(&self) -> Option<(PathBuf, PathBuf)> {
        called("home");
        Some(("/dev/hooks".into(), "psboot".into()))
    }

    fn devices(&self) {
        called("devices");
    }

    fn disk_rank(&self, name: &str) -> Option<u8> {
        called("disk_rank");
        Some(name.starts_with("nvme") as u8)
    }

    fn gpt_at(&self, _disk: &Path) -> Option<u64> {
        called("gpt_at");
        Some(2)
    }

    fn unlock(&self) -> Option<bool> {
        called("unlock");
        Some(true)
    }

    fn uefi_stand_in(&self) -> bool {
        called("uefi_stand_in");
        true
    }

    fn found(&self, _dev: &Path) {
        called("found");
    }

    fn find_root(&self, _o: &Opts) -> Option<PathBuf> {
        called("find_root");
        Some("/run/hooks".into())
    }

    fn scanning(&self, _dev: &Path, _root: &Path) {
        called("scanning");
    }

    fn scanned(&self, _roots: &[Root]) {
        called("scanned");
    }

    fn roots(&self) -> Vec<Root> {
        called("roots");
        vec![root()]
    }

    fn late(&self) -> Vec<Root> {
        called("late");
        vec![root()]
    }

    fn submenu(&self) -> Option<Submenu> {
        called("submenu");
        Some(Submenu { id: "hooks", item: ui::Item { title: "Hooks".into(), ..Default::default() } })
    }

    fn behind(&self, r: &Root) -> bool {
        called("behind");
        r.name == "hooks"
    }

    fn untrusted(&self, r: &Root, n: usize) -> Option<String> {
        called("untrusted");
        (r.name == "hooks").then(|| format!("entry {n} is the test's"))
    }

    fn arguments(&self, _roots: &[Root]) -> Vec<String> {
        called("arguments");
        vec!["hooks.arg=1".into()]
    }

    fn start(&self) {
        called("start");
    }

    fn items(&self, place: Place) -> Vec<ui::Item> {
        called("items");
        let item = ui::Item { title: "Hooks".into(), id: "hooks-entry".into(), ..Default::default() };
        if place == Place::Entries { vec![item] } else { vec![] }
    }

    fn picked(&self, _place: Place, _n: usize) -> Picked {
        called("picked");
        Picked::Rescan
    }

    fn console(&self) -> Option<fn()> {
        called("console");
        Some(|| OPENED.store(true, Ordering::Relaxed))
    }

    fn fetch(&self, _root: &Path, _files: &[String]) -> Result<(), String> {
        called("fetch");
        Err("not fetched".into())
    }

    fn prepare(&self, b: &mut Boot) {
        called("prepare");
        b.options.push("hooks.prepared".into());
    }

    fn boot(&self, _b: &Boot) {
        called("boot");
    }

    fn stop(&self) {
        called("stop");
    }

    fn power(&self, _p: Power) -> bool {
        called("power");
        true
    }
}

/// The methods `trait_line` declares in `src`.
fn declared<'a>(src: &'a str, trait_line: &str) -> Vec<&'a str> {
    let body = src.split_once(trait_line).unwrap().1.split_once("\n}\n").unwrap().0;
    body.lines().filter_map(|l| l.strip_prefix("    fn ")?.split('(').next()).collect()
}

#[test]
fn every_hook() {
    // The plugins of every test in this binary from now on: the values above are no other test's.
    assert!(crate::SETUP.set(("hooks", vec![&HOOKS])).is_ok());
    crate::set_name("hooks");
    assert_eq!(crate::name(), "hooks");

    assert!(crate::options().contains(&"hooks.test"));
    bls::add_layout(HOOKS.layout().unwrap());
    assert_eq!(bls::tree_of(&["quiet".into(), "hooks.tree=a/b".into()]).as_deref(), Some("a/b"));
    assert!(crate::never_menu(&Opts::default()) && crate::no_menu(&Opts::default()));
    assert!(crate::has_modules("hooks") && !crate::has_modules("bt"));
    assert_eq!(crate::load_modules("menu"), ["menu-driver"]);
    assert!(crate::uefi_stand_in());
    // Nothing there: the devices are made, the plugin unlocks one and says more came, and psboot looks again.
    assert_eq!(crate::find_root(&["/dev/psboot-hooks-none"], Duration::ZERO), None);
    assert_eq!((times("devices"), times("unlock")), (2, 1));

    let ids: Vec<String> = items(Place::Entries).into_iter().map(|f| f.item.id).collect();
    assert_eq!(ids, ["hooks-entry"]);
    assert!(item_ids().contains(&"hooks-entry".to_string()));
    let menus = submenus();
    assert_eq!(menus.iter().map(|(p, m)| (p.name(), m.id)).collect::<Vec<_>>(), [("hooks", "hooks")]);
    let (shown, at) = listed([root()].iter());
    assert!(shown[0].warn && at[0].why.as_deref() == Some("entry 0 is the test's"));
    let late = RefCell::new(vec![]);
    assert!(came(&late) && late.borrow()[0].dev == Path::new("/run/hooks"));
    if crate::policy().console {
        console().expect("the plugin's command line")();
        assert!(OPENED.load(Ordering::Relaxed));
    }
    crate::stop();
    assert_eq!(times("stop"), 1);
    // Taken by the plugin, which returned: psboot does not restart the machine itself.
    assert_eq!(crate::power(Power::Off), "the hooks plugin did not shut down");

    let mut hooks: Vec<&str> = CALLED.lock().unwrap().clone();
    assert!(hooks.iter().all(|h| !PINNED.contains(h)), "{hooks:?}: called, so not only pinned");
    hooks.extend(PINNED);
    hooks.sort();
    hooks.dedup();
    let mut all = declared(include_str!("../lib.rs"), "pub trait Plugin: Sync {");
    all.sort();
    assert_eq!(hooks, all, "each hook of the trait is implemented above, and called or listed in PINNED");
}
