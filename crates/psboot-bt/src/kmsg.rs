//! The kernel's Bluetooth messages, for the menu after a failure.
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;

/// The last three.
pub struct Kmsg(Option<File>, pub Vec<String>);

impl Kmsg {
    pub fn open() -> Kmsg {
        let f = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open("/dev/kmsg");
        Kmsg(f.ok(), vec![])
    }

    pub fn read(&mut self) {
        let Some(f) = self.0.as_mut() else { return };
        let mut b = [0u8; 2048];
        loop {
            match f.read(&mut b) {
                Ok(n) if n > 0 => {
                    let rec = String::from_utf8_lossy(&b[..n]);
                    let msg = rec.split_once(';').map_or("", |(_, m)| m).lines().next().unwrap_or("");
                    // 0005: is the bus in a Bluetooth HID device's lines, whatever its driver.
                    let want = ["Bluetooth", "btusb", "btmtk", "hidp", "0005:", "hci0"];
                    if want.iter().any(|w| msg.contains(w)) {
                        self.1.push(msg.to_string());
                        if self.1.len() > 3 {
                            self.1.remove(0);
                        }
                    }
                }
                // EPIPE: records went by; the next read goes on.
                Err(e) if e.raw_os_error() == Some(libc::EPIPE) => {}
                _ => return,
            }
        }
    }
}
