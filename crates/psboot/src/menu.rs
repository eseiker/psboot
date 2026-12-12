//! The boot menu: the roots' entries, the plugins' items, Advanced and the plugins' own menus, and an entry's
//! editor.
use crate::{
    Files, Opts, Picked, Place, Plugin, Root, Submenu, Want, bli, bls, disk, each, keys, log, plugins, policy, program,
    scratch, title, typed, ui,
};
use psboot_core::MNT;
use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// An entry in the menu: its root, its file as [`bls::loader_id`] names it, and why to ask before it boots.
#[derive(Clone)]
struct At {
    dev: PathBuf,
    name: String,
    /// psboot's id: two entries may have one systemd-boot name.
    id: String,
    title: String,
    why: Option<String>,
    /// Why it cannot start: it is grey.
    off: Option<&'static str>,
}

enum Pick {
    Entry(At),
    /// The same, to change first.
    Edit(At),
    Item(&'static dyn Plugin, Place, usize),
    /// Roots that came while the menu was up.
    More(Vec<Root>, Resume),
    Again,
}

/// How the menu shows again.
#[derive(Default)]
struct Resume {
    /// The entry picked when it was left.
    picked: Option<usize>,
    /// The seconds left of the countdown; none: no countdown.
    secs: Option<u64>,
    /// The plugin's own menu of this id was up.
    menu: Option<&'static str>,
}

/// The entry to boot, picked in the menu and found again on its root, now on /mnt.
pub(crate) struct Chosen {
    pub dev: PathBuf,
    pub list: Vec<(PathBuf, bls::Entry)>,
    pub at: usize,
    pub edited: Option<Files>,
}

/// A plugin's item in a part of the menu, and its number there.
struct Found {
    plugin: &'static dyn Plugin,
    n: usize,
    item: ui::Item,
}

/// The plugins' items for `place`, but those loader.conf takes away ([`bli::shown`]).
fn items(place: Place) -> Vec<Found> {
    let of = |p: &&'static dyn Plugin| {
        let plugin = *p;
        p.items(place).into_iter().enumerate().map(move |(n, item)| Found { plugin, n, item })
    };
    plugins().iter().flat_map(of).filter(|f| bli::shown(&f.item.id)).collect()
}

/// The places whose items systemd-boot has entries for; behind the power icon, those that restart or shut down.
const NAMED: [Place; 2] = [Place::Entries, Place::Power];

/// The ids of the items systemd-boot has too, for LoaderEntries.
pub(crate) fn item_ids() -> Vec<String> {
    let ids = NAMED.into_iter().flat_map(items).map(|f| f.item.id);
    ids.filter(|id| !id.is_empty()).collect()
}

/// The item `w` names by its id: one to restart or shut down only when asked for once, which a setting that
/// stays would do at every start.
fn item_at(w: &Want) -> Option<(Place, usize)> {
    let named = |f: &Found| !f.item.id.is_empty() && bls::named(&f.item.id, &f.item.id, &w.name);
    let places = NAMED.into_iter().filter(|p| *p == Place::Entries || w.once);
    places.into_iter().find_map(|p| Some((p, items(p).iter().position(named)?)))
}

/// What the first of `wants` that names something names: an entry of the root to boot, or a plugin's item.
enum Spot {
    Entry(usize),
    Item(Place, usize),
}

fn spot(entries: &[disk::Entry], wants: &[Want]) -> Option<Spot> {
    wants
        .iter()
        .find_map(|w| entry_at(entries, w).map(Spot::Entry).or_else(|| item_at(w).map(|(p, k)| Spot::Item(p, k))))
}

/// Without a menu: when what is asked for is a plugin's item (`auto-windows`, or once `auto-reboot`) and not
/// an entry of root `dev`, it is picked as in the menu; back from it, it did not start.
pub(crate) fn pick_item(roots: &[Root], dev: &Path, wants: &[Want]) {
    let entries = roots.iter().find(|r| r.dev == dev).map_or(&[][..], |r| &r.entries);
    if let Some(Spot::Item(place, k)) = spot(entries, wants) {
        let f = items(place).swap_remove(k);
        log!("{}, as asked for ({})", f.item.title, f.item.id);
        f.plugin.picked(place, f.n);
        crate::fail(format!("{} did not start", f.item.title));
    }
}

