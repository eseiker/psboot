//! A keyboard on the screen, for typing with a game pad (or a mouse): a US
//! layout in rows of key-wide units, and a row of Shift, Space, Delete, Done.
use crate::input::Key;

pub(crate) const ROWS: [(&str, &str); 4] = [
    ("1234567890-=", "!@#$%^&*()_+"),
    ("qwertyuiop[]", "QWERTYUIOP{}"),
    ("asdfghjkl;'`", "ASDFGHJKL:\"~"),
    ("\\zxcvbnm,./", "|ZXCVBNM<>?"),
];

/// The last row: what each key does, its name, where it starts and how wide it is.
const LAST: [(Press, &str, f32, f32); 4] = [
    (Press::Shift, "Shift", 0.0, 2.5),
    (Press::Char(' '), "Space", 2.5, 5.0),
    (Press::Delete, "Delete", 7.5, 2.5),
    (Press::Done, "Done", 10.0, 2.0),
];

/// How many units wide the keyboard is.
pub const WIDTH: f32 = 12.0;
pub const HEIGHT: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Press {
    Char(char),
    Shift,
    Delete,
    Done,
}

#[derive(Default)]
pub struct Osk {
    pub row: usize,
    pub col: usize,
    pub shift: bool,
}

/// A key: its row, left edge and width in units, label, and what it does.
pub struct Cap {
    pub row: usize,
    pub x: f32,
    pub w: f32,
    pub label: String,
    pub press: Press,
}

impl Osk {
    /// Every key, row by row.
    pub fn caps(&self) -> Vec<Cap> {
        let mut v = vec![];
        for (row, (plain, shifted)) in ROWS.iter().enumerate() {
            let keys = if self.shift { shifted } else { plain };
            let x0 = (WIDTH - keys.chars().count() as f32) / 2.0;
            for (i, c) in keys.chars().enumerate() {
                v.push(Cap { row, x: x0 + i as f32, w: 1.0, label: c.to_string(), press: Press::Char(c) });
            }
        }
        for (press, label, x, w) in LAST {
            v.push(Cap { row: ROWS.len(), x, w, label: label.into(), press });
        }
        v
    }

    fn row(&self, row: usize) -> Vec<Cap> {
        let row = row.min(HEIGHT - 1);
        self.caps().into_iter().filter(|c| c.row == row).collect()
    }

    /// The key picked now.
    pub fn at(&self) -> Cap {
        let mut r = self.row(self.row);
        let i = self.col.min(r.len() - 1);
        r.swap_remove(i)
    }

    /// Moves along a row (round), or to the nearest key in the row above or below.
    pub fn step(&mut self, k: &Key) {
        let n = self.row(self.row).len();
        match k {
            Key::Left => self.col = (self.col.min(n - 1) + n - 1) % n,
            Key::Right => self.col = (self.col.min(n - 1) + 1) % n,
            Key::Up | Key::Down => {
                let here = self.at();
                let mid = here.x + here.w / 2.0;
                self.row =
                    if matches!(k, Key::Up) { (self.row + HEIGHT - 1) % HEIGHT } else { (self.row + 1) % HEIGHT };
                let next = self.row(self.row);
                self.col = (0..next.len())
                    .min_by(|&a, &b| {
                        let d = |i: usize| (next[i].x + next[i].w / 2.0 - mid).abs();
                        d(a).total_cmp(&d(b))
                    })
                    .unwrap_or(0);
            }
            _ => {}
        }
    }

    /// Picks key `i` of [`Osk::caps`].
    pub fn select(&mut self, i: usize) {
        let caps = self.caps();
        if let Some(k) = caps.get(i) {
            self.row = k.row;
            self.col = caps[..i].iter().filter(|c| c.row == k.row).count();
        }
    }

    /// Presses the picked key: typed text, or what else it does (Shift is done here).
    pub fn press(&mut self) -> Press {
        let p = self.at().press;
        if p == Press::Shift {
            self.shift = !self.shift;
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves() {
        let mut o = Osk::default();
        assert_eq!(o.press(), Press::Char('1'));
        o.step(&Key::Left);
        assert_eq!(o.at().label, "=");
        o.step(&Key::Down);
        assert_eq!(o.at().label, "]");
        o.step(&Key::Down);
        o.step(&Key::Down);
        assert_eq!(o.at().label, "/");
        o.step(&Key::Down);
        assert_eq!(o.at().label, "Done");
        o.step(&Key::Left);
        assert_eq!(o.press(), Press::Delete);
        o.step(&Key::Left);
        o.step(&Key::Left);
        assert_eq!(o.press(), Press::Shift);
        o.step(&Key::Up);
        assert_eq!((o.at().label.as_str(), o.shift), ("|", true));
        o.step(&Key::Down);
        o.step(&Key::Down);
        assert_eq!(o.at().label, "@");
        o.row = HEIGHT + 3;
        o.step(&Key::Right);
        assert_eq!(o.at().row, HEIGHT - 1);
    }
}
