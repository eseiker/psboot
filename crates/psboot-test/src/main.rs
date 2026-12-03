//! Helpers for tests/qemu.sh and web/: `cpio`, `serial-keys`, `qemu-shots`.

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
        ["serial-keys", socket, keys, ref more @ ..] if more.len() % 2 == 0 => serial_keys(socket, keys, more),
        ["qemu-shots", qmp, serial, out, ref keys @ ..] if keys.len() < 2 => {
            shots::run(qmp, serial, out, keys.first().copied())
        }
        _ => Err("usage: psboot-test cpio < list | serial-keys <socket> <keys> [<text> <keys>]... | \
                  qemu-shots <qmp socket> <serial log> <out> [<key>,...]"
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
fn serial_keys(socket: &str, keys: &str, more: &[&str]) -> Result {
    let mut s = connect(socket)?;
    s.set_read_timeout(Some(Duration::from_secs(1))).map_err(|e| e.to_string())?;
    let mut steps = vec![("Booting the highlighted entry", keys)];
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
        if let Some((text, keys)) = steps.get(sent).filter(|(t, _)| seen.windows(t.len()).any(|w| w == t.as_bytes())) {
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
    fn unescape() {
        assert_eq!(super::unescape(r"\x1b[B\r"), b"\x1b[B\r");
        assert_eq!(super::unescape(r"a\\b\n"), b"a\\b\n");
    }
}
