//! psbootctl: psboot on an ESP from Linux, and what it boots next; `usage()` says how. It comes in psboot.efi:
//! `sh psboot.efi <command>` puts it in /usr/local/bin and runs it.
mod bootvar;

use psboot_core::{config, efivar, uki};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

type Result<T = ()> = std::result::Result<T, String>;

#[cfg(target_arch = "x86_64")]
const REMOVABLE: &str = "EFI/BOOT/BOOTX64.EFI";
#[cfg(target_arch = "aarch64")]
const REMOVABLE: &str = "EFI/BOOT/BOOTAA64.EFI";
const OWN: &str = "EFI/psboot/psboot.efi";
const LABEL: &str = "psboot";

fn usage() -> &'static str {
    "usage: psbootctl [status]               psboot on the ESP, and what booted
       psbootctl install [<psboot.efi>]  as EFI/psboot/psboot.efi, first in the firmware's BootOrder; as
                                         EFI/BOOT/BOOT<ARCH>.EFI without EFI variables, under U-Boot, or with
                                         --removable (over another boot loader than systemd-boot: --force)
       psbootctl update [<psboot.efi>]   psboot where it is on the ESP when <psboot.efi> is newer (as bootctl
                                         update: never older), with psboot/uboot-shim from beside it, and
                                         psbootctl; --graceful: no error without an ESP or psboot on it
       psbootctl remove                  EFI/psboot and its boot entries; psboot/ and EFI/BOOT stay
       psbootctl config [set <word>... | unset <key>...]
                                         psboot's config on the ESP: kernel command line words, psboot.* options
       psbootctl once <word>...          options for psboot's next boot only (none: no more)
       psbootctl set-default <id> | set-oneshot <id> | set-timeout <seconds>
                                         as bootctl's, for systems without it; \"\" removes
  --esp <dir>        the ESP, else /efi, /boot/efi or /boot, the first that is FAT with EFI/ on it
  --no-variables     no boot entry
  --graceful         (update) nothing to do without an ESP or psboot on it
  --plugins <dir>    its *.psb in psboot/plugins too
<psboot.efi> is the file psbootctl came from when it is left out (sh psboot.efi <command>)."
}

#[derive(Default)]
struct Opts {
    esp: Option<PathBuf>,
    removable: bool,
    force: bool,
    no_variables: bool,
    graceful: bool,
    plugins: Option<PathBuf>,
}

fn main() -> ExitCode {
    let mut o = Opts::default();
    let mut args = vec![];
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--esp" => o.esp = it.next().map(PathBuf::from),
            "--plugins" => o.plugins = it.next().map(PathBuf::from),
            "--removable" => o.removable = true,
            "--force" => o.force = true,
            "--no-variables" => o.no_variables = true,
            "--graceful" => o.graceful = true,
            "-h" | "--help" => {
                println!("{}", usage());
                return ExitCode::SUCCESS;
            }
            _ => args.push(a),
        }
    }
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = match a[..] {
        [] | ["status"] => status(&o),
        ["install"] => install(&o, None),
        ["install", f] => install(&o, Some(f)),
        ["update"] => update(&o, None),
        ["update", f] => update(&o, Some(f)),
        ["remove"] => remove(&o),
        ["config"] => config_show(&o),
        ["config", "set", ref w @ ..] if !w.is_empty() => config_change(&o, w, &[]),
        ["config", "unset", ref k @ ..] if !k.is_empty() => config_change(&o, &[], k),
        ["once", ref w @ ..] => once(&w.join(" ")),
        ["set-default", id] => loader("LoaderEntryDefault", id),
        ["set-oneshot", id] => loader("LoaderEntryOneShot", id),
        ["set-timeout", s] => loader("LoaderConfigTimeout", s),
        _ => Err(usage().into()),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("psbootctl: {e}");
            ExitCode::FAILURE
        }
    }
}

fn is_fat(p: &Path) -> bool {
    let Ok(c) = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()) else { return false };
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    unsafe { libc::statfs(c.as_ptr(), &mut s) == 0 && s.f_type as i64 == 0x4d44 }
}

fn esp(o: &Opts) -> Result<PathBuf> {
    if let Some(e) = &o.esp {
        return Ok(e.clone());
    }
    let found =
        ["/efi", "/boot/efi", "/boot"].into_iter().map(PathBuf::from).find(|d| d.join("EFI").is_dir() && is_fat(d));
    found.ok_or_else(|| "no ESP at /efi, /boot/efi or /boot: --esp <dir>".into())
}

