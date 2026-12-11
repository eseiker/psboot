//! The boot menu.
use crate::bind::Hot;
use crate::evdev::{EV_KEY, KEY_LEFTSHIFT, KEY_RIGHTSHIFT};
use crate::input::{Inputs, Key, Term, hot, key, term_hot, term_key};
use crate::out::{Out, menu_tty};
use crate::pointer::Act;
use crate::{beep, quiet, serial};
use psboot_core::debug;
use psboot_core::icon::Look;
use std::time::{Duration, Instant};

#[derive(Clone, Default, PartialEq)]
pub struct Item {
    pub title: String,
    pub root: String,
    pub look: Look,
    /// One of [`choose`]'s small icons in the corner.
    pub tool: bool,
    /// Grey: not connected.
    pub off: bool,
    /// Triangle or E returns [`Choice::Edit`] for it.
    pub edit: bool,
    /// A warning in the corner of its icon: not to be trusted.
    pub warn: bool,
    /// The id systemd-boot gives such an entry (auto-reboot), where it has one: bootctl and systemctl ask for it by this.
    pub id: String,
}

pub enum Choice {
    Boot(usize),
    /// The menu's seconds went by: the entry picked then.
    Waited(usize),
    /// One of the small icons in the corner.
    Tool(usize),
    Shell,
    /// Esc, or a pad's button for it, when [`choose`] was asked to go back.
    Back,
    /// An entry's options, to change before it boots.
    Edit(usize),
    /// [`Menu::news`] said so: what was picked then, and the seconds left of the countdown.
    News(usize, Option<u64>),
    /// [`Menu::hot`] ended the menu, with that picked.
    Hot(Hot, usize),
}

/// What a typed key did ([`Menu::hot`]).
pub enum Typed {
    Nothing,
    /// A line to show until the next key.
    Note(String),
    /// The entry to pick.
    Go(usize),
    /// The menu ends with [`Choice::Hot`].
    End,
}

/// What [`choose`] shows.
pub struct Menu<'a> {
    pub title: &'a str,
    pub entries: &'a [Item],
    /// Small icons for the corner (Wi-Fi, Bluetooth), asked again each second.
    pub tools: &'a dyn Fn() -> Vec<Item>,
    /// The entry picked at first.
    pub default: usize,
    /// Seconds without input until the picked entry is taken; none: no countdown.
    pub secs: Option<u64>,
    /// Lines under the corner's icons, asked again each second.
    pub notes: &'a dyn Fn() -> Vec<String>,
    /// Esc returns [`Choice::Back`].
    pub back: bool,
    /// Asked each second: true ends the menu with [`Choice::News`], for one with other entries.
    pub news: &'a dyn Fn() -> bool,
    /// What a typed key does on what is picked, while the menu is up.
    pub hot: &'a dyn Fn(Hot, usize) -> Typed,
}

impl Default for Menu<'_> {
    fn default() -> Self {
        Menu {
            title: "",
            entries: &[],
            tools: &Vec::new,
            default: 0,
            secs: None,
            notes: &Vec::new,
            back: false,
            news: &|| false,
            hot: &|_, _| Typed::Nothing,
        }
    }
}

thread_local! {
    /// The menu's screen while it is drawn again with what came.
    static KEPT: std::cell::RefCell<Option<Out>> = const { std::cell::RefCell::new(None) };
}

