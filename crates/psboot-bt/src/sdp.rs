//! SDP: the pad's records (client) and the host's (server).
use super::sock::{accept, connect, listen, recv, send, timeout};
use super::trace::note;
use std::io;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

pub const PSM_SDP: u16 = 1;
/// Lists in lists: a record's attributes have four or so.
const DEPTH: usize = 16;
/// What a peer's records may take: bytes, and requests to get them in parts.
const RECORDS: usize = 1 << 16;
const PARTS: u16 = 256;
/// Connections the server holds at once.
const CLIENTS: usize = 8;

/// An SDP data element (Core spec, Vol 3 Part B 3).
#[derive(Debug, PartialEq)]
pub enum De {
    Uint(u64),
    /// 16- or 32-bit, or the short form of a 128-bit one on the Bluetooth base.
    Uuid(u32),
    Data(Vec<u8>),
    List(Vec<De>),
    Other,
}

pub fn de(b: &[u8]) -> Option<(De, &[u8])> {
    de_in(b, DEPTH)
}

/// The element at the start of `b` and what follows it; `depth` lists may nest in it.
fn de_in(b: &[u8], depth: usize) -> Option<(De, &[u8])> {
    let (&h, rest) = b.split_first()?;
    let (kind, size) = (h >> 3, h & 7);
    let n = |k: usize| rest.get(..k).map(|x| x.iter().fold(0usize, |a, &v| a << 8 | v as usize));
    let (len, rest) = match size {
        _ if kind == 0 => (0, rest),
        0..=4 => (1 << size, rest),
        5 => (n(1)?, &rest[1..]),
        6 => (n(2)?, &rest[2..]),
        _ => (n(4)?, &rest[4..]),
    };
    let (v, rest) = (rest.get(..len)?, &rest[len..]);
    let d = match kind {
        1 | 5 if len <= 8 => De::Uint(v.iter().fold(0, |a, &x| a << 8 | x as u64)),
        3 if matches!(len, 2 | 4 | 16) => De::Uuid(v[..len.min(4)].iter().fold(0, |a, &x| a << 8 | x as u32)),
        4 | 8 => De::Data(v.to_vec()),
        6 | 7 => {
            let (mut l, mut r) = (vec![], v);
            while !r.is_empty() {
                let (x, next) = de_in(r, depth.checked_sub(1)?)?;
                l.push(x);
                r = next;
            }
            De::List(l)
        }
        _ => De::Other,
    };
    Some((d, rest))
}

/// Attribute `id` of the first record that has it.
pub fn attr(records: &De, id: u64) -> Option<&De> {
    let De::List(recs) = records else { return None };
    recs.iter().find_map(|r| match r {
        De::List(a) => a.chunks(2).find(|p| p.len() == 2 && p[0] == De::Uint(id)).map(|p| &p[1]),
        _ => None,
    })
}

pub fn uint(d: Option<&De>) -> u64 {
    match d {
        Some(De::Uint(v)) => *v,
        _ => 0,
    }
}

/// Every attribute of the records with service class `uuid`.
pub fn sdp(peer: [u8; 6], uuid: u16) -> io::Result<De> {
    let fd = connect(PSM_SDP, peer)?;
    gather(uuid, |req| {
        send(&fd, req)?;
        let mut r = vec![0u8; 4096];
        let n = recv(&fd, &mut r)?;
        r.truncate(n);
        Ok(r)
    })
}

