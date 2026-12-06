/// A pattern's parts, as systemd-boot's efi_fnmatch reads them: `*`, `?`, `[...]` with ranges, `\` escapes.
enum Part {
    Star,
    Any,
    Set(Vec<(u8, u8)>),
}

/// The parts of `p`; None when it is cut short (a trailing `\`, an unclosed `[`), which matches nothing.
fn parts(p: &[u8]) -> Option<Vec<Part>> {
    let mut v = vec![];
    let mut i = 0;
    while let Some(&c) = p.get(i) {
        v.push(match c {
            b'*' => Part::Star,
            b'?' => Part::Any,
            b'\\' => {
                i += 1;
                Part::Set(vec![(*p.get(i)?, p[i])])
            }
            b'[' => {
                let (mut set, mut first, mut range) = (vec![], true, true);
                loop {
                    i += 1;
                    match *p.get(i)? {
                        b'\\' => {
                            i += 1;
                            set.push((*p.get(i)?, p[i]));
                            range = true;
                        }
                        b']' if !first => break,
                        // A range unless `-` is first or last; ranges do not chain: [a-c-f] is [-abcf].
                        b'-' if range && !first && p.get(i + 1) != Some(&b']') => {
                            let low = p[i - 1];
                            i += 1 + usize::from(p.get(i + 1) == Some(&b'\\'));
                            set.push((low, *p.get(i)?));
                            range = false;
                        }
                        c => {
                            set.push((c, c));
                            range = true;
                        }
                    }
                    first = false;
                }
                Part::Set(set)
            }
            c => Part::Set(vec![(c, c)]),
        });
        i += 1;
    }
    Some(v)
}

/// Whether `p` matches all of `s`: two pointers, going back only to the last `*`, so never exponential.
pub(super) fn glob(p: &[u8], s: &[u8]) -> bool {
    let Some(p) = parts(p) else { return false };
    let one = |part: &Part, c: u8| match part {
        Part::Star => false,
        Part::Any => true,
        Part::Set(set) => set.iter().any(|&(lo, hi)| (lo..=hi).contains(&c)),
    };
    let (mut i, mut j, mut star) = (0, 0, None);
    while j < s.len() {
        match p.get(i) {
            Some(Part::Star) => {
                star = Some((i + 1, j));
                i += 1;
            }
            Some(part) if one(part, s[j]) => (i, j) = (i + 1, j + 1),
            _ => match star {
                Some((after, from)) => {
                    star = Some((after, from + 1));
                    (i, j) = (after, from + 1);
                }
                None => return false,
            },
        }
    }
    p[i..].iter().all(|x| matches!(x, Part::Star))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns() {
        assert!(glob(b"a?c*", b"abcdef") && !glob(b"a?c", b"ac"));
        assert!(glob(b"*", b"") && glob(b"a**b", b"ab") && !glob(b"a*b", b"abc") && glob(b"*b*", b"abc"));
        assert!(glob(b"[a-c]x", b"bx") && !glob(b"[a-c]x", b"dx") && glob(b"[]]", b"]") && glob(b"[a-]", b"-"));
        assert!(glob(b"[a-c-f]", b"-") && !glob(b"[a-c-f]", b"e") && glob(b"[\\]]", b"]"));
        assert!(glob(b"\\*", b"*") && !glob(b"\\*", b"a") && !glob(b"a\\", b"a") && !glob(b"[ab", b"a"));
        // Not exponential: 30 stars over 200 bytes that do not match.
        let (p, s) = ([b"a*".repeat(30), b"b".to_vec()].concat(), vec![b'a'; 200]);
        assert!(!glob(&p, &s));
    }
}
