//! psboot's Windows installer helper: psboot-stub puts it in boot.wim as `Windows\System32\winpeshl.exe`, with the
//! file it replaces and the ISO psboot started after it. It mounts the ISO, where Setup finds its files, puts the
//! real winpeshl.exe back and starts it. What it does goes to X:\psboot.log.
#![no_std]
#![no_main]
use core::ffi::c_void;
use core::ptr::null_mut;

type Handle = *mut c_void;
const INVALID: Handle = -1isize as Handle;

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetModuleFileNameW(m: Handle, name: *mut u16, size: u32) -> u32;
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        sa: *mut c_void,
        how: u32,
        flags: u32,
        t: Handle,
    ) -> Handle;
    fn ReadFile(f: Handle, buf: *mut u8, n: u32, read: *mut u32, o: *mut c_void) -> i32;
    fn WriteFile(f: Handle, buf: *const u8, n: u32, written: *mut u32, o: *mut c_void) -> i32;
    fn SetFilePointer(f: Handle, low: i32, high: *mut i32, how: u32) -> u32;
    fn GetFileSizeEx(f: Handle, size: *mut i64) -> i32;
    fn CloseHandle(h: Handle) -> i32;
    fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
    fn GetLogicalDrives() -> u32;
    fn GetFileAttributesExW(name: *const u16, level: u32, data: *mut u32) -> i32;
    fn Sleep(ms: u32);
    fn VirtualAlloc(at: *mut c_void, size: usize, ty: u32, protect: u32) -> *mut u8;
    fn CreateProcessW(
        app: *const u16,
        cmd: *mut u16,
        psa: *mut c_void,
        tsa: *mut c_void,
        inherit: i32,
        flags: u32,
        env: *mut c_void,
        dir: *const u16,
        si: *mut u64,
        pi: *mut Handle,
    ) -> i32;
    fn WaitForSingleObject(h: Handle, ms: u32) -> u32;
    fn GetLastError() -> u32;
    fn LoadLibraryW(name: *const u16) -> Handle;
    fn GetProcAddress(m: Handle, name: *const u8) -> *mut c_void;
    fn ExitProcess(code: u32) -> !;
}

type Open = unsafe extern "system" fn(*const u32, *const u16, u32, u32, *const u32, *mut Handle) -> u32;
type Attach = unsafe extern "system" fn(Handle, *mut c_void, u32, u32, *const u32, *mut c_void) -> u32;

// What the compiler calls by name.
#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "C" {
    pub fn __chkstk();
    pub fn memcpy(d: *mut c_void, s: *const c_void, n: usize) -> *mut c_void;
    pub fn memmove(d: *mut c_void, s: *const c_void, n: usize) -> *mut c_void;
    pub fn memset(d: *mut c_void, c: i32, n: usize) -> *mut c_void;
    pub fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> i32;
}

const MAGIC: &[u8; 8] = b"PSBOOTPE";
const MAX: usize = 1024;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { ExitProcess(1) }
}

/// A NUL-terminated UTF-16 string.
struct Wide {
    b: [u16; MAX],
    n: usize,
}

impl Wide {
    fn new() -> Wide {
        Wide { b: [0; MAX], n: 0 }
    }

    fn push(&mut self, s: &[u16]) -> &mut Wide {
        for &c in s {
            if self.n + 1 < MAX {
                self.b[self.n] = c;
                self.n += 1;
            }
        }
        self.b[self.n] = 0;
        self
    }

    fn ascii(&mut self, s: &str) -> &mut Wide {
        for c in s.bytes() {
            self.push(&[c as u16]);
        }
        self
    }

    fn s(&self) -> &[u16] {
        &self.b[..self.n]
    }
}

struct Log(Handle);

