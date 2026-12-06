//! The image PsbootChain names, started once after a restart: a CD image file as a block device, which the
//! firmware's El Torito driver takes, or a FAT disk of files (vfat.rs). Under Secure Boot only once someone at the
//! console said yes.
use crate::devpath::{self, Node};
use crate::efi::{self, Handles, ok, pages};
use crate::text::{Text, Ucs2};
use core::ffi::c_void;
use core::ptr::{null, null_mut};
use psboot_chain::{Part, Request};
use uefi_raw::protocol::block::{BlockIoMedia, BlockIoProtocol, Lba};
use uefi_raw::protocol::console::InputKey;
use uefi_raw::protocol::device_path::{DevicePathProtocol, DeviceSubType, DeviceType};
use uefi_raw::table::boot::{BootServices, InterfaceType};
use uefi_raw::table::runtime::VariableAttributes;
use uefi_raw::table::system::SystemTable;
use uefi_raw::{Boolean, Guid, Handle, Status, guid};

const PSBOOT: Guid = guid!("db576f29-6644-409e-b03d-2342b173d529");
const CD: u64 = 2048;
#[cfg(target_arch = "x86_64")]
const FILE: &str = "\\EFI\\BOOT\\BOOTX64.EFI";
#[cfg(not(target_arch = "x86_64"))]
const FILE: &str = "\\EFI\\BOOT\\BOOTAA64.EFI";

