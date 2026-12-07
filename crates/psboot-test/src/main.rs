//! Helpers for tests/qemu.sh: `cpio`, `said`, `serial-keys`, `qemu-shots`, `qemu-logo`.

mod cpio;
mod qmp;
mod shots;

use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;
use std::thread::sleep;
use std::time::{Duration, Instant};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["cpio"] => cpio::run(),
        ["said", log] => std::fs::read(log).map_err(|e| format!("{log}: {e}")).map(|l| {
            // A reader that has what it looked for (grep -q) closes the pipe.
            let _ = std::io::stdout().write_all(said(&String::from_utf8_lossy(&l)).as_bytes());
        }),
        ["serial-keys", socket, keys, ref more @ ..] if more.len() % 2 == 0 => serial_keys(socket, keys, more),
        ["qemu-shots", qmp, serial, out, ref keys @ ..] if keys.len() < 2 => {
            shots::run(qmp, serial, out, keys.first().copied())
        }
        ["qemu-logo", qmp, serial, out] => shots::logo(qmp, serial, out),
        _ => Err("usage: psboot-test cpio < list | said <serial log> | qemu-shots <qmp socket> <serial log> <out> \
                  [<key>,...] | qemu-logo <qmp socket> <serial log> <out> | serial-keys <socket> <keys> \
                  [<text> <keys>]..."
            .into()),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

pub type Result<T = ()> = std::result::Result<T, String>;

pub fn connect(path: &str) -> Result<UnixStream> {
    for _ in 0..100 {
        if let Ok(s) = UnixStream::connect(path) {
            return Ok(s);
        }
        sleep(Duration::from_millis(100));
    }
    Err(format!("{path}: no socket"))
}

/// What psboot and the systems it boots wrote to a serial console: `log` without the kernel's own lines
/// ("[    3.402587] ...\n"), which come in the middle of theirs. psboot's lines in the kernel's log (psboot.quiet=1)
/// stay, each a line of its own.
pub fn said(log: &str) -> String {
    let stamp = |t: &str| {
        let digits = |n: &str| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit());
        t.trim_start().split_once('.').is_some_and(|(a, b)| digits(a) && digits(b))
    };
    let mut out = String::with_capacity(log.len());
    let mut rest = log;
    while let Some(i) = rest.find('[') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some((_, text)) = after.split_once("] ").filter(|(t, _)| stamp(t)) else {
            out.push('[');
            rest = after;
            continue;
        };
        let (line, next) = text.split_once('\n').map_or((None, ""), |(l, n)| (Some(l), n));
        if let Some(ours) = line.filter(|l| l.starts_with("psboot: ")) {
            // Before the line it came in the middle of.
            out.insert_str(out.rfind('\n').map_or(0, |n| n + 1), &format!("{ours}\n"));
        }
        rest = next;
    }
    out.push_str(rest);
    out
}

/// `\xNN`, `\r`, `\n`, `\\`.
fn unescape(s: &str) -> Vec<u8> {
    let (mut out, mut rest) = (Vec::new(), s.as_bytes());
    while let [c, tail @ ..] = rest {
        rest = tail;
        let (b, tail) = match (c, rest) {
            (b'\\', [b'x', h, l, tail @ ..]) => {
                let hex = std::str::from_utf8(&[*h, *l]).ok().and_then(|x| u8::from_str_radix(x, 16).ok());
                (hex.unwrap_or(b'?'), tail)
            }
            (b'\\', [b'r', tail @ ..]) => (b'\r', tail),
            (b'\\', [b'n', tail @ ..]) => (b'\n', tail),
            (b'\\', [b'\\', tail @ ..]) => (b'\\', tail),
            _ => (*c, rest),
        };
        out.push(b);
        rest = tail;
    }
    out
}

/// Types keys on a QEMU serial console once psboot's menu shows there, then reads it until QEMU is gone, or
/// for four minutes without a step.
/// `keys` at the menu's countdown (none: no countdown is waited for), then each of `more`'s at its text. With
/// SERIAL_EARLY, those keys first, as the kernel starts its init: before psboot looks for a held one.
fn serial_keys(socket: &str, keys: &str, more: &[&str]) -> Result {
    let mut s = connect(socket)?;
    s.set_read_timeout(Some(Duration::from_secs(1))).map_err(|e| e.to_string())?;
    let mut steps = if keys.is_empty() { vec![] } else { vec![("Booting the highlighted entry", keys)] };
    let mut early = std::env::var("SERIAL_EARLY").ok();
    steps.extend(more.chunks(2).map(|p| (p[0], p[1])));
    let (mut seen, mut sent, mut buf) = (Vec::new(), 0, [0; 4096]);
    let mut last = Instant::now();
    while last.elapsed() < Duration::from_secs(240) {
        let n = match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {
                continue;
            }
            Err(_) => break,
        };
        seen.extend_from_slice(&buf[..n]);
        seen.drain(..seen.len().saturating_sub(8192));
        if early.is_some() && String::from_utf8_lossy(&seen).contains(" as init process") {
            let keys = early.take().unwrap_or_default();
            s.write_all(&unescape(&keys)).map_err(|e| e.to_string())?;
            println!("serial: the kernel starts its init: {keys}");
        }
        if let Some((text, keys)) = steps.get(sent).filter(|(t, _)| said(&String::from_utf8_lossy(&seen)).contains(t)) {
            sleep(Duration::from_secs(1));
            s.write_all(&unescape(keys)).map_err(|e| e.to_string())?;
            println!("serial: {text}: {keys}");
            (sent, seen, last) = (sent + 1, vec![], Instant::now());
        }
    }
    if sent == steps.len() { Ok(()) } else { Err(format!("no '{}' on the serial console", steps[sent].0)) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn said() {
        let said = super::said;
        let log =
            "psboot: editing [    3.402587] EXT4-fs (vda): unmounting filesystem 63.\nthe kernel arguments of x\n";
        assert_eq!(said(log), "psboot: editing the kernel arguments of x\n");
        assert_eq!(said("[    0.000000] Command line: a\npsboot: [x] [1.] ok"), "psboot: [x] [1.] ok");
        // psboot.quiet=1: its lines are the kernel's records, also one in the middle of another's line.
        let quiet = "[    1.000000] psboot: plugin a.psb\r\n[    1.000001] usb 1-1: new\r\nPSBOOT-QEMU-FINAL a \
                     [    2.500000] psboot: booting x\nb\n[    3.000000] psboot: not yet";
        assert_eq!(said(quiet), "psboot: plugin a.psb\r\npsboot: booting x\nPSBOOT-QEMU-FINAL a b\n");
    }

    #[test]
    fn unescape() {
        assert_eq!(super::unescape(r"\x1b[B\r"), b"\x1b[B\r");
        assert_eq!(super::unescape(r"a\\b\n"), b"a\\b\n");
    }
}