/// A menu of the plugins' items for `place`.
fn submenu(place: Place) -> Pick {
    let found = items(place);
    if found.is_empty() {
        return Pick::Again;
    }
    let shown: Vec<ui::Item> = found.iter().map(|f| f.item.clone()).collect();
    match ui::choose(ui::Menu { title: title(), entries: &shown, back: true, ..Default::default() }) {
        ui::Choice::Boot(i) => found.get(i).map_or(Pick::Again, |f| Pick::Item(f.plugin, place, f.n)),
        ui::Choice::Shell => shell(),
        _ => Pick::Again,
    }
}

/// The plugins' own menus now ([`Plugin::submenu`]), each with its plugin.
fn submenus() -> Vec<(&'static dyn Plugin, Submenu)> {
    plugins().iter().filter_map(|p| p.submenu().map(|m| (*p, m))).collect()
}

/// Advanced: what the plugins put there, then the items of their own menus: the menu does not change as they
/// come.
fn advanced(roots: &[Root]) -> Pick {
    let (found, own) = (items(Place::Advanced), submenus());
    let mut shown: Vec<ui::Item> = found.iter().map(|f| f.item.clone()).collect();
    shown.extend(own.iter().map(|(_, m)| m.item.clone()));
    match ui::choose(ui::Menu { title: title(), entries: &shown, back: true, ..Default::default() }) {
        ui::Choice::Boot(i) => match (found.get(i), own.get(i.saturating_sub(found.len()))) {
            (Some(f), _) => Pick::Item(f.plugin, Place::Advanced, f.n),
            (None, Some((p, m))) => opened(*p, m, roots, None),
            (None, None) => Pick::Again,
        },
        ui::Choice::Shell => shell(),
        _ => Pick::Again,
    }
}

/// A plugin's command line ([`Plugin::console`]), unless the [`crate::Policy`] says none.
fn console() -> Option<fn()> {
    plugins().iter().find_map(|p| p.console()).filter(|_| policy().console)
}

fn shell() -> Pick {
    if let Some(open) = console() {
        open();
    }
    Pick::Again
}

/// The entries of `roots` as a menu shows them, and where each is.
fn listed<'a>(roots: impl Iterator<Item = &'a Root>) -> (Vec<ui::Item>, Vec<At>) {
    let edit = policy().edit;
    let (mut shown, mut at) = (vec![], vec![]);
    for r in roots {
        for (n, e) in r.entries.iter().enumerate() {
            let why = plugins().iter().find_map(|p| p.untrusted(r, n));
            let off = (e.program && !program::startable()).then_some(program::NEEDS);
            shown.push(ui::Item {
                title: e.title.clone(),
                root: off.map_or_else(|| r.name.clone(), String::from),
                look: e.look.clone(),
                edit: edit && !e.program,
                warn: why.is_some(),
                off: off.is_some(),
                ..Default::default()
            });
            let (dev, name, id, title) = (r.dev.clone(), e.name.clone(), e.id.clone(), e.title.clone());
            at.push(At { dev, name, id, title, why, off });
        }
    }
    (shown, at)
}

/// Where `w` (psboot.entry=, LoaderEntryDefault) is in a root's entries: the first [`bls::named`], with tries
/// left when it is to be good.
fn entry_at(entries: &[disk::Entry], w: &Want) -> Option<usize> {
    entries.iter().position(|e| bls::named(&e.id, &e.name, &w.name) && !(w.good && e.bad))
}

/// The seconds went by: the configuration's choice, not asked about.
fn waited(a: Option<&At>) -> Pick {
    a.map_or(Pick::Again, |a| Pick::Entry(At { why: None, ..a.clone() }))
}

fn picked(a: Option<&At>) -> Pick {
    a.map_or(Pick::Again, |a| Pick::Entry(a.clone()))
}

/// Why no root is the one to boot ([`no_root`]).
static NO_ROOT: OnceLock<String> = OnceLock::new();

/// The menu has no root to boot, for `why`: it says so, and has no countdown.
pub(crate) fn no_root(why: &str) {
    let _ = NO_ROOT.set(why.into());
}

fn notes() -> Vec<String> {
    let locked = policy().locked.then(|| "Secure Boot: only signed kernels boot".to_string());
    NO_ROOT.get().cloned().into_iter().chain(locked).collect()
}