/// The same, from what `ask` gets for each request: the records come in parts, up to RECORDS bytes in PARTS parts.
fn gather(uuid: u16, mut ask: impl FnMut(&[u8]) -> io::Result<Vec<u8>>) -> io::Result<De> {
    let bad = || io::Error::other("bad SDP response");
    let (mut all, mut cont) = (vec![], vec![0u8]);
    for tid in 1..=PARTS {
        let mut p = vec![0x35, 3, 0x19];
        p.extend(uuid.to_be_bytes());
        p.extend([0xff, 0xff, 0x35, 5, 0x0a, 0, 0, 0xff, 0xff]);
        p.extend(&cont);
        let mut req = vec![0x06];
        req.extend(tid.to_be_bytes());
        req.extend((p.len() as u16).to_be_bytes());
        req.extend(p);
        let r = ask(&req)?;
        if r.first() != Some(&0x07) || r.len() < 7 {
            return Err(bad());
        }
        let count = u16::from_be_bytes([r[5], r[6]]) as usize;
        all.extend_from_slice(r.get(7..7 + count).ok_or_else(bad)?);
        cont = r.get(7 + count..).filter(|c| !c.is_empty() && c.len() == 1 + c[0] as usize).ok_or_else(bad)?.to_vec();
        if all.len() > RECORDS {
            break;
        } else if cont == [0] {
            return de(&all).map(|(d, _)| d).ok_or_else(bad);
        }
    }
    Err(bad())
}

/// A data element sequence around `items`.
fn seq(items: &[u8]) -> Vec<u8> {
    let mut b = match u8::try_from(items.len()) {
        Ok(n) => vec![0x35, n],
        Err(_) => [&[0x36][..], &(items.len() as u16).to_be_bytes()].concat(),
    };
    b.extend(items);
    b
}

fn u16de(v: u16) -> Vec<u8> {
    [&[0x09][..], &v.to_be_bytes()].concat()
}

fn uuid16(v: u16) -> Vec<u8> {
    [&[0x19][..], &v.to_be_bytes()].concat()
}

struct Record {
    handle: u32,
    uuids: &'static [u32],
    attrs: Vec<(u16, Vec<u8>)>,
}

/// Device ID's version, 0xJJMN for JJ.M.N: psboot's.
const VERSION: u16 = {
    const fn num(s: &str) -> u16 {
        let (b, mut n, mut i) = (s.as_bytes(), 0u16, 0);
        while i < b.len() {
            n = n * 10 + (b[i] - b'0') as u16;
            i += 1;
        }
        n
    }
    let minor = num(env!("CARGO_PKG_VERSION_MINOR"));
    let patch = num(env!("CARGO_PKG_VERSION_PATCH"));
    (num(env!("CARGO_PKG_VERSION_MAJOR")) << 8)
        | (if minor > 15 { 15 } else { minor }) << 4
        | if patch > 15 { 15 } else { patch }
};

/// The host's records, as bluetoothd has them: the SDP server and Device
/// ID (PnP Information). A pad looks here before it opens its HID channels,
/// and hangs up when nothing answers. Device ID names the Linux Bluetooth
/// stack (BlueZ's IDs: psboot has none of its own, and a pad may look at
/// them) at psboot's version.
fn records() -> Vec<Record> {
    let rec = |handle: u32, uuids: &'static [u32], class: u16, mut more: Vec<(u16, Vec<u8>)>| {
        let mut attrs = vec![
            (0x0000, [&[0x0a][..], &handle.to_be_bytes()].concat()),
            (0x0001, seq(&uuid16(class))),
            (0x0005, seq(&uuid16(0x1002))),
        ];
        attrs.append(&mut more);
        Record { handle, uuids, attrs }
    };
    vec![
        rec(0, &[0x1000, 0x1002], 0x1000, vec![(0x0200, seq(&u16de(0x0100)))]),
        rec(
            0x0001_0000,
            &[0x1200, 0x1002],
            0x1200,
            vec![
                (0x0200, u16de(0x0103)),
                (0x0201, u16de(0x1d6b)), // Linux Foundation
                (0x0202, u16de(0x0246)), // BlueZ
                (0x0203, u16de(VERSION)),
                (0x0204, vec![0x28, 1]),
                (0x0205, u16de(0x0002)), // USB vendor IDs
            ],
        ),
    ]
}

/// An attribute ID list: IDs (uint16) and ranges (uint32).
fn ids(b: &[u8]) -> Option<Vec<(u16, u16)>> {
    let (len, mut at) = match *b.first()? {
        0x35 => (*b.get(1)? as usize, 2),
        0x36 => (u16::from_be_bytes([*b.get(1)?, *b.get(2)?]) as usize, 3),
        _ => return None,
    };
    let end = at + len;
    let mut out = vec![];
    while at < end {
        let x = b.get(at + 1..)?;
        let w = |i: usize| Some(u16::from_be_bytes([*x.get(i)?, *x.get(i + 1)?]));
        match b[at] {
            0x09 => {
                out.push((w(0)?, w(0)?));
                at += 3;
            }
            0x0a => {
                out.push((w(0)?, w(2)?));
                at += 5;
            }
            _ => return None,
        }
    }
    Some(out)
}