/// Whether an EFI program is psboot (its stub's LoaderInfo), or systemd-boot.
fn loader_of(b: &[u8]) -> Option<&'static str> {
    let has = |m: &[u8]| b.windows(m.len()).any(|w| w == m);
    [("psboot", &b"#### LoaderInfo: psboot-stub "[..]), ("systemd-boot", b"#### LoaderInfo: systemd-boot ")]
        .into_iter()
        .find(|(_, m)| has(m))
        .map(|(n, _)| n)
}

fn read(p: &Path) -> Result<Vec<u8>> {
    fs::read(p).map_err(|e| format!("{}: {e}", p.display()))
}

/// The psboot.efi to install: `given`, else the one psbootctl came from.
fn source(given: Option<&str>) -> Result<(PathBuf, Vec<u8>)> {
    let p = given.map(PathBuf::from).or_else(|| std::env::var_os("PSBOOT_EFI").map(PathBuf::from));
    let p = p.ok_or("which psboot.efi? (psbootctl install <psboot.efi>, or sh psboot.efi install)")?;
    let b = read(&p)?;
    if loader_of(&b) != Some("psboot") || uki::info_at(&mut Cursor::new(&b), 0).is_err() {
        return Err(format!("{}: not psboot", p.display()));
    }
    Ok((p, b))
}

/// `data` at `p`, all or nothing.
fn put(p: &Path, data: &[u8]) -> Result {
    let at = |e: std::io::Error| format!("{}: {e}", p.display());
    fs::create_dir_all(p.parent().unwrap()).map_err(at)?;
    config::replace(p, data).map_err(at)
}

/// psbootctl from `efi`, in place of this one when that differs.
fn refresh_self(efi: &[u8]) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(Some(gz)) = uki::section(&mut Cursor::new(efi), 0, uki::CTL, 64 << 20) else { return };
    let Ok(me) = std::env::current_exe() else { return };
    let (z, tmp) = (me.with_file_name(".psbootctl.gz"), me.with_file_name(".psbootctl.new"));
    let r = fs::write(&z, &gz).and_then(|()| gunzip(&z, &tmp));
    let _ = fs::remove_file(&z);
    let r = r.and_then(|()| {
        if fs::read(&tmp)? == fs::read(&me).unwrap_or_default() {
            return fs::remove_file(&tmp).map(|()| false);
        }
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
        fs::rename(&tmp, &me).map(|()| true)
    });
    match r {
        Ok(false) => {}
        Ok(true) => println!("{}: updated", me.display()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            eprintln!("psbootctl: {} not updated: {e}", me.display());
        }
    }
}

fn uboot() -> bool {
    efivar::text("LoaderFirmwareInfo").is_some_and(|f| f.contains("U-Boot"))
}

fn install(o: &Opts, given: Option<&str>) -> Result {
    let (src, data) = source(given)?;
    let esp = esp(o)?;
    let vars = efivar::there();
    let removable = o.removable || !vars || uboot();
    let rel = if removable { REMOVABLE } else { OWN };
    let to = esp.join(rel);
    if fs::read(&to).is_ok_and(|b| loader_of(&b).is_none()) && !o.force {
        return Err(format!("{} is another boot loader: --force to put psboot over it", to.display()));
    }
    put(&to, &data)?;
    println!("{}: psboot from {}", to.display(), src.display());
    if let Some(dir) = &o.plugins {
        for e in fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?.flatten() {
            if e.path().extension().is_some_and(|x| x == "psb") {
                let to = esp.join("psboot/plugins").join(e.file_name());
                put(&to, &read(&e.path())?)?;
                println!("{}", to.display());
            }
        }
    }
    if !removable && !o.no_variables {
        let n = bootvar::add(&esp, &format!("\\{}", OWN.replace('/', "\\")), LABEL)
            .map_err(|e| format!("{e}: no boot entry made (--removable or --no-variables)"))?;
        println!("Boot{n:04X}: {LABEL}, first in BootOrder");
    }
    refresh_self(&data);
    Ok(())
}

/// psboot's copies on the ESP.
fn copies(esp: &Path) -> Vec<PathBuf> {
    [OWN, REMOVABLE]
        .iter()
        .map(|r| esp.join(r))
        .filter(|p| fs::read(p).is_ok_and(|b| loader_of(&b) == Some("psboot")))
        .collect()
}

/// U-Boot's shim, where psboot starts from it (psboot.efi beside it on the PS5, BIOS PCs, kernel-only boards).
const SHIM: &str = "psboot/uboot-shim";

