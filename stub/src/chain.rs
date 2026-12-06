//! An image in a file, started after a restart (psboot's psboot-efiboot `Chain`): psboot sets PsbootChain and
//! BootNext to the boot option that started it. The image, a CD, becomes a block device over the file's extents
//! on its partition, and the firmware finds its El Torito EFI image; the file psboot named in it (the CD's own
//! EFI/BOOT/BOOT<arch>.EFI) starts with that as its device, else the El Torito image's. Taken once.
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

/// A vendor hardware node of psboot's, then the end.
static PATH: [u8; 24] = {
    let g = PSBOOT.to_bytes();
    let mut p = [1, 4, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x7f, 0xff, 4, 0];
    let mut i = 0;
    while i < 16 {
        p[4 + i] = g[i];
        i += 1;
    }
    p
};

#[repr(C)]
struct Disk {
    io: BlockIoProtocol,
    media: BlockIoMedia,
    bs: *const BootServices,
    parent: *const BlockIoProtocol,
    /// (offset on the partition, length) pairs, 16 bytes each.
    extents: *const u8,
    n: usize,
}

static mut DISK: Disk = Disk {
    io: BlockIoProtocol {
        revision: 0x0001_0000,
        media: null(),
        reset,
        read_blocks: read,
        write_blocks: write,
        flush_blocks: flush,
    },
    media: BlockIoMedia {
        media_id: 0x7073_6263,
        removable_media: Boolean(1),
        media_present: Boolean(1),
        logical_partition: Boolean(0),
        read_only: Boolean(1),
        write_caching: Boolean(0),
        block_size: CD as u32,
        io_align: 0,
        last_block: 0,
        lowest_aligned_lba: 0,
        logical_blocks_per_physical_block: 1,
        optimal_transfer_length_granularity: 0,
    },
    bs: null(),
    parent: null(),
    extents: null(),
    n: 0,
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

unsafe extern "efiapi" fn read(
    this: *const BlockIoProtocol,
    id: u32,
    lba: Lba,
    len: usize,
    buf: *mut c_void,
) -> Status {
    let d = unsafe { &*(this as *const Disk) };
    let end = (d.media.last_block + 1) * CD;
    let at = lba.checked_mul(CD);
    if id != d.media.media_id {
        return Status::MEDIA_CHANGED;
    }
    if !(len as u64).is_multiple_of(CD) {
        return Status::BAD_BUFFER_SIZE;
    }
    if buf.is_null() || at.is_none_or(|a| a + len as u64 > end) {
        return Status::INVALID_PARAMETER;
    }
    unsafe { read_at(d, at.unwrap_or(0), core::slice::from_raw_parts_mut(buf as *mut u8, len)) }
}

/// `buf` from the image at `at`.
unsafe fn read_at(d: &Disk, at: u64, buf: &mut [u8]) -> Status {
    buf.fill(0);
    let mut file = 0;
    for i in 0..d.n {
        let (on, len): (u64, u64) = unsafe { (rd(d.extents.add(16 * i)), rd(d.extents.add(16 * i + 8))) };
        let (from, to) = (at.max(file), (at + buf.len() as u64).min(file + len));
        if from < to {
            let part = &mut buf[(from - at) as usize..(to - at) as usize];
            let s = unsafe { read_parent(d, on + from - file, part) };
            if s != Status::SUCCESS {
                return s;
            }
        }
        file += len;
    }
    Status::SUCCESS
}

/// `buf` from the partition at `at`, through whole blocks of its own.
unsafe fn read_parent(d: &Disk, at: u64, buf: &mut [u8]) -> Status {
    let p = unsafe { &*d.parent };
    let (m, bs) = unsafe { (&*p.media, &*d.bs) };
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
    let v = unsafe { pages_of(bs, len) }?;
    ok(unsafe { (rt.get_variable)(name.as_ptr(), &PSBOOT, &mut attr, &mut len, v) }).ok()?;
    // Once, whatever comes of it.
    let _ = unsafe { (rt.set_variable)(name.as_ptr(), &PSBOOT, attr, 0, null()) };
    let r = unsafe { start(bs, image, core::slice::from_raw_parts(v, len)) };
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

unsafe fn start(bs: &'static BootServices, image: Handle, v: &'static [u8]) -> Result<Status, (&'static str, Status)> {
    let num = |at: usize| v.get(at..at + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap_or_default()));
    let n = v.get(64..68).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap_or_default()) as usize);
    let (Some(size), Some(file), Some(file_len)) = (num(40), num(48), num(56)) else {
        return Err(("bad PsbootChain", Status::SUCCESS));
    };
    if v.get(..12) != Some(b"PSBCHAIN\x01\0\0\0") || v.len() < 68 + 16 * n || size == 0 {
        return Err(("bad PsbootChain", Status::SUCCESS));
    }
    let parent = match unsafe { partition(bs, &v[12..36]) } {
        Some(p) => p,
        None => {
            unsafe { connect_all(bs) };
            unsafe { partition(bs, &v[12..36]) }.ok_or(("no partition with the file", Status::SUCCESS))?
        }
    };
    unsafe {
        let d = &raw mut DISK;
        (*d).bs = bs;
        (*d).parent = parent;
        (*d).extents = v.as_ptr().add(68);
        (*d).n = n;
        (*d).media.io_align = (*(*parent).media).io_align;
        (*d).media.last_block = size.div_ceil(CD) - 1;
        (*d).io.media = &raw const (*d).media;
        let mut h: Handle = null_mut();
        let path = PATH.as_ptr() as *const c_void;
        ok((bs.install_protocol_interface)(&mut h, &DevicePathProtocol::GUID, InterfaceType::NATIVE_INTERFACE, path))
            .map_err(|s| ("cannot add the CD", s))?;
        let io = &raw const (*d).io as *const c_void;
        ok((bs.install_protocol_interface)(&mut h, &BlockIoProtocol::GUID, InterfaceType::NATIVE_INTERFACE, io))
            .map_err(|s| ("cannot add the CD", s))?;
        let _ = (bs.connect_controller)(h, null_mut(), null(), Boolean(1));
        let at = image_path(bs).ok_or(("no device path for the CD", Status::SUCCESS))?;
        let mut started: Handle = null_mut();
        let (buf, n) = if file_len > 0 {
            let b = pages(bs, file_len as usize).map_err(|s| ("out of memory", s))?;
            let s = read_at(&*d, file, core::slice::from_raw_parts_mut(b, file_len as usize));
            ok(s).map_err(|s| ("cannot read the CD", s))?;
            if !core::slice::from_raw_parts(b, 2.min(file_len as usize)).starts_with(b"MZ") {
                return Err(("no EFI program where psboot found its boot loader", Status::SUCCESS));
            }
            (b as *const u8, file_len as usize)
        } else {
            (null(), 0)
        };
        ok((bs.load_image)(Boolean(0), image, at, buf, n, &mut started)).map_err(|s| ("the firmware refused it", s))?;
        Ok((bs.start_image)(started, null_mut(), null_mut()))
    }
}