/// Asks before an entry that is not to be trusted boots; says why one that cannot start does not.
fn sure(a: &At) -> bool {
    if let Some(why) = a.off {
        ui::tell(title(), &format!("Cannot start {}", a.title), &format!("An EFI program that is not Linux {why}."));
        return false;
    }
    a.why.as_ref().is_none_or(|why| ui::confirm(title(), &format!("Boot {}?", a.title), why))
}

/// Asked each second while a menu is up: whether roots came, which it keeps in `late`.
fn came(late: &RefCell<Vec<Root>>) -> bool {
    late.borrow_mut().extend(plugins().iter().flat_map(|p| p.late()));
    !late.borrow().is_empty()
}

/// Plugin `p`'s own menu `m`: the entries of the roots behind it, then the plugins' items for it.
fn opened(p: &dyn Plugin, m: &Submenu, roots: &[Root], secs: Option<u64>) -> Pick {
    let (mut shown, at) = listed(roots.iter().filter(|r| p.behind(r)));
    let place = Place::Menu(m.id);
    let more = items(place);
    shown.extend(more.iter().map(|m| m.item.clone()));
    log!("{}: {} entries", m.item.title, at.len());
    let late = RefCell::new(vec![]);
    let news = || came(&late);
    let kinds = kinds(&shown, at.len());
    let hot = |h, sel| typed_key(h, sel, &at, &kinds);
    match ui::choose(ui::Menu {
        title: &m.item.title,
        entries: &shown,
        secs: secs.filter(|_| !at.is_empty()),
        notes: &notes,
        back: true,
        news: &news,
        hot: &hot,
        ..Default::default()
    }) {
        ui::Choice::Hot(h, i) => ended(h, Resume { picked: Some(i), secs: None, menu: Some(m.id) }, &at),
        ui::Choice::News(_, left) => {
            Pick::More(late.into_inner(), Resume { picked: None, secs: left, menu: Some(m.id) })
        }
        ui::Choice::Waited(i) if i < at.len() => waited(at.get(i)),
        ui::Choice::Boot(i) | ui::Choice::Waited(i) => match (at.get(i), more.get(i.saturating_sub(at.len()))) {
            (Some(a), _) => Pick::Entry(a.clone()),
            (None, Some(m)) => Pick::Item(m.plugin, place, m.n),
            (None, None) => Pick::Again,
        },
        ui::Choice::Edit(i) => at.get(i).map_or(Pick::Again, |a| Pick::Edit(a.clone())),
        ui::Choice::Shell => shell(),
        _ => Pick::Again,
    }
}

/// The boot menu, starting on the first of `wants` there is, an entry of root `dev` or an item after the
/// entries, else on that root's first.
fn menu(roots: &[Root], dev: Option<&Path>, wants: &[Want], r: Resume, held: Option<ui::Hot>) -> Pick {
    let menus = submenus();
    let behind = |x: &Root| menus.iter().find(|(p, _)| p.behind(x));
    let own = || roots.iter().filter(|x| behind(x).is_none());
    let (mut shown, at) = listed(own());
    let entries = shown.len();
    let more = items(Place::Entries);
    shown.extend(more.iter().map(|m| m.item.clone()));
    // The root to boot is behind a plugin's own menu: the countdown is there.
    let there = roots.iter().filter(|x| Some(x.dev.as_path()) == dev).find_map(behind);
    let up = menus.iter().find(|(_, m)| r.menu == Some(m.id));
    if let Some((p, m)) = up.or(there.filter(|_| r.secs.is_some() && r.picked.is_none())) {
        return opened(*p, m, roots, r.secs);
    }
    let advanced = !menus.is_empty() || !items(Place::Advanced).is_empty();
    let default = match (there.is_some(), dev) {
        (true, _) => shown.len(),
        (false, None) => 0,
        (false, Some(dev)) => {
            let before: usize = own().take_while(|x| x.dev != dev).map(|x| x.entries.len()).sum();
            start_on(roots, dev, wants, before, entries)
        }
    };
    if advanced {
        shown.push(advanced_item());
    }
    let late = RefCell::new(vec![]);
    // A plugin's own menu that brings Advanced changes the menu too; one under Advanced already does not.
    let news = || came(&late) || (!advanced && plugins().iter().any(|p| p.submenu().is_some()));
    let kinds = kinds(&shown, entries);
    let hot = |h, sel| typed_key(h, sel, &at, &kinds);
    // As in systemd-boot, the one an entry's own key held for the hidden menu stands for boots; else the menu shows.
    if let Some(i) = held.and_then(|h| shortcut(h, default, &at, &kinds[..entries + more.len()])) {
        match (at.get(i), more.get(i.wrapping_sub(entries))) {
            (Some(a), _) => return picked(Some(a)),
            (None, Some(m)) => return Pick::Item(m.plugin, Place::Entries, m.n),
            _ => {}
        }
    }
    let choice = ui::choose(ui::Menu {
        title: title(),
        entries: &shown,
        tools: &tools,
        default: r.picked.unwrap_or(default),
        secs: r.secs.filter(|_| entries > 0),
        notes: &notes,
        back: false,
        news: &news,
        hot: &hot,
    });
    in_menu(choice, roots, &at, &more, late.into_inner())
}

