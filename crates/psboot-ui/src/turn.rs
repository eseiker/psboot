//! A panel mounted turned in its case (a handheld's): the menu is laid out upright and turned on its way to
//! the screen, by `psboot.rotate=`, else what [`crate::rotate`] was told, else what the kernel knows of the panel.
use psboot_core::{log, option};
use std::sync::atomic::{AtomicU16, Ordering};

/// Quarter turns clockwise, of the picture on the panel.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Turn(u8);

/// What [`crate::rotate`] was told, in degrees; nothing yet when it is no turn.
pub static TOLD: AtomicU16 = AtomicU16::new(u16::MAX);

impl Turn {
    /// Of 0, 90, 180 or 270 degrees clockwise.
    pub fn degrees(d: u16) -> Option<Turn> {
        matches!(d, 0 | 90 | 180 | 270).then_some(Turn((d / 90) as u8))
    }

    /// The option's, else a plugin's; None leaves it to the kernel.
    pub fn wanted() -> Option<Turn> {
        let said = option("rotate").filter(|v| !v.is_empty());
        let turn = said.as_ref().and_then(|v| Turn::degrees(v.parse().ok()?));
        if let (Some(v), None) = (&said, turn) {
            log!("psboot.rotate={v}: not 0, 90, 180 or 270");
        }
        turn.or_else(|| Turn::degrees(TOLD.load(Ordering::Relaxed)))
    }

    /// The turn that undoes this one.
    pub fn back(self) -> Turn {
        Turn((4 - self.0) % 4)
    }

    /// A screen's size for a picture's, or a picture's for a screen's.
    pub fn size(self, w: usize, h: usize) -> (usize, usize) {
        if self.0 % 2 == 1 { (h, w) } else { (w, h) }
    }

    /// Where the pixel (x, y) of a picture `w` by `h` is on the screen.
    pub fn place(self, x: usize, y: usize, w: usize, h: usize) -> (usize, usize) {
        match self.0 {
            1 => (h - 1 - y, x),
            2 => (w - 1 - x, h - 1 - y),
            3 => (y, w - 1 - x),
            _ => (x, y),
        }
    }

    /// A touch on the panel's axis `i` (0: x, 1: y), `f` of the way along it: the picture's axis, and how far along that.
    pub fn touch(self, i: usize, f: f32) -> (usize, f32) {
        match (self.0, i) {
            (0, _) => (i, f),
            (2, _) => (i, 1.0 - f),
            (1, 0) | (3, 1) => (1 - i, 1.0 - f),
            _ => (1 - i, f),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TURNS: [u16; 4] = [0, 90, 180, 270];

    #[test]
    fn pixels() {
        let (w, h) = (5, 3);
        // The picture's corners, clockwise from the top left, and where each is on the panel.
        let corners = [(0, 0), (w - 1, 0), (w - 1, h - 1), (0, h - 1)];
        let on = |d: u16| corners.map(|(x, y)| Turn::degrees(d).unwrap().place(x, y, w, h));
        assert_eq!(on(0), corners);
        assert_eq!(on(90), [(2, 0), (2, 4), (0, 4), (0, 0)]);
        assert_eq!(on(180), [(4, 2), (0, 2), (0, 0), (4, 0)]);
        assert_eq!(on(270), [(0, 4), (0, 0), (2, 0), (2, 4)]);
        for t in TURNS.map(|d| Turn::degrees(d).unwrap()) {
            let (pw, ph) = t.size(w, h);
            assert_eq!(t.back().size(pw, ph), (w, h));
            let mut seen = vec![false; w * h];
            for (x, y) in (0..h).flat_map(|y| (0..w).map(move |x| (x, y))) {
                let (px, py) = t.place(x, y, w, h);
                assert!(px < pw && py < ph && !std::mem::replace(&mut seen[py * pw + px], true));
                assert_eq!(t.back().place(px, py, pw, ph), (x, y));
            }
        }
        assert_eq!((Turn::degrees(45), Turn::degrees(360)), (None, None));
    }

    #[test]
    fn touches() {
        let (w, h) = (800, 480);
        for t in TURNS.map(|d| Turn::degrees(d).unwrap()) {
            let (pw, ph) = t.size(w, h);
            for (x, y) in [(0, 0), (799, 0), (10, 400), (300, 479)] {
                // A finger on the middle of the panel's pixel that shows the picture's (x, y).
                let (px, py) = t.place(x, y, w, h);
                let mut at = [0.0; 2];
                for (i, f) in [(px as f32 + 0.5) / pw as f32, (py as f32 + 0.5) / ph as f32].into_iter().enumerate() {
                    let (axis, f) = t.touch(i, f);
                    at[axis] = f * [w, h][axis] as f32;
                }
                assert!((at[0] - x as f32 - 0.5).abs() < 0.01 && (at[1] - y as f32 - 0.5).abs() < 0.01, "{t:?} {at:?}");
            }
        }
    }
}