fn pick(r: &Record, want: &[(u16, u16)]) -> Vec<u8> {
    let mut b = vec![];
    for (id, v) in &r.attrs {
        if want.iter().any(|(lo, hi)| (lo..=hi).contains(&id)) {
            b.extend(u16de(*id));
            b.extend(v);
        }
    }
    seq(&b)
}

/// The answer to one SDP request (Core spec, Vol 3 Part B 4).
fn sdp_answer(req: &[u8]) -> Vec<u8> {
    let recs = records();
    let (pdu, tid) = (req.first().copied().unwrap_or(0), req.get(1..3).unwrap_or(&[0, 0]));
    let params = req.get(5..).unwrap_or_default();
    let matching = |pattern: &De| {
        let De::List(want) = pattern else {
            return vec![];
        };
        recs.iter().filter(|r| want.iter().all(|u| matches!(u, De::Uuid(u) if r.uuids.contains(u)))).collect::<Vec<_>>()
    };
    let answer = || -> Option<(u8, Vec<u8>)> {
        match pdu {
            0x02 => {
                let (pattern, _) = de(params)?;
                let hs: Vec<u8> = matching(&pattern).iter().flat_map(|r| r.handle.to_be_bytes()).collect();
                let n = (hs.len() / 4) as u16;
                Some((0x03, [&n.to_be_bytes()[..], &n.to_be_bytes(), &hs].concat()))
            }
            0x04 => {
                let h = u32::from_be_bytes(params.get(..4)?.try_into().ok()?);
                let want = ids(params.get(6..)?)?;
                let r = recs.iter().find(|r| r.handle == h)?;
                let l = pick(r, &want);
                Some((0x05, [&(l.len() as u16).to_be_bytes()[..], &l].concat()))
            }
            0x06 => {
                let (pattern, rest) = de(params)?;
                let want = ids(rest.get(2..)?)?;
                let all: Vec<u8> = matching(&pattern).iter().flat_map(|r| pick(r, &want)).collect();
                let l = seq(&all);
                Some((0x07, [&(l.len() as u16).to_be_bytes()[..], &l].concat()))
            }
            _ => None,
        }
    };
    let (rpdu, mut body) = answer().unwrap_or((0x01, vec![0, 3]));
    if rpdu != 0x01 {
        body.push(0); // no continuation
    }
    note(format!(
        "<SDP {pdu:02x} {:x?} >{rpdu:02x}",
        de(params)
            .map(|(d, _)| match d {
                De::List(l) => l
                    .iter()
                    .filter_map(|u| match u {
                        De::Uuid(u) => Some(*u),
                        _ => None,
                    })
                    .collect(),
                _ => vec![],
            })
            .unwrap_or_default()
    ));
    [&[rpdu][..], tid, &(body.len() as u16).to_be_bytes(), &body].concat()
}

