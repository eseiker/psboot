//! An image started after a restart (psboot's psboot-efiboot `Chain` and `Files`): psboot sets PsbootChain and
//! BootNext to the boot option that started it. Version 1 names a CD image file: it becomes a block device over the
//! file's extents on its partition, and the firmware finds its El Torito EFI image; the file psboot named in it (the
//! CD's own EFI/BOOT/BOOT<arch>.EFI) starts with that as its device, else the El Torito image's. Version 2 names
//! files a FAT disk is made of (vfat.rs). Taken once.
use crate::{ok, pages, rd};
use core::ffi::c_void;
use core::ptr::{null, null_mut};
use uefi_raw::protocol::block::{BlockIoMedia, BlockIoProtocol, Lba};
use uefi_raw::protocol::device_path::DevicePathProtocol;
use uefi_raw::table::boot::{BootServices, InterfaceType, MemoryType};
use uefi_raw::table::runtime::VariableAttributes;
use uefi_raw::table::system::SystemTable;
use uefi_raw::{Boolean, Guid, Handle, Status, guid};

const PSBOOT: Guid = guid!("db576f29-6644-409e-b03d-2342b173d529");
const CD: u64 = 2048;
const BY_PROTOCOL: i32 = 2;
#[cfg(target_arch = "x86_64")]
const FILE: &str = "\\EFI\\BOOT\\BOOTX64.EFI";
#[cfg(not(target_arch = "x86_64"))]
const FILE: &str = "\\EFI\\BOOT\\BOOTAA64.EFI";