/// Connects every handle, as a firmware's fast boot may have left the disk with the file unconnected.
unsafe fn connect_all(bs: &BootServices) {
    let (mut n, mut list): (usize, *mut Handle) = (0, null_mut());
    if unsafe { (bs.locate_handle_buffer)(0, null(), null(), &mut n, &mut list) } == Status::SUCCESS {
        for i in 0..n {
            let _ = unsafe { (bs.connect_controller)(*list.add(i), null_mut(), null(), Boolean(1)) };
        }
    }
}

unsafe fn pages_of(bs: &BootServices, len: usize) -> Option<*mut u8> {
    unsafe { crate::pages_of(bs, len, MemoryType::LOADER_DATA) }.ok()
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

/// FILE on the CD's El Torito image (a child of the disk), else on the disk.
unsafe fn image_path(bs: &BootServices) -> Option<*const DevicePathProtocol> {
    let mine = &PATH[..20];
    let all = || unsafe { handles(bs, &DevicePathProtocol::GUID) }.filter(|(_, p)| p.starts_with(mine));
    let (_, nodes) = all().find(|(_, p)| last(p, 4, 2).is_some()).or_else(|| all().next())?;
    let name: [u16; 32] = {
        let mut w = [0; 32];
        FILE.bytes().enumerate().for_each(|(i, b)| w[i] = b as u16);
        w
    };
    let file = 4 + 2 * (FILE.len() + 1);
    let len = nodes.len() + file + 4;
    let p = unsafe { pages(bs, len) }.ok()?;
    let out = unsafe { core::slice::from_raw_parts_mut(p, len) };
    out[..nodes.len()].copy_from_slice(nodes);
    let f = &mut out[nodes.len()..];
    f[..4].copy_from_slice(&[4, 4, file as u8, (file >> 8) as u8]);
    for (i, c) in name[..=FILE.len()].iter().enumerate() {
        f[4 + 2 * i..6 + 2 * i].copy_from_slice(&c.to_le_bytes());
    }
    f[file..file + 4].copy_from_slice(&[0x7f, 0xff, 4, 0]);
    Some(p as *const DevicePathProtocol)
}
