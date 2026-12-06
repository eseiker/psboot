//! Bluetooth pairings and Wi-Fi networks handed to psboot: /psboot/connection.json in the initramfs, or one in
//! psboot's own directory (copied to /etc/psboot). psboot reads and writes no OS's own.
use std::fs;

pub const HANDOFF: &str = "/psboot/connection.json";

/// The one in memory, then the one from a disk.
pub fn texts() -> [String; 2] {
    [HANDOFF, "/etc/psboot/connection.json"].map(|f| fs::read_to_string(f).unwrap_or_default())
}