fn update(o: &Opts, given: Option<&str>) -> Result {
    let (src, data) = source(given)?;
    let esp = match esp(o) {
        Err(e) if o.graceful => {
            println!("{e}: nothing to update");
            return Ok(());
        }
        r => r?,
    };
    let there = copies(&esp);
    if there.is_empty() {
        if o.graceful {
            println!("psboot is not on {}: nothing to update", esp.display());
            return Ok(());
        }
        return Err(format!("psboot is not on {}: psbootctl install", esp.display()));
    }
    let new = version(&data);
    let mut older = false;
    for p in there {
        let have = read(&p)?;
        let had = version(&have);
        if have == data {
            println!("{}: the same", p.display());
        } else if newer(&new, &had) {
            put(&p, &data)?;
            println!("{}: psboot {new} from {} (was {had})", p.display(), src.display());
        } else {
            older = true;
            println!("{}: {had} there, not older than {new}: left", p.display());
        }
    }
    let shim = src.with_file_name("uboot-shim");
    let to = esp.join(SHIM);
    if !older && shim.is_file() && to.is_file() {
        let b = read(&shim)?;
        if read(&to)? != b {
            put(&to, &b)?;
            println!("{}: from {}", to.display(), shim.display());
        }
    }
    refresh_self(&data);
    Ok(())
}

/// A psboot.efi's version: its [`uki::VERSION`] section, else its stub's LoaderInfo.
fn version(b: &[u8]) -> String {
    if let Ok(Some(v)) = uki::section(&mut Cursor::new(b), 0, uki::VERSION, 4096) {
        return String::from_utf8_lossy(&v).trim().to_string();
    }
    let m = b"#### LoaderInfo: psboot-stub ";
    let at = b.windows(m.len()).position(|w| w == m).map(|i| i + m.len());
    let rest = at.map(|i| &b[i..b.len().min(i + 64)]).unwrap_or_default();
    String::from_utf8_lossy(rest).split(' ').next().unwrap_or_default().to_string()
}

/// Whether version a is newer than b, as systemd's strverscmp_improved orders them: runs of digits by value, the
/// rest by byte; nothing at all is the oldest.
fn newer(a: &str, b: &str) -> bool {
    use std::cmp::Ordering;
    let runs = |s: &str| -> Vec<String> {
        let mut v: Vec<String> = vec![];
        for c in s.chars() {
            match v.last_mut() {
                Some(l) if l.chars().next().is_some_and(|f| f.is_ascii_digit()) == c.is_ascii_digit() => l.push(c),
                _ => v.push(c.to_string()),
            }
        }
        v
    };
    let (a, b) = (runs(a), runs(b));
    for (x, y) in a.iter().zip(&b) {
        let o = match (x.parse::<u128>(), y.parse::<u128>()) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            _ => x.cmp(y),
        };
        if o != Ordering::Equal {
            return o == Ordering::Greater;
        }
    }
    a.len() > b.len()
}

fn remove(o: &Opts) -> Result {
    let esp = esp(o)?;
    let own = esp.join(OWN);
    match fs::remove_file(&own) {
        Ok(()) => println!("{}: removed", own.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", own.display())),
    }
    let _ = fs::remove_dir(own.parent().unwrap());
    if efivar::there() {
        for n in bootvar::remove(&format!("\\{}", OWN.replace('/', "\\")))? {
            println!("Boot{n:04X}: removed");
        }
    }
    Ok(())
}

/// psboot's config file: the first there is in the directories of its copies, then psboot/ at the top.
fn config_file(esp: &Path) -> PathBuf {
    let dirs: Vec<PathBuf> = copies(esp).iter().filter_map(|c| Some(c.parent()?.join("config"))).collect();
    let top = esp.join("psboot/config");
    dirs.into_iter().find(|f| f.is_file()).unwrap_or(top)
}

fn words(f: &Path) -> Result<Vec<String>> {
    match fs::read_to_string(f) {
        Ok(t) => Ok(t.split_whitespace().map(String::from).collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(format!("{}: {e}", f.display())),
    }
}

fn config_show(o: &Opts) -> Result {
    let f = config_file(&esp(o)?);
    println!("{}: {}", f.display(), words(&f)?.join(" "));
    Ok(())
}

fn config_change(o: &Opts, set: &[&str], unset: &[&str]) -> Result {
    let f = config_file(&esp(o)?);
    let mut w = words(&f)?;
    set.iter().for_each(|s| config::put(&mut w, s));
    w.retain(|x| !unset.contains(&config::key(x)));
    put(&f, (w.join(" ") + "\n").as_bytes())?;
    println!("{}: {}", f.display(), w.join(" "));
    Ok(())
}

fn vars() -> Result {
    if efivar::there() { Ok(()) } else { Err("no EFI variables".into()) }
}

fn once(words: &str) -> Result {
    vars()?;
    let p = efivar::path(&efivar::name(efivar::OPTIONS_ONE_SHOT, efivar::PSBOOT));
    let r = match words.is_empty() {
        true => efivar::unset(&p).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }),
        false => efivar::set(&p, &[&efivar::NV_BS_RT.to_le_bytes()[..], &efivar::utf16([words])].concat()),
    };
    r.map_err(|e| format!("{}: {e}", efivar::OPTIONS_ONE_SHOT))
}