impl Log {
    fn line(&self, parts: &[&[u16]]) {
        let mut b = [0u8; 2 * MAX];
        let mut n = 0;
        for p in parts.iter().copied().flatten().chain(&[b'\r' as u16, b'\n' as u16]) {
            // UTF-8, two or three bytes past ASCII; surrogates as they are.
            let c = *p as u32;
            let enc: &[u8] = &if c < 0x80 {
                [c as u8, 0, 0]
            } else if c < 0x800 {
                [0xc0 | (c >> 6) as u8, 0x80 | (c & 0x3f) as u8, 0]
            } else {
                [0xe0 | (c >> 12) as u8, 0x80 | ((c >> 6) & 0x3f) as u8, 0x80 | (c & 0x3f) as u8]
            }[..if c < 0x80 {
                1
            } else if c < 0x800 {
                2
            } else {
                3
            }];
            if n + enc.len() <= b.len() {
                b[n..n + enc.len()].copy_from_slice(enc);
                n += enc.len();
            }
        }
        let mut w = 0;
        unsafe { WriteFile(self.0, b.as_ptr(), n as u32, &mut w, null_mut()) };
    }

    fn say(&self, s: &str) {
        self.line(&[Wide::new().ascii(s).s()]);
    }

    fn error(&self, s: &str, code: u32) {
        let mut d = Wide::new();
        d.ascii(s).ascii(": error ");
        let mut digits = [0u16; 10];
        let mut i = digits.len();
        let mut v = code;
        loop {
            i -= 1;
            digits[i] = b'0' as u16 + (v % 10) as u16;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        self.line(&[d.push(&digits[i..]).s()]);
    }
}

fn wide(s: &str) -> Wide {
    let mut w = Wide::new();
    w.ascii(s);
    w
}

/// All of the file `name`.
unsafe fn read_all(name: &Wide) -> Option<&'static [u8]> {
    unsafe {
        let f = CreateFileW(name.b.as_ptr(), 0x8000_0000, 7, null_mut(), 3, 0, null_mut());
        if f == INVALID {
            return None;
        }
        let mut size = 0i64;
        let ok = GetFileSizeEx(f, &mut size) != 0 && size > 0;
        let buf = if ok { VirtualAlloc(null_mut(), size as usize, 0x3000, 4) } else { null_mut() };
        let mut at = 0usize;
        while !buf.is_null() && at < size as usize {
            let mut n = 0;
            if ReadFile(f, buf.add(at), (size as usize - at).min(1 << 24) as u32, &mut n, null_mut()) == 0 || n == 0 {
                break;
            }
            at += n as usize;
        }
        CloseHandle(f);
        (!buf.is_null() && at == size as usize).then(|| core::slice::from_raw_parts(buf, at))
    }
}

unsafe fn write_all(name: &Wide, d: &[u8]) -> bool {
    unsafe {
        let f = CreateFileW(name.b.as_ptr(), 0x4000_0000, 0, null_mut(), 2, 0x80, null_mut());
        if f == INVALID {
            return false;
        }
        let mut w = 0;
        let ok = WriteFile(f, d.as_ptr(), d.len() as u32, &mut w, null_mut()) != 0 && w as usize == d.len();
        CloseHandle(f);
        ok
    }
}

/// What psboot-stub appended: the ISO's size and path on its partition (UTF-16), and the real winpeshl.exe.
fn parts(me: &[u8]) -> Option<(u64, &[u8], &[u8])> {
    let u32_at = |i: usize| Some(u32::from_le_bytes(me.get(i..i + 4)?.try_into().ok()?) as usize);
    let end = me.len().checked_sub(8)?;
    (&me[end..] == MAGIC).then_some(())?;
    let orig_len = u32_at(end - 4)?;
    let orig_at = (end - 4).checked_sub(orig_len)?;
    let params_len = u32_at(orig_at.checked_sub(4)?)?;
    let params = me.get((orig_at - 4).checked_sub(params_len)?..orig_at - 4)?;
    let size = u64::from_le_bytes(params.get(..8)?.try_into().ok()?);
    Some((size, &params[8..], &me[orig_at..end - 4]))
}

/// The drive the ISO is on, as `L:\path`: the one with a file of its size there.
unsafe fn find(path: &[u16], size: u64, log: &Log) -> Option<Wide> {
    for _ in 0..30 {
        let drives = unsafe { GetLogicalDrives() };
        for l in 2..26 {
            if drives & (1 << l) == 0 || l == (b'X' - b'A') as u32 {
                continue;
            }
            let mut p = Wide::new();
            p.push(&[(b'A' as u32 + l) as u16, b':' as u16]).push(path);
            let mut data = [0u32; 9];
            if unsafe { GetFileAttributesExW(p.b.as_ptr(), 0, data.as_mut_ptr()) } != 0
                && ((data[7] as u64) << 32 | data[8] as u64) == size
            {
                return Some(p);
            }
        }
        log.say("waiting for the ISO's drive");
        unsafe { Sleep(1000) };
    }
    None
}

