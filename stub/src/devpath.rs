//! Device paths, walked within bounds.
use crate::efi::pages;
use uefi_raw::Status;
use uefi_raw::protocol::device_path::media::HardDrive;
use uefi_raw::protocol::device_path::{DevicePathProtocol, DeviceSubType, DeviceType};
use uefi_raw::table::boot::BootServices;

/// No device path a firmware hands out comes near this.
const MAX: usize = 0x1_0000;
const END: [u8; 4] = [DeviceType::END.0, DeviceSubType::END_ENTIRE.0, 4, 0];

/// A hard drive node's signature_type.
pub const SIGNATURE_MBR: u8 = 1;
pub const SIGNATURE_GUID: u8 = 2;

#[derive(Clone, Copy)]
pub struct Node<'a> {
    pub ty: DeviceType,
    pub sub: DeviceSubType,
    pub bytes: &'a [u8],
    /// After the header.
    pub data: &'a [u8],
}

impl Node<'_> {
    pub fn is(&self, ty: DeviceType, sub: DeviceSubType) -> bool {
        self.ty == ty && self.sub == sub
    }
}

/// The nodes of the path at `p` without its end; none for a null path, and for one that has a node shorter than its
/// header or is longer than [`MAX`].
pub unsafe fn of<'a>(p: *const DevicePathProtocol) -> Option<&'a [u8]> {
    let p = p as *const u8;
    if p.is_null() {
        return None;
    }
    let mut n = 0;
    loop {
        let (ty, len) = unsafe { (*p.add(n), u16::from_le_bytes([*p.add(n + 2), *p.add(n + 3)]) as usize) };
        if ty == DeviceType::END.0 {
            return Some(unsafe { core::slice::from_raw_parts(p, n) });
        }
        if len < 4 || n + len + 4 > MAX {
            return None;
        }
        n += len;
    }
}

/// The nodes in `path`, up to an end node or one that does not fit.
pub fn nodes(mut path: &[u8]) -> impl Iterator<Item = Node<'_>> {
    core::iter::from_fn(move || {
        let &[ty, sub, l0, l1, ..] = path else { return None };
        let len = u16::from_le_bytes([l0, l1]) as usize;
        if ty == DeviceType::END.0 || len < 4 || len > path.len() {
            return None;
        }
        let (bytes, rest) = path.split_at(len);
        path = rest;
        Some(Node { ty: DeviceType(ty), sub: DeviceSubType(sub), bytes, data: &bytes[4..] })
    })
}

pub fn hard_drive(n: Node) -> Option<HardDrive> {
    let ok = n.is(DeviceType::MEDIA, DeviceSubType::MEDIA_HARD_DRIVE) && n.bytes.len() >= size_of::<HardDrive>();
    ok.then(|| unsafe { core::ptr::read_unaligned(n.bytes.as_ptr().cast()) })
}

/// `device`'s nodes, then a file path node of `name` (UCS-2, without its NUL), then the end; in pages.
pub unsafe fn with_file(
    bs: &BootServices,
    device: &[u8],
    name: impl Iterator<Item = u16> + Clone,
) -> Result<*const DevicePathProtocol, Status> {
    let node = 4 + 2 * (name.clone().count() + 1);
    let node_len = u16::try_from(node).map_err(|_| Status::BAD_BUFFER_SIZE)?;
    let len = device.len() + node + END.len();
    let out = unsafe { core::slice::from_raw_parts_mut(pages(bs, len)?, len) };
    let (dev, rest) = out.split_at_mut(device.len());
    dev.copy_from_slice(device);
    let (file, end) = rest.split_at_mut(node);
    file[..2].copy_from_slice(&[DeviceType::MEDIA.0, DeviceSubType::MEDIA_FILE_PATH.0]);
    file[2..4].copy_from_slice(&node_len.to_le_bytes());
    for (i, c) in name.chain([0]).enumerate() {
        file[4 + 2 * i..6 + 2 * i].copy_from_slice(&c.to_le_bytes());
    }
    end.copy_from_slice(&END);
    Ok(out.as_ptr().cast())
}
