//! Messages and questions on the screen.
use crate::evdev::*;
use crate::input::{Inputs, Key, Term, key, term_key};
use crate::out::{OnScreen, Out, or, safe};
use crate::pointer::Cursor;
use crate::{CONSOLE, look, pad, serial};
use psboot_core::log;
use std::fs::OpenOptions;
use std::time::Duration;

/// A message on the screen, or the console, while something takes a while; gone when dropped.
pub struct Busy {
    _out: Option<OnScreen>,
}

pub fn busy(title: &str, text: &str, note: &str) -> Busy {
    log!("{text}");
    let mut out = OnScreen::open();
    if let Some(out) = &mut out {
        out.prompt(title, text, None, note, None, &Cursor::new(0, 0), &[]);
    }
    Busy { _out: out }
}

/// A message on the screen until Enter, Esc or a pad's button; on the console, only logged.
pub fn tell(title: &str, label: &str, note: &str) {
    log!("{label}");
    let Some(mut out) = OnScreen::open() else { return };
    let mut inputs = Inputs::new(None);
    let mut no_cursor = Cursor::new(0, 0);
    let ok = |&(kind, code, v): &(u16, u16, i32)| {
        kind == EV_KEY
            && v == 1
            && matches!(code, KEY_ESC | KEY_ENTER | KEY_KPENTER | KEY_BACK | pad::SOUTH | pad::EAST | pad::START)
    };
    let mut shown = false;
    loop {
        inputs.scan();
        if out.pad(inputs.pad()) || !shown {
            out.prompt(title, label, None, note, None, &no_cursor, look::TELL);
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
            let keys =
                format!("{}: boot   {}: back", or(inputs.pad(), "Enter", "south"), or(inputs.pad(), "Esc", "east"));
            let text = format!("{}\n\n  {keys}", note.replace('\n', "\n  "));
            let note = if out.pic.is_some() { note } else { &text };
            out.prompt(title, label, None, note, None, &no_cursor, look::CONFIRM);
            shown = true;
        }
        // A key held since the menu repeats: only one pressed now counts.
        let events = inputs.events(Duration::from_millis(100), &mut no_cursor).0;
        let pressed = events.into_iter().filter(|e| e.0 != EV_KEY || e.2 == 1).filter_map(|(t, c, v)| key(t, c, v));
        let keys: Vec<Key> = pressed.chain(inputs.term().into_iter().map(term_key)).collect();
        if let Some(k) = keys.iter().find(|k| matches!(k, Key::Boot | Key::Back)) {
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
    let Some(mut out) = OnScreen::open() else {
        println!("{}", safe(&text.replace('\t', "    ")));
        return;
    };
    let mut inputs = Inputs::new(None);
    let mut no_cursor = Cursor::new(0, 0);
    let (mut first, mut dirty, mut per) = (usize::MAX, true, 1);
    'read: loop {
        if dirty {
            (first, per) = out.page(title, head, text, first);
            dirty = false;
        }
        inputs.scan();
        dirty |= out.pad(inputs.pad());
        for (kind, code, v) in inputs.events(Duration::from_millis(100), &mut no_cursor).0 {
            let before = first;
            match (kind, code, v) {
                (EV_KEY, _, 0) => {}
                (EV_KEY, KEY_ESC | KEY_ENTER | KEY_KPENTER | KEY_BACK, _) => break 'read,
                (EV_KEY, pad::SOUTH | pad::EAST | pad::START | pad::R2, _) => break 'read,
                (EV_KEY, KEY_PAGEUP | pad::L1, _) => first = first.saturating_sub(per),
                (EV_KEY, KEY_PAGEDOWN | pad::R1, _) => first += per,
                _ => match key(kind, code, v) {
                    Some(Key::Up) => first = first.saturating_sub(1),
                    Some(Key::Down) => first += 1,
                    Some(Key::First) => first = 0,
                    Some(Key::Last) => first = usize::MAX,
                    _ => {}
                },
            }
            dirty |= first != before;
        }
    }
}