/// The item the menu starts on for root `dev`, whose entries come after `before` others: the first of `wants`
/// there is, else its first.
fn start_on(roots: &[Root], dev: &Path, wants: &[Want], before: usize, entries: usize) -> usize {
    match roots.iter().find(|x| x.dev == dev).and_then(|x| spot(&x.entries, wants)) {
        Some(Spot::Item(Place::Entries, k)) => entries + k,
        Some(Spot::Entry(n)) => (before + n).min(entries.saturating_sub(1)),
        _ => before.min(entries.saturating_sub(1)),
    }
}

fn advanced_item() -> ui::Item {
    let look = ui::Look::system("advanced", "Advanced", ui::accent::SYSTEM);
    ui::Item { title: "Advanced".into(), root: "Other ways to boot".into(), look, ..Default::default() }
}

/// The menu's corner: the plugins' icons, then power's.
fn tools() -> Vec<ui::Item> {
    let look = ui::Look::system("power", "Power", ui::accent::SYSTEM);
    let power = ui::Item { title: "Restart or shut down".into(), look, ..Default::default() };
    let off = (!items(Place::Power).is_empty()).then_some(power);
    items(Place::Corner).into_iter().map(|c| c.item).chain(off).collect()
}

/// What `choice` in the boot menu picks: its entries at `at`, then the plugins' items `more`, then Advanced;
/// `late` the roots that came while it was up.
fn in_menu(choice: ui::Choice, roots: &[Root], at: &[At], more: &[Found], late: Vec<Root>) -> Pick {
    let entries = at.len();
    match choice {
        ui::Choice::Hot(h, i) => ended(h, Resume { picked: Some(i), secs: None, menu: None }, at),
        ui::Choice::News(i, left) => {
            Pick::More(late, Resume { picked: (i < entries).then_some(i), secs: left, menu: None })
        }
        // The icons of a second ago.
        ui::Choice::Tool(k) => match items(Place::Corner).get(k) {
            Some(c) => Pick::Item(c.plugin, Place::Corner, c.n),
            None => submenu(Place::Power),
        },
        ui::Choice::Boot(i) if i < entries => picked(at.get(i)),
        ui::Choice::Waited(i) if i < entries => waited(at.get(i)),
        ui::Choice::Boot(i) | ui::Choice::Waited(i) => match more.get(i - entries) {
            Some(m) => Pick::Item(m.plugin, Place::Entries, m.n),
            None => {
                log!("Advanced");
                advanced(roots)
            }
        },
        ui::Choice::Edit(i) => at.get(i).map_or(Pick::Again, |a| Pick::Edit(a.clone())),
        ui::Choice::Shell => shell(),
        ui::Choice::Back => Pick::Again,
    }
}

/// What to boot or start on, the first of them there is: LoaderEntrySysFail after a failure of the firmware,
/// psboot.entry= or LoaderEntryOneShot, then the preferred and default entries ([`bli::apply`]).
pub(crate) fn wanted(o: &Opts) -> Vec<Want> {
    let entry = o.entry.clone().map(|name| Want { name, good: false, once: o.once });
    bli::sysfail().into_iter().chain(entry).chain(o.default.iter().cloned()).collect()
}