/// Shows the entries until one is picked, or the menu's seconds go by without input.
pub fn choose(menu: Menu) -> Choice {
    let Menu { title, entries, tools, default, secs, notes, back, news, hot: typed } = menu;
    let n = entries.len();
    let mut items = entries.to_vec();
    let pick = |i: usize| if i < n { Choice::Boot(i) } else { Choice::Tool(i - n) };
    let Some((tty, screen)) = menu_tty() else { return Choice::Boot(default) };
    // The screen the menu had when it went for news: shown again without going back to the console.
    let mut out = KEPT.with(|k| k.borrow_mut().take()).unwrap_or_else(|| Out::new(tty, screen));
    let mut cur = out.cursor();
    let mut inputs = Inputs::new(serial().then(Term::open).flatten());
    inputs.scan();
    out.pad(inputs.pad());
    let (start, mut sel, mut counting) = (Instant::now(), default, secs.is_some());
    let (mut shown, mut beeped) = (None, None);
    // What the picture has: drawn again only when that changes, a big screen taking a while.
    let mut drawn = None;
    // What a typed key said, until the next key.
    let (mut note, mut shift) = (None::<String>, false);
    let choice = loop {
        let left = counting.then(|| secs.unwrap_or(0).saturating_sub(start.elapsed().as_secs()));
        if left == Some(0) {
            break if sel < n { Choice::Waited(sel) } else { pick(sel) };
        }
        // How much of the countdown is left, for its ring.
        let part = secs.filter(|_| counting).map(|s| 1.0 - start.elapsed().as_secs_f32() / (s as f32).max(1.0));
        // Each second too, for the notes and icons.
        let now = (sel, left, start.elapsed().as_secs());
        if shown != Some(now) {
            if news() {
                break Choice::News(sel, left);
            }
            items.truncate(n);
            items.extend(tools().into_iter().map(|t| Item { tool: true, ..t }));
            sel = sel.min(items.len().saturating_sub(1));
            let notes: Vec<String> = notes().into_iter().chain(note.clone()).collect();
            let has = Some((sel, left, items.clone(), notes.clone()));
            if shown.is_none() || drawn != has {
                let t = Instant::now();
                out.draw(title, &items, sel, left.zip(part), &notes, back, &cur);
                debug!("menu drawn in {} ms", t.elapsed().as_millis());
                drawn = has;
            }
            shown = Some(now);
        }
        // Between the seconds the ring alone, so that it turns evenly.
        let even = part.is_some_and(|p| out.ring(p, &cur));
        // systemd-boot's beeps, as many as the picked entry's place: each second of the countdown, and at a key.
        if beeped != Some((sel, left)) {
            beep::beep(sel + 1);
            beeped = Some((sel, left));
        }
        // A pad that just connected counts as input.
        if inputs.scan() {
            counting = false;
        }
        if out.pad(inputs.pad()) {
            shown = None;
        }
        let mut picked = None;
        let (events, acts) = inputs.events(Duration::from_millis(if even { 33 } else { 100 }), &mut cur);
        if !acts.is_empty() {
            counting = false;
            // Pointing picks the entry under the cursor, clicking boots it.
            match out.hit(&cur) {
                Some(i) if acts.iter().any(|a| matches!(a, Act::Click)) => picked = Some(pick(i)),
                Some(i) if i != sel => sel = i,
                _ => {
                    let t = Instant::now();
                    out.point(&cur);
                    if t.elapsed() > Duration::from_millis(8) {
                        debug!("cursor drawn in {} ms", t.elapsed().as_millis());
                    }
                }
            }
        }
        let mut keys = vec![];
        for (t, c, v) in events {
            if t == EV_KEY && matches!(c, KEY_LEFTSHIFT | KEY_RIGHTSHIFT) {
                shift = v != 0;
            }
            keys.extend(key(t, c, v).map(|k| (k, hot(t, c, v, shift), v == 2)));
        }
        keys.extend(inputs.term().into_iter().map(|k| (term_key(k), term_hot(k), false)));
        for (k, h, held) in keys {
            counting = false;
            if !held {
                beeped = None;
            }
            // The key that brought the line, held, leaves it.
            if !held && note.take().is_some() {
                shown = None;
            }
            match k {
                Key::Up => sel = out.step(sel, items.len(), false),
                Key::Down => sel = out.step(sel, items.len(), true),
                Key::Left => sel = sel.saturating_sub(1),
                Key::Right => sel = (sel + 1).min(items.len().saturating_sub(1)),
                Key::First => sel = 0,
                Key::Last => sel = items.len().saturating_sub(1),
                Key::Boot => picked = Some(pick(sel)),
                Key::Shell => picked = Some(Choice::Shell),
                Key::Back if back => picked = Some(Choice::Back),
                Key::Back => {}
                Key::Edit if sel < n && items[sel].edit => picked = Some(Choice::Edit(sel)),
                Key::Other => match h.map_or(Typed::Nothing, |h| typed(h, sel)) {
                    Typed::Nothing => {}
                    Typed::Note(n) => (note, shown) = (Some(n), None),
                    Typed::Go(i) => sel = i.min(items.len().saturating_sub(1)),
                    Typed::End => picked = h.map(|h| Choice::Hot(h, sel)),
                },
                Key::Edit => {}
            }
        }
        if let Some(p) = picked {
            break p;
        }
    };
    beep::stop();
    if matches!(choice, Choice::News(..)) {
        KEPT.with(|k| *k.borrow_mut() = Some(out));
        return choice;
    }
    out.done();
    quiet(false);
    choice
}

/// The one corner icon of a list of what was found: look again.
pub fn again() -> Vec<Item> {
    let look = Look::system("refresh", "Search again", crate::accent::SYSTEM);
    vec![Item { title: "Search again".into(), look, ..Default::default() }]
}