pub type Fail = (&'static str, Status);

/// A vendor hardware node of psboot's, then the end.
pub static PATH: [u8; 24] = {
    let g = PSBOOT.to_bytes();
    let mut p = [1, 4, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x7f, 0xff, 4, 0];
    let mut i = 0;
    while i < 16 {
        p[4 + i] = g[i];
        i += 1;
    }
    p
};

/// A file's bytes on a partition: (offset, length) pairs, 16 bytes each.
#[derive(Clone, Copy)]
pub struct Extents {
    pub parent: *const BlockIoProtocol,
    pub list: *const u8,
    pub n: usize,
}

impl Extents {
    /// `buf` from the file at `at`; zeros past its end.
    pub unsafe fn read(&self, bs: &BootServices, at: u64, buf: &mut [u8]) -> Status {
        buf.fill(0);
        let mut file = 0;
        for i in 0..self.n {
            let (on, len): (u64, u64) = unsafe { (rd(self.list.add(16 * i)), rd(self.list.add(16 * i + 8))) };
            let (from, to) = (at.max(file), (at + buf.len() as u64).min(file + len));
            if from < to {
                let part = &mut buf[(from - at) as usize..(to - at) as usize];
                let s = unsafe { read_parent(bs, self.parent, on + from - file, part) };
                if s != Status::SUCCESS {
                    return s;
                }
            }
            file += len;
        }
        Status::SUCCESS
    }
}

#[repr(C)]
struct Disk {
    io: BlockIoProtocol,
    media: BlockIoMedia,
    bs: *const BootServices,
    file: Extents,
}

pub const fn media(block: u32, removable: bool) -> BlockIoMedia {
    BlockIoMedia {
        media_id: 0x7073_6263,
        removable_media: Boolean(removable as u8),
        media_present: Boolean(1),
        logical_partition: Boolean(0),
        read_only: Boolean(1),
        write_caching: Boolean(0),
        block_size: block,
        io_align: 0,
        last_block: 0,
        lowest_aligned_lba: 0,
        logical_blocks_per_physical_block: 1,
        optimal_transfer_length_granularity: 0,
    }
}

pub const fn block_io(read_blocks: crate::chain::ReadBlocks) -> BlockIoProtocol {
    BlockIoProtocol {
        revision: 0x0001_0000,
        media: null(),
        reset,
        read_blocks,
        write_blocks: write,
        flush_blocks: flush,
    }
}

pub type ReadBlocks = unsafe extern "efiapi" fn(*const BlockIoProtocol, u32, Lba, usize, *mut c_void) -> Status;

static mut DISK: Disk = Disk {
    io: block_io(read),
    media: media(CD as u32, true),
    bs: null(),
    file: Extents { parent: null(), list: null(), n: 0 },
};

unsafe extern "efiapi" fn reset(_: *mut BlockIoProtocol, _: Boolean) -> Status {
    Status::SUCCESS
}

unsafe extern "efiapi" fn write(_: *mut BlockIoProtocol, _: u32, _: Lba, _: usize, _: *const c_void) -> Status {
    Status::WRITE_PROTECTED
}

unsafe extern "efiapi" fn flush(_: *mut BlockIoProtocol) -> Status {
    Status::SUCCESS
}

/// Whether a read of `len` bytes at block `lba` of `media` (`id`) into `buf` is one: its byte offset.
pub fn check(m: &BlockIoMedia, id: u32, lba: Lba, len: usize, buf: *mut c_void) -> Result<u64, Status> {
    let size = m.block_size as u64;
    let at = lba.checked_mul(size);
    if id != m.media_id {
        return Err(Status::MEDIA_CHANGED);
    }
    if !(len as u64).is_multiple_of(size) {
        return Err(Status::BAD_BUFFER_SIZE);
    }
    match at {
        Some(a) if !buf.is_null() && a + len as u64 <= (m.last_block + 1) * size => Ok(a),
        _ => Err(Status::INVALID_PARAMETER),
    }
}

unsafe extern "efiapi" fn read(
    this: *const BlockIoProtocol,
    id: u32,
    lba: Lba,
    len: usize,
    buf: *mut c_void,
) -> Status {
    let d = unsafe { &*(this as *const Disk) };
    match check(&d.media, id, lba, len, buf) {
        Ok(at) => unsafe { d.file.read(&*d.bs, at, core::slice::from_raw_parts_mut(buf as *mut u8, len)) },
        Err(s) => s,
    }
}

/// `buf` from the partition at `at`, through whole blocks of its own.
unsafe fn read_parent(bs: &BootServices, p: *const BlockIoProtocol, at: u64, buf: &mut [u8]) -> Status {
    let p = unsafe { &*p };
    let m = unsafe { &*p.media };
    let size = m.block_size as u64;
    let first = at / size * size;
    let last = (at + buf.len() as u64).div_ceil(size) * size;
    let aligned = m.io_align <= 1 || (buf.as_ptr() as usize).is_multiple_of(m.io_align as usize);
    if first == at && last == at + buf.len() as u64 && aligned {
        return unsafe { (p.read_blocks)(p, m.media_id, at / size, buf.len(), buf.as_mut_ptr() as *mut c_void) };
    }
    let Ok(tmp) = (unsafe { pages(bs, (last - first) as usize) }) else { return Status::OUT_OF_RESOURCES };
    let s = unsafe { (p.read_blocks)(p, m.media_id, first / size, (last - first) as usize, tmp as *mut c_void) };
    if s == Status::SUCCESS {
        let from = unsafe { core::slice::from_raw_parts(tmp.add((at - first) as usize), buf.len()) };
        buf.copy_from_slice(from);
    }
    let _ = unsafe { (bs.free_pages)(tmp as u64, (last - first).div_ceil(4096) as usize) };
    s
}

/// Starts the image when psboot asked for one: what it returned; None for none, or when it cannot start (said on
/// the console).
pub unsafe fn take(st: &SystemTable, bs: &'static BootServices, image: Handle) -> Option<Status> {
    let rt = unsafe { &*st.runtime_services };
    let name = b"PsbootChain\0".map(u16::from);
    let (mut attr, mut len) = (VariableAttributes::empty(), 0);
    let s = unsafe { (rt.get_variable)(name.as_ptr(), &PSBOOT, &mut attr, &mut len, null_mut()) };
    if s != Status::BUFFER_TOO_SMALL {
        return None;
    }
    let v = unsafe { crate::pages_of(bs, len, MemoryType::LOADER_DATA) }.ok()?;
    ok(unsafe { (rt.get_variable)(name.as_ptr(), &PSBOOT, &mut attr, &mut len, v) }).ok()?;
    // Once, whatever comes of it.
    let _ = unsafe { (rt.set_variable)(name.as_ptr(), &PSBOOT, attr, 0, null()) };
    let v = unsafe { core::slice::from_raw_parts(v, len) };
    let r = match v.get(..12) {
        Some(b"PSBCHAIN\x01\0\0\0") => unsafe { cd(bs, image, v) },
        Some(b"PSBCHAIN\x02\0\0\0") => unsafe { crate::vfat::start(bs, image, v) },
        _ => Err(("bad PsbootChain", Status::SUCCESS)),
    };
    r.map_err(|(e, s)| say(st, e, s)).ok()
}

fn say(st: &SystemTable, e: &str, s: Status) {
    let mut w = [0u16; 128];
    let mut code = *b" (status 0x0000000000000000)";
    (0..16).for_each(|i| code[25 - i] = b"0123456789abcdef"[(s.0 >> (4 * i)) & 15]);
    let code = if s == Status::SUCCESS { &[][..] } else { &code[..] };
    let msg = b"psboot-stub: cannot start the image: ".iter().chain(e.as_bytes()).chain(code).chain(b"\r\n");
    msg.take(w.len() - 1).enumerate().for_each(|(i, &b)| w[i] = b as u16);
    if !st.stdout.is_null() {
        let _ = unsafe { ((*st.stdout).output_string)(st.stdout, w.as_ptr()) };
    }
}

pub fn num(v: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(v.get(at..at + 8)?.try_into().ok()?))
}

