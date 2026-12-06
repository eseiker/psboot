//! A downloaded layer read back: checked against its digest as it is read, and decompressed (gzip or zstd).
use crate::layer::Read;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use miniz_oxide::inflate::stream::InflateState;
use miniz_oxide::{DataFormat, MZFlush, MZStatus};
use rustix::fd::OwnedFd;
use ruzstd::decoding::StreamingDecoder;
use sha2::{Digest, Sha256};

/// The file, read through a buffer and hashed.
pub struct Blob {
    fd: OwnedFd,
    buf: Vec<u8>,
    at: usize,
    end: usize,
    hash: Sha256,
}

impl Blob {
    pub fn new(fd: OwnedFd) -> Self {
        Blob { fd, buf: vec![0; 256 << 10], at: 0, end: 0, hash: Sha256::new() }
    }

    /// What is buffered, read in when there is none; empty at the end.
    fn fill(&mut self) -> Result<&[u8], String> {
        if self.at == self.end {
            let n = rustix::io::read(&self.fd, &mut self.buf).map_err(|e| e.to_string())?;
            self.hash.update(&self.buf[..n]);
            (self.at, self.end) = (0, n);
        }
        Ok(&self.buf[self.at..self.end])
    }

    fn consume(&mut self, n: usize) {
        self.at += n;
    }

    /// The next `n` bytes or fewer at the end, without reading past them.
    fn peek(&mut self, n: usize) -> Result<&[u8], String> {
        if self.end - self.at < n {
            self.buf.copy_within(self.at..self.end, 0);
            (self.end, self.at) = (self.end - self.at, 0);
            while self.end < n {
                let k = rustix::io::read(&self.fd, &mut self.buf[self.end..]).map_err(|e| e.to_string())?;
                if k == 0 {
                    break;
                }
                self.hash.update(&self.buf[self.end..self.end + k]);
                self.end += k;
            }
        }
        Ok(&self.buf[self.at..self.end.min(self.at + n)])
    }

    fn skip(&mut self, mut n: u64) -> Result<(), String> {
        while n > 0 {
            let k = (self.fill()?.len() as u64).min(n);
            if k == 0 {
                return Err("the layer ends early".into());
            }
            self.consume(k as usize);
            n -= k;
        }
        Ok(())
    }

    /// Reads the rest: the digest, "sha256:<hex>".
    pub fn digest(mut self) -> Result<String, String> {
        while !self.fill()?.is_empty() {
            self.at = self.end;
        }
        let d = self.hash.finalize();
        Ok(format!("sha256:{}", d.iter().map(|b| format!("{b:02x}")).collect::<String>()))
    }
}

impl Read for Blob {
    fn read(&mut self, b: &mut [u8]) -> Result<usize, String> {
        let have = self.fill()?;
        let n = have.len().min(b.len());
        b[..n].copy_from_slice(&have[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl ruzstd::io::Read for Blob {
    fn read(&mut self, b: &mut [u8]) -> Result<usize, ruzstd::io::Error> {
        Read::read(self, b).map_err(|e| ruzstd::io::Error::new(ruzstd::io::ErrorKind::Other, Box::new(e)))
    }
}

/// A layer's tar from its blob.
pub enum Tar {
    Plain(Blob),
    Gzip(Box<InflateState>, Blob, bool),
    /// The frame being read, or the blob between frames.
    Zstd(Option<Box<StreamingDecoder<Blob, ruzstd::decoding::FrameDecoder>>>, Option<Blob>),
}

impl Tar {
    /// By the layer's media type.
    pub fn new(media: &str, mut b: Blob) -> Result<Tar, String> {
        if media.ends_with("gzip") {
            gzip_header(&mut b)?;
            Ok(Tar::Gzip(InflateState::new_boxed(DataFormat::Raw), b, false))
        } else if media.ends_with("zstd") {
            Ok(Tar::Zstd(None, Some(b)))
        } else if media.ends_with("tar") {
            Ok(Tar::Plain(b))
        } else {
            Err(format!("a {media} layer"))
        }
    }

    /// The blob, once the tar is read.
    pub fn blob(self) -> Blob {
        match self {
            Tar::Plain(b) | Tar::Gzip(_, b, _) => b,
            Tar::Zstd(d, b) => b.unwrap_or_else(|| d.expect("a frame or the blob").into_inner()),
        }
    }
}

fn byte(b: &mut Blob) -> Result<u8, String> {
    let x = *b.fill()?.first().ok_or("the layer ends early")?;
    b.consume(1);
    Ok(x)
}

/// Skips gzip's header (RFC 1952).
fn gzip_header(b: &mut Blob) -> Result<(), String> {
    let mut h = [0u8; 10];
    for x in &mut h {
        *x = byte(b)?;
    }
    if h[..3] != [0x1f, 0x8b, 8] {
        return Err("not gzip".into());
    }
    let flags = h[3];
    if flags & 4 != 0 {
        let n = byte(b)? as usize | (byte(b)? as usize) << 8;
        for _ in 0..n {
            byte(b)?;
        }
    }
    for f in [8, 16] {
        if flags & f != 0 {
            while byte(b)? != 0 {}
        }
    }
    if flags & 2 != 0 {
        byte(b)?;
        byte(b)?;
    }
    Ok(())
}

impl Read for Tar {
    fn read(&mut self, out: &mut [u8]) -> Result<usize, String> {
        match self {
            Tar::Plain(b) => b.read(out),
            Tar::Gzip(state, b, done) => loop {
                if *done {
                    return Ok(0);
                }
                let input = b.fill()?;
                let end = input.is_empty();
                let r = miniz_oxide::inflate::stream::inflate(state, input, out, MZFlush::None);
                b.consume(r.bytes_consumed);
                match r.status {
                    // A member's end: its CRC and size, then maybe another member (RFC 1952, 2.2).
                    Ok(MZStatus::StreamEnd) => {
                        b.skip(8)?;
                        if b.peek(2)? == [0x1f, 0x8b] {
                            gzip_header(b)?;
                            state.reset(DataFormat::Raw);
                        } else {
                            *done = true;
                        }
                    }
                    Ok(_) => {}
                    Err(e) => return Err(format!("gzip: {e:?}")),
                }
                if r.bytes_written > 0 {
                    return Ok(r.bytes_written);
                }
                if end && !*done {
                    return Err("gzip: the layer ends early".into());
                }
            },
            Tar::Zstd(frame, blob) => loop {
                if let Some(d) = frame {
                    let n = ruzstd::io::Read::read(&mut **d, out).map_err(|e| format!("zstd: {e:?}"))?;
                    if n > 0 {
                        return Ok(n);
                    }
                    *blob = frame.take().map(|d| d.into_inner());
                }
                let b = blob.as_mut().ok_or("zstd: no blob")?;
                let head = b.peek(8)?;
                if head.is_empty() {
                    return Ok(0);
                }
                // zstd:chunked's skippable frames: a magic of 0x184D2A5?, their length.
                if head.len() == 8 && head[0] & 0xf0 == 0x50 && head[1..4] == [0x2a, 0x4d, 0x18] {
                    let n = u32::from_le_bytes(head[4..8].try_into().unwrap());
                    b.consume(8);
                    b.skip(n as u64)?;
                    continue;
                }
                let b = blob.take().ok_or("zstd: no blob")?;
                *frame = Some(Box::new(StreamingDecoder::new(b).map_err(|e| format!("zstd: {e:?}"))?));
            },
        }
    }
}