/// The menu on `screen` until an entry is picked and found again; None when the screen goes. `o` is read
/// again after each item, for what the command line's `set` changed. `held`: an entry's own key held for the
/// hidden menu.
pub(crate) fn choose(
    mut screen: ui::Screen,
    o: &mut Opts,
    roots: &mut Vec<Root>,
    dev: Option<&Path>,
    args: &[String],
    mut held: Option<ui::Hot>,
) -> Option<Chosen> {
    let mut resume = Resume { secs: start(o, roots, dev), ..Default::default() };
    let mut want = wanted(o);
    while screen.up() {
        roots.extend(plugins().iter().flat_map(|p| p.late()));
        match menu(roots, dev, &want, std::mem::take(&mut resume), held.take()) {
            Pick::More(more, r) => {
                roots.extend(more);
                resume = r;
                continue;
            }
            Pick::Entry(a) => {
                if sure(&a)
                    && let Some(c) = found(&a, None)
                {
                    return Some(c);
                }
            }
            Pick::Edit(a) => {
                if let Some(files) = edit(o, args, &a).filter(|_| sure(&a))
                    && let Some(c) = found(&a, Some(files))
                {
                    return Some(c);
                }
            }
            Pick::Item(p, place, n) => {
                // Back in a plugin's own menu after an item of it.
                resume.menu = if let Place::Menu(id) = place { Some(id) } else { None };
                item_picked(roots, p.picked(place, n));
            }
            Pick::Again => {}
        }
        *o = crate::opts();
        bli::apply(o);
        want = wanted(o);
    }
    None
}

/// The firmware told of the roots, the plugins started, and the keys' timeout set: the menu's countdown, if any.
fn start(o: &Opts, roots: &[Root], dev: Option<&Path>) -> Option<u64> {
    let mut devs: Vec<PathBuf> = dev.into_iter().map(Path::to_path_buf).collect();
    devs.extend(roots.iter().map(|r| r.dev.clone()).filter(|d| Some(d.as_path()) != dev));
    psboot_core::firmware::from(&devs);
    each(|p| p.start());
    // Back from the shell, or no root to boot: no countdown.
    let again = Path::new(scratch::AGAIN).exists();
    fs::write(scratch::AGAIN, "").ok();
    // A hidden menu a key brought: its timeout is still systemd-boot's 0, for t and T.
    keys::start(if o.hidden { 0 } else { o.menu_secs() });
    (!again && dev.is_some()).then(|| o.menu_secs()).filter(|&s| s != bli::FOREVER)
}

/// `roots` after a plugin's item gave `what`.
fn item_picked(roots: &mut Vec<Root>, what: Picked) {
    match what {
        // One that came again takes the place of the one before.
        Picked::Roots(r) => {
            roots.retain(|old| !r.iter().any(|new| new.dev == old.dev));
            roots.extend(r);
        }
        Picked::Rescan => {
            let others: Vec<_> = std::mem::take(roots).into_iter().filter(|r| r.kind() == disk::Kind::Dir).collect();
            *roots = crate::scan();
            roots.extend(others);
        }
        Picked::Nothing => {}
    }
}

/// The entry `a` names, on its root now on /mnt; None, and a note, when it is no longer there.
fn found(a: &At, edited: Option<Files>) -> Option<Chosen> {
    match crate::entry_on(&a.dev, &a.name, &a.id) {
        Ok((list, at)) => Some(Chosen { dev: a.dev.clone(), list, at, edited }),
        Err(e) => {
            log!("{e}");
            ui::tell(title(), &format!("Cannot boot {}", a.title), &e);
            None
        }
    }
}

/// An entry as GRUB's editor shows one: `word` (linux, or uki) with `kernel` and the arguments it would boot
/// with (`now`), then one initrd line naming every initrd; paths as they are on the root on /mnt.
fn entry_lines(word: &str, kernel: Option<&String>, initrds: &[String], now: &str) -> Vec<String> {
    let path = |p: &String| match bls::mounted().resolve(p) {
        Some(f) => format!("/{}", f.strip_prefix(MNT).unwrap_or(&f).display()),
        None => format!("/{}", p.trim_start_matches('/')),
    };
    let mut lines: Vec<String> = kernel.map(|f| format!("{word} {} {now}", path(f))).into_iter().collect();
    if !initrds.is_empty() {
        lines.push(format!("initrd {}", initrds.iter().map(path).collect::<Vec<_>>().join(" ")));
    }
    lines
}

