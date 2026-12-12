//! Messages and questions on the screen.
use crate::bind::{self, Read};
use crate::evdev::*;
use crate::input::{Inputs, Key, Term};
use crate::out::{OnScreen, Out, or, safe};
use crate::pointer::Cursor;
use crate::{CONSOLE, serial};
use psboot_core::log;
use std::fs::OpenOptions;
use std::time::Duration;

/// A message on the screen, or the console, while something takes a while; gone when dropped.
pub struct Busy {
    out: Option<OnScreen>,
}

pub fn busy(title: &str, text: &str, note: &str) -> Busy {
    let mut b = Busy { out: OnScreen::open() };
    b.say(title, text, note);
    b
}

impl Busy {
    /// Another message, on the same screen: no console in between.
    pub fn say(&mut self, title: &str, text: &str, note: &str) {
        log!("{text}");
        if let Some(out) = &mut self.out {
            out.prompt(title, text, None, note, None, &Cursor::new(0, 0), &[]);
        }
    }
}

/// A message on the screen until Enter, Esc or a pad's button; on the console, only logged.
pub fn tell(title: &str, label: &str, note: &str) {
    log!("{label}");
    let Some(mut out) = OnScreen::open() else { return };
    let mut inputs = Inputs::new(None);
    let mut no_cursor = Cursor::new(0, 0);
    let ok = |&(kind, code, v): &(u16, u16, i32)| kind == EV_KEY && v == 1 && bind::TELL.event(kind, code, v).is_some();
    let mut shown = false;
    loop {
        inputs.scan();
        if out.pad(inputs.pad()) || !shown {
            out.prompt(title, label, None, note, None, &no_cursor, &bind::TELL.hints(0));
            shown = true;
        }
        if inputs.events(Duration::from_millis(100), &mut no_cursor).0.iter().any(ok) {
            break;
        }
    }
}

/// A question on the screen, or the console without one: true for Enter or a pad's button for it, false for Esc.
pub fn confirm(title: &str, label: &str, note: &str) -> bool {
    log!("{label}");
    let mut screen = OnScreen::open();
    let mut console = match screen {
        Some(_) => None,
        None => OpenOptions::new().write(true).open(CONSOLE).ok().map(Out::text),
    };
    let Some(out) = screen.as_deref_mut().or(console.as_mut()) else { return false };
    let mut inputs = Inputs::new(serial().then(Term::open).flatten());
    let mut no_cursor = Cursor::new(0, 0);
    let mut shown = false;
    let yes = loop {
        inputs.scan();
        if out.pad(inputs.pad()) || !shown {
            // Text has no hints: the keys go under the note.
            let or = |key, act| or(inputs.pad(), key, bind::CONFIRM.on(act));
            let keys = format!("{}: boot   {}: back", or("Enter", Key::Boot), or("Esc", Key::Back));
            let text = format!("{}\n\n  {keys}", note.replace('\n', "\n  "));
            let note = if out.pic.is_some() { note } else { &text };
            out.prompt(title, label, None, note, None, &no_cursor, &bind::CONFIRM.hints(0));
            shown = true;
        }
        // A key held since the menu repeats: only one pressed now counts.
        let events = inputs.events(Duration::from_millis(100), &mut no_cursor).0;
        let pressed = events.into_iter().filter(|e| e.0 != EV_KEY || e.2 == 1);
        let pressed = pressed.filter_map(|(t, c, v)| bind::CONFIRM.event(t, c, v));
        let keys: Vec<Key> = pressed.chain(inputs.term().into_iter().filter_map(|k| bind::CONFIRM.term(k))).collect();
        if let Some(k) = keys.first() {
            break *k == Key::Boot;
        }
    };
    if let Some(c) = &mut console {
        c.done();
    }
    yes
}

/// Text to read on the screen, from its end, scrolled with the arrows or d-pad and a page at a time, until
/// Enter, Esc or a pad's button; on the console, only printed.
pub fn show(title: &str, head: &str, text: &str) {
    page(title, head, text, false)
}

/// [`show`] from the text's start; the serial console's menu waits for a key before it draws over it.
pub fn read(title: &str, head: &str, text: &str) {
    page(title, head, text, true)
}

fn page(title: &str, head: &str, text: &str, top: bool) {
    let mut no_cursor = Cursor::new(0, 0);
    let Some(mut out) = OnScreen::open() else {
        println!("{}", safe(&text.replace('\t', "    ")));
        if let Some(term) = (top && serial()).then(Term::open).flatten() {
            println!("\n  Any key: back");
            let mut inputs = Inputs::new(Some(term));
            while inputs.term().is_empty() {
                inputs.events(Duration::from_millis(200), &mut no_cursor);
            }
        }
        return;
    };
    let mut inputs = Inputs::new(None);
    let (mut first, mut dirty, mut per) = (if top { 0 } else { usize::MAX }, true, 1);
    'read: loop {
        if dirty {
            (first, per) = out.page(title, head, text, first);
            dirty = false;
        }
        inputs.scan();
        dirty |= out.pad(inputs.pad());
        for (kind, code, v) in inputs.events(Duration::from_millis(100), &mut no_cursor).0 {
            let before = first;
            match bind::READ.event(kind, code, v) {
                Some(Read::Done) => break 'read,
                Some(Read::PageUp) => first = first.saturating_sub(per),
                Some(Read::PageDown) => first += per,
                Some(Read::Up) => first = first.saturating_sub(1),
                Some(Read::Down) => first += 1,
                Some(Read::First) => first = 0,
                Some(Read::Last) => first = usize::MAX,
                None => {}
            }
            dirty |= first != before;
        }
    }
}