unsafe fn mount(iso: &Wide) -> Result<(), (&'static str, u32)> {
    unsafe {
        // Not where virtdisk.dll is missing: winpeshl.exe still starts.
        let dll = LoadLibraryW(wide("virtdisk.dll").b.as_ptr());
        let open = GetProcAddress(dll, c"OpenVirtualDisk".as_ptr() as *const u8);
        let attach = GetProcAddress(dll, c"AttachVirtualDisk".as_ptr() as *const u8);
        if dll.is_null() || open.is_null() || attach.is_null() {
            return Err(("virtdisk.dll", GetLastError()));
        }
        let open_vd = core::mem::transmute::<*mut c_void, Open>(open);
        let attach_vd = core::mem::transmute::<*mut c_void, Attach>(attach);
        // Its type from its extension.
        let ty = [0u32; 5];
        let params = [1u32, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let mut h = null_mut();
        let e = open_vd(ty.as_ptr(), iso.b.as_ptr(), 0x000d_0000, 0, params.as_ptr(), &mut h);
        if e != 0 {
            return Err(("OpenVirtualDisk", e));
        }
        // Read-only, after this program ends too.
        let params = [1u32, 0, 0, 0, 0, 0, 0, 0];
        let e = attach_vd(h, null_mut(), 1 | 4, 0, params.as_ptr(), null_mut());
        if e != 0 {
            return Err(("AttachVirtualDisk", e));
        }
    }
    Ok(())
}

#[unsafe(no_mangle)]
unsafe extern "system" fn start() -> ! {
    unsafe {
        let name = wide("X:\\psboot.log");
        let f = CreateFileW(name.b.as_ptr(), 0x4000_0000, 1, null_mut(), 4, 0x80, null_mut());
        if f != INVALID {
            SetFilePointer(f, 0, null_mut(), 2);
        }
        let log = Log(f);
        let mut me = Wide::new();
        me.n = GetModuleFileNameW(null_mut(), me.b.as_mut_ptr(), MAX as u32) as usize;
        log.line(&[wide("psboot: ").s(), me.s()]);
        let Some((size, path, orig)) = read_all(&me).and_then(parts) else {
            log.say("psboot: no ISO or winpeshl.exe after the program");
            ExitProcess(1)
        };
        let iso: &[u16] = core::slice::from_raw_parts(path.as_ptr() as *const u16, path.len() / 2);
        log.line(&[wide("psboot: ISO ").s(), iso]);
        // The real one where it was, this one aside.
        let mut aside = Wide::new();
        aside.push(me.s()).ascii(".psboot");
        let mut run = Wide::new();
        if MoveFileExW(me.b.as_ptr(), aside.b.as_ptr(), 1) != 0 && write_all(&me, orig) {
            run.push(me.s());
        } else {
            log.error("psboot: cannot put winpeshl.exe back", GetLastError());
            run.push(me.s()).ascii(".real.exe");
            if !write_all(&run, orig) {
                log.error("psboot: cannot write it", GetLastError());
                ExitProcess(1)
            }
        }
        match find(iso, size, &log) {
            None => log.say("psboot: the ISO is on no drive"),
            Some(at) => match mount(&at) {
                Ok(()) => log.line(&[wide("psboot: mounted ").s(), at.s()]),
                Err((what, e)) => log.error(what, e),
            },
        }
        let mut si = [0u64; 13];
        si[0] = 104;
        let mut pi = [null_mut(); 3];
        let mut cmd = Wide::new();
        cmd.push(run.s());
        if CreateProcessW(
            run.b.as_ptr(),
            cmd.b.as_mut_ptr(),
            null_mut(),
            null_mut(),
            0,
            0,
            null_mut(),
            null_mut(),
            si.as_mut_ptr(),
            pi.as_mut_ptr(),
        ) == 0
        {
            log.error("psboot: cannot start winpeshl.exe", GetLastError());
            ExitProcess(1)
        }
        WaitForSingleObject(pi[0], 0xffff_ffff);
        ExitProcess(0)
    }
}