/// Entry `a` as changed in its editor, for this boot; None to go back to the menu.
fn edit(o: &Opts, args: &[String], a: &At) -> Option<Files> {
    let allowed = policy();
    if !allowed.edit {
        log!("{}", if allowed.locked { typed::REFUSED } else { "loader.conf: editor no" });
        return None;
    }
    let dev = &a.dev;
    let (title, mut lines) = to_edit(o, args, a)?;
    log!("editing {title}");
    let console = console();
    let mut note = "For this boot only".to_string();
    let files = loop {
        let complete = |before: &str| typed::complete(before, Path::new(MNT));
        match ui::edit_entry(self::title(), &title, &note, &lines, console.is_some(), &complete) {
            ui::Edited::Boot(l) => {
                lines = l;
                let fetched = plugins().iter().try_for_each(|p| p.fetch(dev, &typed::named(&lines)));
                match fetched.and_then(|()| typed::lines(Some(dev.into()), &lines, !allowed.typed_boot)) {
                    Ok(files) => break Some(files),
                    Err(e) => note = e,
                }
            }
            // The command line has /mnt for its own root.
            ui::Edited::Shell(l) => {
                lines = l;
                if !shell_on(dev, console) {
                    return None;
                }
            }
            ui::Edited::Back => break None,
        }
    };
    disk::umount(psboot_core::MNT_C);
    if files.is_some() {
        log!("{title} as edited: {}", lines.join("; "));
    }
    files
}

/// Entry `a`'s title and its lines in the editor, its root on /mnt; None, and a note, when it is not there.
fn to_edit(o: &Opts, args: &[String], a: &At) -> Option<(String, Vec<String>)> {
    let (list, at) = match crate::entry_on(&a.dev, &a.name, &a.id) {
        Ok(found) => found,
        Err(e) => {
            log!("{e}");
            ui::tell(title(), &format!("Cannot edit {}", a.title), &e);
            return None;
        }
    };
    let (c, e) = &list[at];
    let word = if e.linux.is_empty() { "uki" } else { "linux" };
    let now = crate::arguments(o, args, &a.dev, bls::options(e)).0.join(" ");
    let files = bls::entry_files(e);
    Some((bls::title(c, e), entry_lines(word, files.first(), &e.initrd, &now)))
}

/// The editor's shell, with the root on `dev` off /mnt until it ends; false when the root cannot go back.
fn shell_on(dev: &Path, console: Option<fn()>) -> bool {
    disk::umount(psboot_core::MNT_C);
    if let Some(open) = console {
        open();
    }
    if let Err(e) = crate::mount(dev) {
        log!("cannot mount {}: {e}", dev.display());
        return false;
    }
    true
}

/// What `l`, `w`, `a` and `s` look for in a menu's items, the first `entries` of them its roots': those are
/// Linux; a plugin's item is what its icon says.
fn kinds(shown: &[ui::Item], entries: usize) -> Vec<char> {
    let of = |i: &ui::Item| match i.look.ids.first().map(String::as_str) {
        Some("windows") => 'w',
        Some("macos") => 'a',
        Some("efi-shell") => 's',
        _ => ' ',
    };
    shown.iter().enumerate().map(|(n, i)| if n < entries { 'l' } else { of(i) }).collect()
}

/// The item of `kinds` (the entries' and items', not Advanced) an entry's own key held for the hidden menu stands
/// for, as systemd-boot looks: a number past them the last, a kind's the first from the `default` on.
fn shortcut(h: ui::Hot, default: usize, at: &[At], kinds: &[char]) -> Option<usize> {
    match typed_key(h, (default + kinds.len()).saturating_sub(1), at, kinds) {
        ui::Typed::Go(i) => Some(i),
        _ => None,
    }
}

/// The power icon's item a key stands for, when the menu has it: the firmware's setup, restart, shut down.
fn power_item(h: ui::Hot) -> Option<Found> {
    let (plugin, n) = match h {
        ui::Hot::Firmware => ("firmware", 0),
        ui::Hot::Restart => ("power", 0),
        _ => ("power", 1),
    };
    items(Place::Power).into_iter().find(|f| f.plugin.name() == plugin && f.n == n)
}

