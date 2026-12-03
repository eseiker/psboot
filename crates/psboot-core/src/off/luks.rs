//! Built without LUKS: no volume is locked.
use std::io;
use std::path::{Path, PathBuf};

pub struct Volume {
    pub dev: PathBuf,
    pub label: String,
}

impl Volume {
    pub fn open(&self, _pass: &[u8]) -> io::Result<bool> {
        Ok(false)
    }
}

pub fn locked() -> Vec<Volume> {
    vec![]
}

pub fn with_keys(initrd: &Path, _dev: &Path) -> io::Result<PathBuf> {
    Ok(initrd.into())
}
