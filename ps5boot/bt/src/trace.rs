//! What btmon would show of a pad's connection, for the menu after a failure.
use super::sock::{HCI_CHANNEL_MONITOR, hci, recv};
use std::io;
use std::sync::Mutex;

static TRACE: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn note(t: String) {
    if let Ok(mut tr) = TRACE.lock() {
        tr.push(t);
        let n = tr.len().saturating_sub(30);
        tr.drain(..n);
    }
}

/// For the menu: the last HCI steps of a connection, a few lines of them.
pub fn trace() -> Vec<String> {
    if !super::failed() {
        return vec![];
    }
    let mut lines: Vec<String> = vec![];
    for t in TRACE.lock().map(|t| t.clone()).unwrap_or_default() {
        match lines.last_mut() {
            Some(l) if l.len() + t.len() < 100 => *l += &format!("  {t}"),
            _ => lines.push(t),
        }
    }
    lines
}

/// What btmon would show, the parts a pad's connection goes through.
pub fn monitor() -> io::Result<()> {
    let fd = hci(HCI_CHANNEL_MONITOR)?;
    let mut b = vec![0u8; 2048];
    loop {
        let n = recv(&fd, &mut b)?;
        if let Some(t) = step(&b[..n]) {
            note(t);
        }
    }
}

/// One monitor packet (btmon's format: opcode, index, length, data).
fn step(b: &[u8]) -> Option<String> {
    let le = |d: &[u8], i: usize| d.get(i..i + 2).map(|x| u16::from_le_bytes([x[0], x[1]]));
    let d = b.get(6..)?;
    match le(b, 0)? {
        2 => Some(match le(d, 0)? {
            0x0409 => ">accept".into(),
            0x040a => ">reject".into(),
            0x040b => ">key".into(),
            0x040c => ">no key".into(),
            0x0411 => ">auth".into(),
            0x0413 => ">encrypt".into(),
            0x042b => ">iocap".into(),
            0x042c => ">confirm".into(),
            0x0434 => ">no iocap".into(),
            _ => return None,
        }),
        3 => {
            let p = d.get(2..)?;
            let s = |i: usize| p.get(i).copied().unwrap_or(0xff);
            Some(match d[0] {
                0x03 => format!("conn {:02x}", s(0)),
                0x04 => "conn?".into(),
                0x05 => format!("disc {:02x}", s(3)),
                0x06 => format!("auth {:02x}", s(0)),
                0x08 => format!("enc {:02x}/{}", s(0), s(3)),
                0x0f if s(0) != 0 => format!("fail {:02x} {:04x}", s(0), le(p, 2)?),
                0x12 => format!("role {}", s(7)),
                0x16 => "pin?".into(),
                0x17 => "key?".into(),
                0x18 => format!("new key {}", s(22)),
                0x31 => "iocap?".into(),
                0x32 => format!("iocap {}/{}", s(6), s(8)),
                0x33 => "confirm?".into(),
                0x36 => format!("paired {:02x}", s(0)),
                _ => return None,
            })
        }
        // ACL out/in: L2CAP signalling only, first fragments only.
        op @ (4 | 5) if le(d, 0)? >> 12 & 3 != 1 && le(d, 6)? == 1 => {
            let dir = if op == 4 { ">" } else { "<" };
            let x = d.get(12..)?;
            let w = |i: usize| le(x, i).unwrap_or(0xffff);
            Some(match *d.get(8)? {
                0x01 => format!("{dir}L2 reject {}", w(0)),
                0x02 => format!("{dir}L2 conn {:#x}", w(0)),
                0x03 => format!("{dir}L2 rsp {}/{}", w(4), w(6)),
                0x04 => format!("{dir}L2 cfg"),
                0x06 => format!("{dir}L2 disc"),
                _ => return None,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps() {
        let hdr = |op: u8, d: &[u8]| [&[op, 0, 0, 0, d.len() as u8, 0][..], d].concat();
        assert_eq!(
            step(&hdr(3, &[0x05, 4, 0, 1, 0, 0x13])),
            Some("disc 13".into())
        );
        assert_eq!(step(&hdr(2, &[0x0b, 0x04, 22])), Some(">key".into()));
        // ACL in: handle 1, L2CAP signalling, connection response, result 3 (security block).
        let rsp = [
            1, 0x20, 16, 0, 12, 0, 1, 0, 0x03, 1, 8, 0, 0x40, 0, 0x41, 0, 3, 0, 0, 0,
        ];
        assert_eq!(step(&hdr(5, &rsp)), Some("<L2 rsp 3/0".into()));
        assert_eq!(step(&hdr(3, &[0x0e, 4, 1, 0, 0, 0])), None);
    }
}