pub fn word(v: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(v.get(at..at + 4)?.try_into().ok()?))
}

/// The partition a 24-byte id names (number, signature, whether GPT), connecting every handle first when it is
/// not found, as a firmware's fast boot may leave disks unconnected.
pub unsafe fn partition_of(bs: &BootServices, id: &[u8]) -> Result<*const BlockIoProtocol, Fail> {
    match unsafe { partition(bs, id) } {
        Some(p) => Ok(p),
        None => {
            unsafe { connect_all(bs) };
            unsafe { partition(bs, id) }.ok_or(("no partition with the file", Status::SUCCESS))
        }
    }
}

unsafe fn cd(bs: &'static BootServices, image: Handle, v: &'static [u8]) -> Result<Status, Fail> {
    let n = word(v, 64).unwrap_or(0) as usize;
    let (Some(size), Some(file), Some(file_len)) = (num(v, 40), num(v, 48), num(v, 56)) else {
        return Err(("bad PsbootChain", Status::SUCCESS));
    };
    if v.len() < 68 + 16 * n || size == 0 {
        return Err(("bad PsbootChain", Status::SUCCESS));
    }
    let parent = unsafe { partition_of(bs, &v[12..36]) }?;
    unsafe {
        let d = &raw mut DISK;
        (*d).bs = bs;
        (*d).file = Extents { parent, list: v.as_ptr().add(68), n };
        (*d).media.io_align = (*(*parent).media).io_align;
        (*d).media.last_block = size.div_ceil(CD) - 1;
        (*d).io.media = &raw const (*d).media;
        install(bs, &raw const (*d).io)?;
        let buf = if file_len > 0 {
            let b = pages(bs, file_len as usize).map_err(|s| ("out of memory", s))?;
            let s = (*d).file.read(bs, file, core::slice::from_raw_parts_mut(b, file_len as usize));
            ok(s).map_err(|s| ("cannot read the CD", s))?;
            Some(core::slice::from_raw_parts(b as *const u8, file_len as usize))
        } else {
            None
        };
        run(bs, image, path(bs, 2, FILE)?, buf)
    }
}

/// A block device with psboot's device path, connected: the firmware's drivers take it.
pub unsafe fn install(bs: &BootServices, io: *const BlockIoProtocol) -> Result<(), Fail> {
    let mut h: Handle = null_mut();
    let path = PATH.as_ptr() as *const c_void;
    unsafe {
        ok((bs.install_protocol_interface)(&mut h, &DevicePathProtocol::GUID, InterfaceType::NATIVE_INTERFACE, path))
            .map_err(|s| ("cannot add the disk", s))?;
        ok((bs.install_protocol_interface)(&mut h, &BlockIoProtocol::GUID, InterfaceType::NATIVE_INTERFACE, io as _))
            .map_err(|s| ("cannot add the disk", s))?;
        let _ = (bs.connect_controller)(h, null_mut(), null(), Boolean(1));
    }
    Ok(())
}

/// Loads and starts `buf`, an EFI program, else the file `at` names.
pub unsafe fn run(
    bs: &BootServices,
    image: Handle,
    at: *const DevicePathProtocol,
    buf: Option<&[u8]>,
) -> Result<Status, Fail> {
    if buf.is_some_and(|b| !b.starts_with(b"MZ")) {
        return Err(("no EFI program where psboot found its boot loader", Status::SUCCESS));
    }
    let (p, n) = buf.map_or((null(), 0), |b| (b.as_ptr(), b.len()));
    let mut started: Handle = null_mut();
    unsafe {
        ok((bs.load_image)(Boolean(0), image, at, p, n, &mut started)).map_err(|s| ("the firmware refused it", s))?;
        Ok((bs.start_image)(started, null_mut(), null_mut()))
    }
}

/// Connects every handle.
unsafe fn connect_all(bs: &BootServices) {
    let (mut n, mut list): (usize, *mut Handle) = (0, null_mut());
    if unsafe { (bs.locate_handle_buffer)(0, null(), null(), &mut n, &mut list) } == Status::SUCCESS {
        for i in 0..n {
            let _ = unsafe { (bs.connect_controller)(*list.add(i), null_mut(), null(), Boolean(1)) };
        }
    }
}

