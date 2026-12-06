//! A cursor moved by mice, touchpads (a pad's too), tablets and
//! touch screens; clicks from their buttons and from taps.
use crate::evdev::{self, *};
use crate::turn::Turn;
use std::fs::File;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub struct Axis {
    min: i32,
    max: i32,
    res: i32,
}

#[derive(Clone, Copy)]
pub enum Kind {
    /// Keys and pads only: their sticks move nothing.
    None,
    Mouse,
    /// Absolute, over all of the picture: QEMU's tablet.
    Tablet([Axis; 2]),
    /// Absolute, the panel's own: a touch screen.
    Touch([Axis; 2]),
    /// Relative while touched.
    Touchpad([Axis; 2]),
}

fn axis(f: &File, code: u16) -> Axis {
    let [_, min, max, _, _, res] = evdev::abs_info(f, code);
    Axis { min, max: max.max(min + 1), res }
}

pub fn kind(f: &File) -> Kind {
    let (keys, rel, abs, props) =
        (evdev::bits(f, EV_KEY), evdev::bits(f, EV_REL), evdev::bits(f, EV_ABS), evdev::props(f));
    if has(&keys, BTN_JOYSTICK) || has(&keys, BTN_SOUTH) || has(&props, INPUT_PROP_ACCELEROMETER) {
        return Kind::None;
    }
    if has(&rel, REL_X) && has(&rel, REL_Y) {
        return Kind::Mouse;
    }
    if !(has(&abs, ABS_X) && has(&abs, ABS_Y)) || !(has(&keys, BTN_LEFT) || has(&keys, BTN_TOUCH)) {
        return Kind::None;
    }
    let xy = [axis(f, ABS_X), axis(f, ABS_Y)];
    if has(&props, INPUT_PROP_DIRECT) {
        Kind::Touch(xy)
    } else if has(&keys, BTN_TOOL_FINGER) || has(&props, INPUT_PROP_POINTER) {
        Kind::Touchpad(xy)
    } else {
        Kind::Tablet(xy)
    }
}

/// One device's touch.
#[derive(Default)]
pub struct Track {
    last: [Option<i32>; 2],
    down: Option<Instant>,
    moved: f32,
    /// The pad was pressed down during this touch.
    pressed: bool,
    click: bool,
}

pub struct Cursor {
    pub x: f32,
    pub y: f32,
    pub shown: bool,
    w: f32,
    h: f32,
    /// How the picture is turned on the panel, for touches on it.
    turn: Turn,
}

pub enum Act {
    Moved,
    Click,
}

impl Cursor {
    pub fn new(w: usize, h: usize) -> Cursor {
        Cursor { x: w as f32 / 2.0, y: h as f32 / 2.0, shown: false, w: w as f32, h: h as f32, turn: Turn::default() }
    }

    pub fn turned(self, turn: Turn) -> Cursor {
        Cursor { turn, ..self }
    }

    fn go(&mut self, x: f32, y: f32) -> Act {
        (self.x, self.y, self.shown) = (x.clamp(0.0, self.w - 1.0), y.clamp(0.0, self.h - 1.0), true);
        Act::Moved
    }