pub fn sdp_server() -> io::Result<()> {
    let l = listen(PSM_SDP, None)?;
    // Each connection's thread holds a clone: the count is the connections open.
    let open = Arc::new(());
    loop {
        let (c, _) = accept(&l)?;
        // Anyone in range gets here, with no pairing: a few at a time, each for half a minute.
        if Arc::strong_count(&open) > CLIENTS {
            continue;
        }
        timeout(&c, 10);
        let (held, end) = (open.clone(), Instant::now() + Duration::from_secs(30));
        let t = thread::Builder::new().spawn(move || {
            let _held = held;
            let mut b = [0u8; 1024];
            while Instant::now() < end
                && let Ok(n) = recv(&c, &mut b)
            {
                if n == 0 || send(&c, &sdp_answer(&b[..n])).is_err() {
                    break;
                }
            }
        });
        if let Err(e) = t {
            note(format!("SDP: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdp_records() {
        // One HID record: 0x0201 parser 0x0111, 0x0206 [[0x22, <05 01 09 05>]].
        let rec = [
            0x35, 0x15, 0x09, 0x02, 0x01, 0x09, 0x01, 0x11, 0x09, 0x02, 0x06, 0x35, 0x0a, 0x35, 0x08, 0x08, 0x22, 0x25,
            0x04, 0x05, 0x01, 0x09, 0x05,
        ];
        let mut all = vec![0x35, rec.len() as u8];
        all.extend(rec);
        let (d, rest) = de(&all).unwrap();
        assert!(rest.is_empty());
        assert_eq!(uint(attr(&d, 0x0201)), 0x0111);
        let Some(De::List(l)) = attr(&d, 0x0206) else { panic!() };
        assert_eq!(l[0], De::List(vec![De::Uint(0x22), De::Data(vec![5, 1, 9, 5])]));
        assert_eq!(attr(&d, 0x0202), None);
    }

    #[test]
    fn sdp_bounds() {
        // 20,000 lists, each in the one before.
        let deep: Vec<u8> = (0..20_000u32).rev().flat_map(|i| [&[0x37][..], &(i * 5).to_be_bytes()].concat()).collect();
        assert_eq!(de(&deep), None);
        assert!(de(&deep[deep.len() - 5 * DEPTH..]).is_some());
        // Records in two parts; then a peer that always has more.
        let part = |data: &[u8], cont: &[u8]| {
            [&[0x07, 0, 0, 0, 0][..], &(data.len() as u16).to_be_bytes(), data, cont].concat()
        };
        let mut parts = vec![part(&[9, 0, 0], &[0]), part(&[0x35, 3], &[1, 7])];
        let d = gather(0x1124, |req| {
            assert_eq!(req.ends_with(&[1, 7]), parts.len() == 1);
            Ok(parts.pop().unwrap())
        });
        assert_eq!(d.unwrap(), De::List(vec![De::Uint(0)]));
        for (size, asks) in [(0, PARTS as usize), (4000, RECORDS / 4000 + 1)] {
            let mut asked = 0;
            let more = gather(0x1124, |_| {
                asked += 1;
                Ok(part(&vec![0; size], &[1, 7]))
            });
            assert!(more.is_err());
            assert_eq!(asked, asks);
        }
    }

    #[test]
    fn sdp_server_answers() {
        // ServiceSearchAttribute: PnP Information, attributes 0x0000-0xffff.
        let req = [0x06, 0, 7, 0, 15, 0x35, 3, 0x19, 0x12, 0x00, 0x01, 0, 0x35, 5, 0x0a, 0, 0, 0xff, 0xff, 0];
        let r = sdp_answer(&req);
        assert_eq!(&r[..3], &[0x07, 0, 7]);
        let (d, _) = de(&r[7..]).unwrap();
        assert_eq!(uint(attr(&d, 0x0201)), 0x1d6b);
        let v: Vec<u16> = env!("CARGO_PKG_VERSION").split('.').map(|n| n.parse().unwrap()).collect();
        assert_eq!(uint(attr(&d, 0x0203)), (v[0] << 8 | v[1].min(15) << 4 | v[2].min(15)) as u64, "psboot's version");
        assert_eq!(uint(attr(&d, 0x0000)), 0x0001_0000);
        assert_eq!(*r.last().unwrap(), 0);
        // ServiceSearch: SDP server only.
        let req = [0x02, 0, 1, 0, 8, 0x35, 3, 0x19, 0x10, 0x00, 0, 5, 0];
        assert_eq!(sdp_answer(&req), [0x03, 0, 1, 0, 9, 0, 1, 0, 1, 0, 0, 0, 0, 0]);
        // ServiceAttribute: an unknown handle.
        let req = [0x04, 0, 2, 0, 12, 0, 0, 0, 9, 0, 0x40, 0x35, 3, 0x09, 0, 1, 0];
        assert_eq!(sdp_answer(&req)[0], 0x01);
    }
}