fn loader(name: &str, value: &str) -> Result {
    vars()?;
    let r = match value.is_empty() {
        true => efivar::unset(&efivar::path(&efivar::loader(name)))
            .or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }),
        false => efivar::set_loader(name, &efivar::utf16([value])),
    };
    r.map_err(|e| format!("{name}: {e}"))
}

fn status(o: &Opts) -> Result {
    match esp(o) {
        Ok(esp) => {
            println!("ESP: {}", esp.display());
            for p in [OWN, REMOVABLE].iter().map(|r| esp.join(r)) {
                let Ok(b) = fs::read(&p) else { continue };
                let what = match loader_of(&b) {
                    Some("psboot") => {
                        let rel = uki::info_at(&mut Cursor::new(&b), 0).map(|i| i.osrel).unwrap_or_default();
                        let hash: String = Sha256::digest(&b)[..6].iter().map(|x| format!("{x:02x}")).collect();
                        format!("{}, sha256 {hash}…", uki::osrel(&rel, "PRETTY_NAME").unwrap_or("psboot"))
                    }
                    Some(l) => l.into(),
                    None => "another boot loader".into(),
                };
                println!("  {}: {what}", p.display());
            }
            let plugins: Vec<String> = fs::read_dir(esp.join("psboot/plugins"))
                .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
                .unwrap_or_default();
            if !plugins.is_empty() {
                println!("  plugins: {}", plugins.join(" "));
            }
            let f = config_file(&esp);
            println!("  config: {}", words(&f).unwrap_or_default().join(" "));
        }
        Err(e) => println!("{e}"),
    }
    if !efivar::there() {
        println!("No EFI variables.");
        return Ok(());
    }
    println!("Secure Boot: {}", if efivar::secure_boot() { "on" } else { "off" });
    for (what, v) in [
        ("Firmware", "LoaderFirmwareInfo"),
        ("Boot loader", "LoaderInfo"),
        ("Stub", "StubInfo"),
        ("Booted entry", "LoaderEntrySelected"),
        ("Default entry", "LoaderEntryDefault"),
        ("One-shot entry", "LoaderEntryOneShot"),
        ("Timeout", "LoaderConfigTimeout"),
    ] {
        if let Some(t) = efivar::text(v) {
            println!("{what}: {t}");
        }
    }
    if let Some(t) = efivar::text_of(&efivar::name(efivar::OPTIONS_ONE_SHOT, efivar::PSBOOT)) {
        println!("Next boot's options: {t}");
    }
    let order = bootvar::order();
    for (n, label, file) in bootvar::list() {
        if file.as_deref().is_some_and(|f| f.to_ascii_lowercase().contains("psboot")) || label == LABEL {
            let at = order
                .iter()
                .position(|&x| x == n)
                .map_or("not in BootOrder".into(), |i| format!("BootOrder {}", i + 1));
            println!("Boot{n:04X}: {label} {} ({at})", file.unwrap_or_default());
        }
    }
    Ok(())
}

/// `gz` unpacked into `to` by the system's gzip, as the shell script in psboot.efi does it (std::process costs 15 KB).
fn gunzip(gz: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let o = fs::File::create(to)?;
    let z = std::ffi::CString::new(gz.as_os_str().as_bytes())?;
    let argv = [c"gzip".as_ptr(), c"-dc".as_ptr(), z.as_ptr(), std::ptr::null()];
    let mut st = 0;
    // SAFETY: the child calls only dup2, execvp and _exit.
    let ok = unsafe {
        match libc::fork() {
            0 => {
                libc::dup2(o.as_raw_fd(), 1);
                libc::execvp(argv[0], argv.as_ptr());
                libc::_exit(127)
            }
            -1 => false,
            pid => libc::waitpid(pid, &mut st, 0) == pid && libc::WIFEXITED(st) && libc::WEXITSTATUS(st) == 0,
        }
    };
    if ok { Ok(()) } else { Err(std::io::Error::other("gzip -dc failed")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(newer("0.1.0+nightly.20261209000000-gabc", "0.1.0+nightly.20261208235959-gfff"));
        assert!(!newer("0.1.0+nightly.20261208000000-gabc", "0.1.0+nightly.20261208000000-gabc"));
        assert!(!newer("0.1.0", "0.1.0+nightly.20261208000000-gabc"));
        // A copy without .psbver has its stub's version.
        assert!(newer("0.1.0+nightly.20261208000000-gabc", "0.1.0"));
        assert!(newer("0.10.0", "0.9.3"));
        assert!(newer("0.1.0", ""));
        assert!(!newer("", "0.1.0"));
    }
}