    /// One event of a device of `kind`: type, code, value.
    pub fn event(&mut self, kind: Kind, t: &mut Track, (ty, code, v): (u16, u16, i32)) -> Option<Act> {
        if self.w == 0.0 {
            return None;
        }
        let s = crate::gfx::scale(self.h);
        match (kind, ty, code) {
            // A click goes where the frame's moves went.
            (_, EV_SYN, SYN_REPORT) if std::mem::take(&mut t.click) => Some(Act::Click),
            (Kind::None, ..) => None,
            (_, EV_KEY, BTN_LEFT) => {
                t.pressed |= v == 1;
                t.click |= v == 1;
                None
            }
            (Kind::Mouse, EV_REL, REL_X | REL_Y) => {
                let d = v as f32 * s * (1.0 + (v.abs() as f32 / 10.0).min(2.0));
                Some(if code == REL_X { self.go(self.x + d, self.y) } else { self.go(self.x, self.y + d) })
            }
            (Kind::Tablet(a) | Kind::Touch(a), EV_ABS, ABS_X | ABS_Y) => {
                let (i, a) = (code as usize, a[code as usize]);
                let f = (v - a.min) as f32 / (a.max - a.min) as f32;
                let (i, f) = if matches!(kind, Kind::Touch(_)) { self.turn.touch(i, f) } else { (i, f) };
                Some(if i == 0 { self.go(f * self.w, self.y) } else { self.go(self.x, f * self.h) })
            }
            (Kind::Tablet(_) | Kind::Touch(_), EV_KEY, BTN_TOUCH) => {
                t.click |= v == 1;
                None
            }
            (Kind::Touchpad(a), EV_ABS, ABS_X | ABS_Y) => {
                let i = code as usize;
                let last = t.last[i].replace(v)?;
                // 1.5 screen widths across the pad; the same per mm both ways when it says how many units are one.
                let kx = 1.5 * self.w / (a[0].max - a[0].min) as f32;
                let k =
                    if i == 1 && a[0].res > 0 && a[1].res > 0 { kx * a[0].res as f32 / a[1].res as f32 } else { kx };
                let d = (v - last) as f32 * k;
                t.moved += d.abs();
                Some(if i == 0 { self.go(self.x + d, self.y) } else { self.go(self.x, self.y + d) })
            }
            (Kind::Touchpad(_), EV_KEY, BTN_TOUCH) => {
                if v == 1 {
                    (t.down, t.moved, t.pressed) = (Some(Instant::now()), 0.0, false);
                } else {
                    t.last = [None; 2];
                    // A tap, unless the pad was pressed down.
                    let tap = t.down.take().is_some_and(|d| d.elapsed() < Duration::from_millis(250));
                    t.click |= tap && t.moved < 20.0 * s && !t.pressed;
                }
                None
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(c: &mut Cursor, k: Kind, t: &mut Track, evs: &[(u16, u16, i32)]) -> Vec<bool> {
        evs.iter().filter_map(|&e| c.event(k, t, e)).map(|a| matches!(a, Act::Click)).collect()
    }

    #[test]
    fn mouse() {
        let (mut c, mut t) = (Cursor::new(1920, 1080), Track::default());
        let acts = run(&mut c, Kind::Mouse, &mut t, &[(2, 0, 5), (2, 1, -5), (0, 0, 0), (1, BTN_LEFT, 1), (0, 0, 0)]);
        assert_eq!(acts, [false, false, true]);
        assert_eq!((c.x, c.y), (960.0 + 7.5, 540.0 - 7.5));
        run(&mut c, Kind::Mouse, &mut t, &[(2, 0, -100_000)]);
        assert_eq!(c.x, 0.0);
    }

    #[test]
    fn tablet() {
        let a = Axis { min: 0, max: 32767, res: 0 };
        let (mut c, mut t) = (Cursor::new(1920, 1080), Track::default());
        let acts = run(&mut c, Kind::Tablet([a; 2]), &mut t, &[(1, BTN_TOUCH, 1), (3, 0, 32767), (3, 1, 0), (0, 0, 0)]);
        assert_eq!(acts, [false, false, true]);
        assert_eq!((c.x, c.y), (1919.0, 0.0));
    }

    #[test]
    fn touch() {
        // A panel 800 by 1280, its right side up: the picture is 1280 by 800.
        let (x, y) = (Axis { min: 0, max: 799, res: 0 }, Axis { min: 0, max: 1279, res: 0 });
        let at = |degrees, k: fn([Axis; 2]) -> Kind, px, py| {
            let turn = Turn::degrees(degrees).unwrap();
            let (w, h) = turn.size(800, 1280);
            let (mut c, mut t) = (Cursor::new(w, h).turned(turn), Track::default());
            let acts = run(&mut c, k([x, y]), &mut t, &[(1, BTN_TOUCH, 1), (3, 0, px), (3, 1, py), (0, 0, 0)]);
            assert_eq!(acts, [false, false, true]);
            (c.x.round(), c.y.round())
        };
        // The panel's top right corner, then a finger a quarter along its top and a tenth down its side.
        assert_eq!(at(90, Kind::Touch, 799, 0), (0.0, 0.0));
        assert_eq!(at(0, Kind::Touch, 200, 128), (200.0, 128.0));
        assert_eq!(at(90, Kind::Touch, 200, 128), (128.0, 600.0));
        assert_eq!(at(180, Kind::Touch, 200, 128), (600.0, 1152.0));
        assert_eq!(at(270, Kind::Touch, 200, 128), (1152.0, 200.0));
        // A tablet's are the picture's.
        assert_eq!(at(90, Kind::Tablet, 200, 128), (320.0, 80.0));
    }

    #[test]
    fn touchpad() {
        let a = Axis { min: 0, max: 1919, res: 0 };
        let k = Kind::Touchpad([a; 2]);
        let (mut c, mut t) = (Cursor::new(1920, 1080), Track::default());
        // The first point of a touch moves nothing; a tap clicks.
        let acts = run(&mut c, k, &mut t, &[(1, BTN_TOUCH, 1), (3, 0, 900), (3, 1, 500), (0, 0, 0)]);
        assert!(acts.is_empty());
        let acts = run(&mut c, k, &mut t, &[(3, 0, 902), (0, 0, 0), (1, BTN_TOUCH, 0), (0, 0, 0)]);
        assert_eq!(acts, [false, true]);
        // A swipe does not.
        let acts = run(&mut c, k, &mut t, &[(1, BTN_TOUCH, 1), (3, 0, 100), (3, 0, 400), (1, BTN_TOUCH, 0), (0, 0, 0)]);
        assert_eq!(acts, [false]);
        // Pressing the pad clicks once.
        let press = [(1, BTN_TOUCH, 1), (1, BTN_LEFT, 1), (0, 0, 0), (1, BTN_LEFT, 0), (1, BTN_TOUCH, 0), (0, 0, 0)];
        assert_eq!(run(&mut c, k, &mut t, &press), [true]);
    }
}