/// A typed key on item `sel` of a menu that is up, its entries at `at` and every item's kind in `kinds`.
fn typed_key(h: ui::Hot, sel: usize, at: &[At], kinds: &[char]) -> ui::Typed {
    use ui::{Hot, Typed};
    let say = |s: String| {
        log!("{s}");
        Typed::Note(s)
    };
    match h {
        Hot::Preferred | Hot::Default => {
            at.get(sel).map_or(Typed::Nothing, |a| say(bli::prefer(&a.name, h == Hot::Preferred)))
        }
        Hot::Longer | Hot::Shorter => say(keys::timeout(h == Hot::Longer)),
        Hot::Version => Typed::Note(keys::version()),
        Hot::Entry(n) => Typed::Go(n.min(kinds.len().saturating_sub(1))),
        Hot::Next(c) => {
            let n = kinds.len();
            (1..=n).map(|i| (sel + i) % n).find(|&i| kinds[i] == c).map_or(Typed::Nothing, Typed::Go)
        }
        Hot::Status | Hot::Help => Typed::End,
        Hot::Firmware | Hot::Restart | Hot::Off if power_item(h).is_some() => Typed::End,
        Hot::Firmware => Typed::Note("The firmware has no setup to restart into.".into()),
        Hot::Restart | Hot::Off => Typed::Nothing,
    }
}

/// A typed key that ended the menu: its page, then the menu as it was (`r`); or the power icon's item, the
/// firmware's setup after a question as in systemd-boot.
fn ended(h: ui::Hot, r: Resume, at: &[At]) -> Pick {
    match (h, power_item(h)) {
        (ui::Hot::Help, _) => ui::read(title(), "Keys", &ui::keys()),
        (ui::Hot::Status, _) => {
            let entries: Vec<(&str, &str)> = at.iter().map(|a| (a.name.as_str(), a.title.as_str())).collect();
            ui::read(title(), "Status", &keys::status(&entries));
        }
        (ui::Hot::Firmware, Some(f)) if !ui::confirm(title(), "Restart into the firmware's setup?", "") => drop(f),
        (_, Some(f)) => return Pick::Item(f.plugin, Place::Power, f.n),
        (_, None) => {}
    }
    Pick::More(vec![], r)
}

#[cfg(test)]
mod plugin_hooks;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_entry_wanted_and_the_preferred_one_with_tries_left() {
        let e = |name: &str, bad| disk::Entry {
            id: format!("id-{name}"),
            name: name.into(),
            title: name.into(),
            look: Default::default(),
            uki_url: None,
            bad,
            program: false,
        };
        let entries = [e("a.conf", false), e("b-2.conf", true), e("b-1.conf", false)];
        let w = |name: &str, good| Want { name: name.into(), good, once: false };
        assert_eq!(entry_at(&entries, &w("B-*", false)), Some(1), "LoaderEntryDefault takes one out of tries");
        assert_eq!(entry_at(&entries, &w("b-*", true)), Some(2), "LoaderEntryPreferred passes it over");
        assert_eq!(
            (entry_at(&entries, &w("id-a.conf", true)), entry_at(&entries, &w("b-2.conf", true))),
            (Some(0), None)
        );
        // The first that names something: the preferred one is out of tries, so the default.
        let at = |wants: &[Want]| match spot(&entries, wants) {
            Some(Spot::Entry(n)) => Some(n),
            _ => None,
        };
        assert_eq!(at(&[w("b-2.conf", true), w("gone.conf", false), w("a*", false)]), Some(0));
        assert_eq!(at(&[w("auto-windows", false)]), None);
    }

    #[test]
    fn an_entrys_own_key_held() {
        use ui::Hot::{Entry, Next};
        let kinds = ['l', 'l', 'w', ' '];
        let key = |h, default| shortcut(h, default, &[], &kinds);
        // The default itself when it is of the kind, else the next; a number past them the last.
        assert_eq!((key(Next('l'), 1), key(Next('l'), 2), key(Next('w'), 0)), (Some(1), Some(0), Some(2)));
        assert_eq!((key(Entry(1), 0), key(Entry(8), 0), key(Next('s'), 0)), (Some(1), Some(3), None));
        assert_eq!(shortcut(Entry(0), 0, &[], &[]), Some(0));
    }
}
