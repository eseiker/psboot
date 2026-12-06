use std::cmp::Ordering;

/// UAPI version order, as systemd's strverscmp_improved: `~` sorts first, even before the end, then `-`, `^`
/// and `.`; digit runs compare as numbers and beat letter runs; other characters only separate.
pub(super) fn vercmp(a: &str, b: &str) -> Ordering {
    fn valid(c: &u8) -> bool {
        c.is_ascii_alphanumeric() || b"~-^.".contains(c)
    }
    /// The one that has `c` next and the other not is older; both do: it is skipped.
    fn prefix(a: &mut &[u8], b: &mut &[u8], c: u8) -> Ordering {
        let o = (a.first() != Some(&c)).cmp(&(b.first() != Some(&c)));
        if o.is_eq() && a.first() == Some(&c) {
            (*a, *b) = (&a[1..], &b[1..]);
        }
        o
    }
    fn run(s: &[u8], f: fn(&u8) -> bool) -> (&[u8], &[u8]) {
        s.split_at(s.iter().take_while(|c| f(c)).count())
    }
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        a = &a[a.iter().take_while(|c| !valid(c)).count()..];
        b = &b[b.iter().take_while(|c| !valid(c)).count()..];
        let o = prefix(&mut a, &mut b, b'~');
        if o.is_ne() {
            return o;
        }
        if a.is_empty() || b.is_empty() {
            return a.first().cmp(&b.first());
        }
        for c in *b"-^." {
            let o = prefix(&mut a, &mut b, c);
            if o.is_ne() {
                return o;
            }
        }
        let numeric = a.first().is_some_and(u8::is_ascii_digit) || b.first().is_some_and(u8::is_ascii_digit);
        let ((sa, ra), (sb, rb)) = if numeric {
            (run(a, u8::is_ascii_digit), run(b, u8::is_ascii_digit))
        } else {
            (run(a, u8::is_ascii_alphabetic), run(b, u8::is_ascii_alphabetic))
        };
        let o = if numeric {
            let zeros = |s: &[u8]| s.iter().take_while(|&&c| c == b'0').count();
            let (na, nb) = (&sa[zeros(sa)..], &sb[zeros(sb)..]);
            (!sa.is_empty()).cmp(&!sb.is_empty()).then(na.len().cmp(&nb.len())).then(na.cmp(nb))
        } else {
            sa.cmp(sb)
        };
        if o.is_ne() {
            return o;
        }
        (a, b) = (ra, rb);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_order() {
        use Ordering::{Equal, Greater, Less};
        // systemd's test-string-util, oldest first.
        let order = [
            "~1",
            "",
            "ab",
            "abb",
            "abc",
            "0001",
            "002",
            "12",
            "122",
            "122.9",
            "123~rc1",
            "123",
            "123-a",
            "123-a.1",
            "123-a1",
            "123-a1.1",
            "123-3",
            "123-3.1",
            "123^patch1",
            "123^1",
            "123.a-1",
            "123.1-1",
            "123a-1",
            "124",
        ];
        for (i, a) in order.iter().enumerate() {
            assert_eq!(vercmp(a, a), Equal, "{a}");
            for b in &order[i + 1..] {
                assert_eq!((vercmp(a, b), vercmp(b, a)), (Less, Greater), "{a} before {b}");
            }
        }
        for (a, b, o) in [
            ("123.45-67.88", "123.45-67.89", Less),
            ("123.45-67.ab", "123.45-67.89", Less),
            ("123~rc1-99.99", "123-45.67.89", Less),
            ("123^aa2-67.89", "123aa2-67.89", Less),
            ("123.aa2-67.89", "123aa2-67.89", Less),
            ("123_aa2-67.89", "123aa+2-67.89", Equal),
            ("123.", "123", Greater),
            ("12_3", "123", Less),
            ("12_3", "12.3", Greater),
            ("123..0", "123.0", Less),
            ("_0_", "0", Equal),
            ("", "_", Equal),
            ("", "~", Greater),
            ("007", "7", Equal),
            ("6.9.12", "6.10.0", Less),
            ("6.2.0-100", "6.2.0-99", Greater),
            ("44.20260101.0", "44.20251231.3", Greater),
            ("fc44", "fc9", Greater),
            ("1.a", "1.1", Less),
        ] {
            assert_eq!((vercmp(a, b), vercmp(b, a)), (o, o.reverse()), "{a} and {b}");
        }
    }
}
