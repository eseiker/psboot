//! Bluetooth pairings and Wi-Fi networks handed to psboot ([`psboot_json`]): what started it leaves
//! /psboot/connection.json in the initramfs, and a psboot/connection.json put on a disk by hand is copied to
//! /etc/psboot. psboot reads no OS's own and writes none.
use std::fs;

pub const HANDOFF: &str = "/psboot/connection.json";

/// The one in memory, then the one from a disk.
pub fn texts() -> [String; 2] {
    [HANDOFF, "/etc/psboot/connection.json"].map(|f| fs::read_to_string(f).unwrap_or_default())
}
