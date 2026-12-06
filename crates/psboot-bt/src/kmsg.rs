//! The kernel's Bluetooth messages, for the menu after a failure.
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;

/// What a Bluetooth line of the kernel has: 0005: is the bus in a Bluetooth HID device's, whatever its driver.
const WANTED: [&str; 6] = ["Bluetooth", "btusb", "btmtk", "hidp", "0005:", "hci0"];
const KEPT: usize = 3;

pub struct Kmsg {
    file: Option<File>,
    /// The last few.
    pub lines: Vec<String>,
}

impl Kmsg {
    pub fn open() -> Kmsg {
        let f = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open("/dev/kmsg");
        Kmsg { file: f.ok(), lines: vec![] }
    }

    pub fn read(&mut self) {
        let Some(f) = self.file.as_mut() else { return };
        let mut b = [0u8; 2048];
        loop {
            match f.read(&mut b) {
                Ok(n) if n > 0 => {
                    let rec = String::from_utf8_lossy(&b[..n]);
                    let msg = rec.split_once(';').map_or("", |(_, m)| m).lines().next().unwrap_or("");
                    if WANTED.iter().any(|w| msg.contains(w)) {
                        self.lines.push(msg.to_string());
                        let old = self.lines.len().saturating_sub(KEPT);
                        self.lines.drain(..old);
                    }
                }
                // EPIPE: records went by; the next read goes on.
                Err(e) if e.raw_os_error() == Some(libc::EPIPE) => {}
                _ => return,
            }
        }
    }
}