/// The nodes of a device path, without its end.
unsafe fn nodes(p: *const u8) -> &'static [u8] {
    let mut n = 0;
    unsafe {
        while *p.add(n) != 0x7f {
            let len = rd::<u16>(p.add(n + 2)) as usize;
            if len < 4 {
                break;
            }
            n += len;
        }
        core::slice::from_raw_parts(p, n)
    }
}

/// The handles with `proto`, and their device paths' nodes.
unsafe fn handles(bs: &BootServices, proto: &Guid) -> impl Iterator<Item = (Handle, &'static [u8])> {
    let (mut n, mut list): (usize, *mut Handle) = (0, null_mut());
    if unsafe { (bs.locate_handle_buffer)(BY_PROTOCOL, proto, null(), &mut n, &mut list) } != Status::SUCCESS {
        n = 0;
    }
    (0..n).filter_map(move |i| unsafe {
        let h = *list.add(i);
        let mut dp: *mut c_void = null_mut();
        ((bs.handle_protocol)(h, &DevicePathProtocol::GUID, &mut dp) == Status::SUCCESS)
            .then(|| (h, nodes(dp as *const u8)))
    })
}

/// The last node of `nodes` of type `ty`, `sub`.
fn last(nodes: &[u8], ty: u8, sub: u8) -> Option<&[u8]> {
    let (mut at, mut found) = (0, None);
    while at + 4 <= nodes.len() {
        let len = u16::from_le_bytes([nodes[at + 2], nodes[at + 3]]) as usize;
        let node = nodes.get(at..at + len.max(4))?;
        if node[0] == ty && node[1] == sub {
            found = Some(node);
        }
        at += len.max(4);
    }
    found
}

/// The partition PsbootChain names (its number, signature, and whether that is a GPT one) whose hard drive node
/// ends its path.
unsafe fn partition(bs: &BootServices, id: &[u8]) -> Option<*const BlockIoProtocol> {
    let (n, sig, gpt) = (&id[..4], &id[4..20], id[20] == 1);
    let is = |hd: &[u8]| {
        hd.len() >= 42
            && match (gpt, hd[41]) {
                (true, 2) => hd[24..40] == *sig,
                (false, 1) => hd[24..28] == sig[..4] && hd[4..8] == *n,
                _ => false,
            }
    };
    let (h, _) = unsafe { handles(bs, &BlockIoProtocol::GUID) }.find(|(_, p)| last(p, 4, 1).is_some_and(is))?;
    let mut io: *mut c_void = null_mut();
    ok(unsafe { (bs.handle_protocol)(h, &BlockIoProtocol::GUID, &mut io) }).ok()?;
    Some(io as *const BlockIoProtocol)
}

/// `file` (ASCII, `/` or `\\` between names) on the child of psboot's disk whose path ends in a media node `sub` (El Torito's CD, a hard
/// drive's partition), else on the disk.
pub unsafe fn path(bs: &BootServices, sub: u8, file: &str) -> Result<*const DevicePathProtocol, Fail> {
    let mine = &PATH[..20];
    let all = || unsafe { handles(bs, &DevicePathProtocol::GUID) }.filter(|(_, p)| p.starts_with(mine));
    let (_, nodes) = all()
        .find(|(_, p)| last(p, 4, sub).is_some())
        .or_else(|| all().next())
        .ok_or(("no device path for the disk", Status::SUCCESS))?;
    let lead = !file.starts_with(['/', '\\']);
    let chars = || lead.then_some(b'\\').into_iter().chain(file.bytes().map(|c| if c == b'/' { b'\\' } else { c }));
    let size = 4 + 2 * (chars().count() + 1);
    let len = nodes.len() + size + 4;
    let p = unsafe { pages(bs, len) }.map_err(|s| ("out of memory", s))?;
    let out = unsafe { core::slice::from_raw_parts_mut(p, len) };
    out[..nodes.len()].copy_from_slice(nodes);
    let f = &mut out[nodes.len()..];
    f[..4].copy_from_slice(&[4, 4, size as u8, (size >> 8) as u8]);
    for (i, c) in chars().chain([0]).enumerate() {
        f[4 + 2 * i..6 + 2 * i].copy_from_slice(&(c as u16).to_le_bytes());
    }
    f[size..size + 4].copy_from_slice(&[0x7f, 0xff, 4, 0]);
    Ok(p as *const DevicePathProtocol)
}