pub type Fail = (&'static str, Status);
pub const BAD: Fail = ("bad PsbootChain", Status::SUCCESS);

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

/// A file's bytes on a partition.
#[derive(Clone, Copy)]
pub struct Extents {
    pub parent: *const BlockIoProtocol,
    pub list: psboot_chain::Extents<'static>,
}

impl Extents {
    /// `buf` from the file at `at`; zeros past its end.
    pub unsafe fn read(&self, bs: &BootServices, at: u64, buf: &mut [u8]) -> Status {
        buf.fill(0);
        let mut file = 0;
        for (on, len) in self.list.iter() {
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
    file: Extents { parent: null(), list: psboot_chain::Extents::NONE },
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
    unsafe { efi::free_pages(bs, tmp, (last - first) as usize) };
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
    let v = unsafe { pages(bs, len) }.ok()?;
    ok(unsafe { (rt.get_variable)(name.as_ptr(), &PSBOOT, &mut attr, &mut len, v) }).ok()?;
    // Once, whatever comes of it.
    let _ = unsafe { (rt.set_variable)(name.as_ptr(), &PSBOOT, attr, 0, null()) };
    let v = unsafe { core::slice::from_raw_parts(v, len) };
    let r = psboot_chain::decode(v);
    // Root in the OS can set it: under Secure Boot only someone at the console starts what it names.
    if let Ok(q) = &r
        && efi::secure_boot(st)
        && !efi::setup_mode(st)
        && !unsafe { allowed(st, bs, q) }
    {
        print(st, Text::new().ascii(b"psboot-stub: not started; booting as usual\r\n").get());
        return None;
    }
    let r = match r {
        Ok(Request::Cd { part, size, file, extents }) => unsafe { cd(bs, image, &part, size, file, extents) },
        Ok(Request::Files(files)) => unsafe { crate::vfat::start(bs, image, files) },
        Err(_) => Err(BAD),
    };
    r.map_err(|(e, s)| say(st, e, s)).ok()
}

fn say(st: &SystemTable, e: &str, s: Status) {
    let mut t = Text::new();
    t.ascii(b"psboot-stub: cannot start the image: ").ascii(e.as_bytes());
    if s != Status::SUCCESS {
        t.ascii(b" (status 0x").hex(s.0 as u64, 16).ascii(b")");
    }
    print(st, t.ascii(b"\r\n").get());
}

/// `t`, with its NUL, on the console.
fn print(st: &SystemTable, t: &[u16]) {
    if !st.stdout.is_null() {
        let _ = unsafe { ((*st.stdout).output_string)(st.stdout, t.as_ptr()) };
    }
}

/// Whether the person at the console lets `r` start: Enter or y within 10 s.
unsafe fn allowed(st: &SystemTable, bs: &BootServices, r: &Request) -> bool {
    let mut t = Ucs2::<240>::new();
    t.ascii(b"psboot-stub: start ");
    describe(r, &mut t);
    t.ascii(b"?\r\nEnter or y starts it; another key, or none for 10 s, boots as usual.\r\n");
    print(st, t.get());
    let input = st.stdin;
    if input.is_null() {
        return false;
    }
    // Not a key pressed before the question.
    let _ = unsafe { ((*input).reset)(input, Boolean(0)) };
    for _ in 0..1000 {
        let mut k = InputKey::default();
        if unsafe { ((*input).read_key_stroke)(input, &mut k) } == Status::SUCCESS {
            return b"\r\nyY".map(u16::from).contains(&k.unicode_char);
        }
        let _ = unsafe { (bs.stall)(10_000) };
    }
    false
}

/// What `r` starts, in one line: of printable ASCII only, as root wrote the paths.
fn describe<const N: usize>(r: &Request, t: &mut Ucs2<N>) {
    match r {
        Request::Cd { part, size, file, .. } => {
            t.ascii(if file.1 > 0 { b"the EFI program" } else { b"the El Torito image" });
            t.ascii(b" of a CD image of ").num(size.div_ceil(1 << 20), 1).ascii(b" MiB on partition ");
            t.num(part.n as u64, 1);
        }
        Request::Files(files) => {
            for (i, f) in files.clone().enumerate() {
                let Ok(f) = f else { break };
                t.ascii([&b""[..], b" from a disk with ", b", "][i.min(2)])
                    .extend(f.path.iter().map(|&c| if (0x20..0x7f).contains(&c) { c as u16 } else { b'?' as u16 }));
            }
        }
    }
}

/// The partition `part` names, connecting every handle first when it is not found, as a firmware's fast boot may
/// leave disks unconnected.
pub unsafe fn partition_of(bs: &BootServices, part: &Part) -> Result<*const BlockIoProtocol, Fail> {
    match unsafe { partition(bs, part) } {
        Some(p) => Ok(p),
        None => {
            efi::connect_all(bs);
            unsafe { partition(bs, part) }.ok_or(("no partition with the file", Status::SUCCESS))
        }
    }
}

unsafe fn cd(
    bs: &'static BootServices,
    image: Handle,
    part: &Part,
    size: u64,
    (file, file_len): (u64, u64),
    list: psboot_chain::Extents<'static>,
) -> Result<Status, Fail> {
    let parent = unsafe { partition_of(bs, part) }?;
    unsafe {
        let d = &raw mut DISK;
        (*d).bs = bs;
        (*d).file = Extents { parent, list };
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
        run(bs, image, path(bs, DeviceSubType::MEDIA_CD_ROM, FILE)?, buf)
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

/// The last node of `path` of type `ty`, `sub`.
fn last(path: &[u8], ty: DeviceType, sub: DeviceSubType) -> Option<Node<'_>> {
    devpath::nodes(path).filter(|n| n.is(ty, sub)).last()
}

/// The partition `part` names whose hard drive node ends its path.
unsafe fn partition(bs: &BootServices, part: &Part) -> Option<*const BlockIoProtocol> {
    let is = |n: Node| {
        devpath::hard_drive(n).is_some_and(|hd| {
            let sig = hd.partition_signature;
            match (part.gpt, hd.signature_type) {
                (true, devpath::SIGNATURE_GUID) => sig == part.sig,
                (false, devpath::SIGNATURE_MBR) => sig[..4] == part.sig[..4] && { hd.partition_number } == part.n,
                _ => false,
            }
        })
    };
    let hd = |p: &[u8]| last(p, DeviceType::MEDIA, DeviceSubType::MEDIA_HARD_DRIVE).is_some_and(is);
    let disks = Handles::new(bs, Some(&BlockIoProtocol::GUID));
    let h = disks.iter().find(|&h| unsafe { efi::device_path(bs, h) }.is_some_and(hd))?;
    unsafe { efi::protocol::<BlockIoProtocol>(bs, h, &BlockIoProtocol::GUID) }.map(|p| p as *const _)
}

/// `file` (ASCII, `/` or `\\` between names) on the child of psboot's disk whose path ends in a media node `sub`,
/// else on the disk.
pub unsafe fn path(bs: &BootServices, sub: DeviceSubType, file: &str) -> Result<*const DevicePathProtocol, Fail> {
    let mine = &PATH[..20];
    let paths = Handles::new(bs, Some(&DevicePathProtocol::GUID));
    let all = || paths.iter().filter_map(|h| unsafe { efi::device_path(bs, h) }).filter(|p| p.starts_with(mine));
    let nodes = all()
        .find(|p| last(p, DeviceType::MEDIA, sub).is_some())
        .or_else(|| all().next())
        .ok_or(("no device path for the disk", Status::SUCCESS))?;
    let lead = !file.starts_with(['/', '\\']);
    let chars = lead.then_some(b'\\').into_iter().chain(file.bytes().map(|c| if c == b'/' { b'\\' } else { c }));
    unsafe { devpath::with_file(bs, nodes, chars.map(u16::from)) }.map_err(|s| ("out of memory", s))
}
