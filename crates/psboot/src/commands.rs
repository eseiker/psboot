//! The menu's command line (C), a console as GRUB's: psboot's commands ([`COMMANDS`]), under GRUB's names where
//! it has them, else sh's.
use crate::typed::{self, Typed};
use crate::{Boot, Picked, Place, Plugin, Policy, Power, disk, fail, launch, log, mount, policy, title, ui};
use psboot_blk::probe::probe;
use psboot_blk::root::{Disks, Sysfs};
use psboot_core::{MNT, config};
use std::fs;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, Instant};

/// Said when it opens.
const NOTE: &str = "help lists psboot's commands; any other line runs by sh. Tab completes, Up and Down bring lines \
back, Esc goes back to the menu.";

/// How long a line sh runs may take, and how much of what it writes is shown.
const SH_LIMIT: Duration = Duration::from_secs(30);
const SH_OUTPUT: usize = 256 << 10;

/// A command's name, its arguments, and what it does.
const COMMANDS: &[(&str, &str, &str)] = &[
    ("ls", "", "the file systems on the disks, as root names them: by label, UUID and partition UUID"),
    ("root", "[<disk>]", "mounts a disk read-only on /mnt: LABEL=, UUID=, PARTUUID= or /dev/...; alone, says which"),
    ("search", "[--file|--label|--fs-uuid] <name>", "the same for the first file system with that file, label or UUID"),
    (
        "linux",
        "<kernel> [<argument>...]",
        "the kernel to boot, on the root (without one, in psboot's initramfs), and its arguments, as they are",
    ),
    ("initrd", "<file>", "its initramfs"),
    ("uki", "<file> [<argument>...]", "a unified kernel image's kernel and initramfs, in place of both"),
    ("boot", "", "boots them"),
    (
        "set",
        "[<word>...]",
        "shows psboot's config, read after the kernel command line; with words, sets psboot's options (menu=, \
         entry=...; psboot. is added) or kernel arguments in it for this boot, each replacing the one with its key",
    ),
    ("unset", "<key>...", "takes words out of it for this boot"),
    ("save", "", "writes it there"),
    ("lsmod", "", "the kernel's modules that are loaded"),
    ("insmod", "<module> [<parameter>...]", "loads one, as modprobe does"),
    ("cd", "[<dir>]", "the directory sh's commands run in"),
    ("sh", "", "leaves for a shell on the console; its exit comes back to the menu"),
    ("reboot", "", "restarts the machine"),
    ("halt", "", "switches it off"),
    ("help", "[<command>]", "this, or what one command does"),
    ("exit", "", "back to the menu; so are normal and Esc"),
    ("normal", "", "back to the menu"),
];

const KEYS: &str = "GRUB's keys edit the line: Ctrl-a, Ctrl-e, Ctrl-b, Ctrl-f move, Ctrl-d, Ctrl-h delete, Ctrl-k, \
Ctrl-u, Ctrl-w cut, Ctrl-y puts back, Ctrl-p and Ctrl-n are Up and Down. In the menu e edits an entry as linux and \
initrd (or uki) lines: Ctrl-x or F10 boots it, Ctrl-c or F2 comes here, Esc leaves.

Under Secure Boot only the menu's entries boot, as they are: linux, initrd, uki, boot, insmod, sh and lines \
that are not psboot's are refused, and set takes psboot's options only. loader.conf's `editor no` turns off e and \
this command line.";

const NO_SHELL: &str = "Secure Boot: no shell, only psboot's commands (help)";

pub struct Commands;

impl Plugin for Commands {
    fn name(&self) -> &'static str {
        "commands"
    }

    fn items(&self, place: Place) -> Vec<ui::Item> {
        if place != Place::Advanced || !policy().console {
            return vec![];
        }
        let look = ui::Look::system("terminal", "Command line", ui::accent::SYSTEM);
        vec![ui::Item {
            title: "Command line".into(),
            root: "psboot's commands and sh".into(),
            look,
            ..Default::default()
        }]
    }

    fn picked(&self, _place: Place, _n: usize) -> Picked {
        run();
        Picked::Nothing
    }

    fn console(&self) -> Option<fn()> {
        Some(run)
    }
}

/// How a command ended.
enum Done {
    /// What it says: nothing when it worked, as in GRUB.
    Said(String),
    /// It is not psboot's: sh runs the line.
    Sh,
    Exit,
    Shell,
    /// A kernel, its initramfs and its arguments.
    Boot(PathBuf, PathBuf, Vec<String>),
    Power(Power),
}

/// Commands typed until Esc or `exit`.
fn run() {
    let mut con = ui::Console::open(title());
    con.print(NOTE);
    let (mut t, allowed) = (Typed::default(), policy());
    log!("Command?");
    while let Some(cmd) = con.read(&|before| complete(&t, before)) {
        let cmd = cmd.trim();
        if cmd.is_empty() {
            continue;
        }
        match exec(&mut t, cmd, &allowed) {
            Done::Said(s) if s.is_empty() => {}
            Done::Said(s) => con.print(&s),
            Done::Sh => con.print(&command(cmd)),
            Done::Exit => break,
            // What follows shows on the screen the console had.
            Done::Shell => {
                drop(con);
                fail("shell from the boot menu")
            }
            Done::Boot(kernel, initrd, options) => {
                drop(con);
                let dev = t.root.clone().unwrap_or_default();
                let spec = dev.display().to_string();
                let title = format!("{} (typed)", kernel.display());
                let file = kernel.clone();
                let (id, extra, trusted) = (String::new(), vec![], false);
                let stub = crate::stub::Stub::other();
                launch(Boot { dev, spec, id, title, kernel, initrd, options, extra, file, trusted, stub })
            }
            Done::Power(p) => {
                drop(con);
                fail(crate::power(p))
            }
        }
        log!("$ {cmd}");
    }
    if t.root.is_some() {
        disk::umount(psboot_core::MNT_C);
    }
}

/// Does `cmd` when it is one of psboot's and `allowed`.
fn exec(t: &mut Typed, cmd: &str, allowed: &Policy) -> Done {
    let (word, rest) = cmd.split_once(char::is_whitespace).map_or((cmd, ""), |(w, r)| (w, r.trim()));
    let said = |r: Result<String, String>| Done::Said(r.unwrap_or_else(|e| e));
    if let Some(r) = t.command(word, rest, !allowed.typed_boot) {
        return said(r.map(|()| String::new()));
    }
    match (word, rest) {
        ("ls", "") => Done::Said(disks().iter().map(|d| listed(d, t)).collect::<Vec<_>>().join("\n")),
        ("root", _) => said(root(t, rest)),
        ("search", _) => said(search(t, rest)),
        ("boot", "") => match t.files(!allowed.typed_boot) {
            Ok((kernel, initrd, options)) => Done::Boot(kernel, initrd, options),
            Err(e) => Done::Said(e),
        },
        ("set", _) => Done::Said(set(rest, allowed.extra_args)),
        ("unset", _) => {
            let gone: Vec<&str> =
                rest.split_whitespace().filter(|k| config::unset(&word_of(k)) || config::unset(k)).collect();
            Done::Said(format!("{} taken out", if gone.is_empty() { "nothing".into() } else { gone.join(" ") }))
        }
        ("save", "") => Done::Said(match config::save() {
            Ok((f, d)) => format!("{} on {}: {}", f.display(), d.display(), config::words().join(" ")),
            Err(e) => format!("cannot save the config: {e}"),
        }),
        ("lsmod", "") => said(lsmod()),
        ("insmod", _) => said(insmod(rest, allowed.shell)),
        ("cd", _) => said(
            std::env::set_current_dir(if rest.is_empty() { "/" } else { rest })
                .map(|()| String::new())
                .map_err(|e| format!("{rest}: {e}")),
        ),
        ("sh", "") if allowed.shell => Done::Shell,
        ("reboot", "") => Done::Power(Power::Restart),
        ("halt", "") => Done::Power(Power::Off),
        ("help", _) => Done::Said(help(rest)),
        ("exit" | "normal", "") => Done::Exit,
        _ if !allowed.shell => Done::Said(NO_SHELL.into()),
        _ => Done::Sh,
    }
}

fn help(about: &str) -> String {
    let line = |c: &(&str, &str, &str)| format!("{}: {}.", [c.0, c.1].join(" ").trim_end(), c.2);
    if about.is_empty() {
        let intro = format!(
            "psboot's commands, under GRUB's names where it has them. Any other line runs by sh, with no input, for \
             {} s at most; so do cat and echo, and ls with arguments, which see the root on /mnt.",
            SH_LIMIT.as_secs()
        );
        return format!("{intro}\n\n{}\n\n{KEYS}", COMMANDS.iter().map(line).collect::<Vec<_>>().join("\n"));
    }
    COMMANDS.iter().find(|c| c.0 == about).map_or_else(|| format!("{about} is not psboot's: sh runs it"), line)
}

/// The file systems on the disks: the node, the kind, and the names `root` takes for it.
fn disks() -> Vec<(PathBuf, &'static str, Vec<String>)> {
    let parts = Sysfs.partitions();
    let found = |dev: PathBuf| {
        let f = probe(&dev)?;
        let part = parts.iter().find(|p| p.dev == dev).map_or("", |p| p.entry.uuid.as_str());
        let names = [("LABEL", f.label.as_str()), ("UUID", f.uuid.as_str()), ("PARTUUID", part)];
        let names = names.iter().filter(|n| !n.1.is_empty()).map(|(k, v)| format!("{k}={v}")).collect();
        Some((dev, f.kind, names))
    };
    Sysfs.devices().into_iter().filter_map(found).collect()
}

/// A file system as `ls` shows it.
fn listed((dev, kind, names): &(PathBuf, &str, Vec<String>), t: &Typed) -> String {
    let root = if t.root.as_ref() == Some(dev) { format!(" (the root, on {MNT})") } else { String::new() };
    format!("{}: {kind} {}{root}", dev.display(), names.join(" "))
}

fn root(t: &mut Typed, spec: &str) -> Result<String, String> {
    if spec.is_empty() {
        return Ok(t.root.as_ref().map_or("no root".into(), |d| d.display().to_string()));
    }
    let dev = disk::node(spec).or_else(|| Some(PathBuf::from(spec)).filter(|p| p.exists()));
    let dev = dev.ok_or_else(|| format!("{spec}: not found"))?;
    if t.root.take().is_some() {
        disk::umount(psboot_core::MNT_C);
    }
    mount(&dev).map_err(|e| format!("cannot mount {}: {e}", dev.display()))?;
    t.root = Some(dev.clone());
    Ok(format!("{} on {MNT}, read-only", dev.display()))
}

/// GRUB's search, as with its --set=root: the first file system with a file, a label or a UUID is the root.
fn search(t: &mut Typed, rest: &str) -> Result<String, String> {
    let (mut by, mut name) = ("--file", None);
    let mut words = rest.split_whitespace().peekable();
    while let Some(w) = words.next() {
        match w {
            "--file" | "-f" | "--label" | "-l" | "--fs-uuid" | "-u" => by = w,
            // The variable to set: the root is all there is.
            "--set" | "-s" => drop(words.next_if_eq(&"root")),
            // --set=root, --no-floppy, hints.
            w if w.starts_with('-') => {}
            w => name = Some(w),
        }
    }
    let name = name.ok_or("search [--file|--label|--fs-uuid] <name>")?;
    let spec = match by {
        "--label" | "-l" => format!("LABEL={name}"),
        "--fs-uuid" | "-u" => format!("UUID={name}"),
        _ => with_file(name).ok_or_else(|| format!("{name}: on no file system"))?.display().to_string(),
    };
    root(t, &spec)
}

/// The first file system with `file` on it; each is looked at as the menu looks at them, replaying no journal.
fn with_file(file: &str) -> Option<PathBuf> {
    disks().into_iter().map(|d| d.0).find(|dev| {
        if disk::peek(dev).is_err() {
            return false;
        }
        let there = Path::new(MNT).join(file.trim_start_matches('/')).exists();
        disk::umount(psboot_core::MNT_C);
        there
    })
}

/// Each module's name, its size, how many use it and which.
fn lsmod() -> Result<String, String> {
    let all = fs::read_to_string("/proc/modules").map_err(|e| format!("/proc/modules: {e}"))?;
    Ok(all.lines().map(|l| l.split(' ').take(4).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join("\n"))
}

fn insmod(rest: &str, shell: bool) -> Result<String, String> {
    if !shell {
        return Err("Secure Boot: no modules loaded by hand".into());
    }
    if rest.is_empty() {
        return Err("insmod <module> [<parameter>...]".into());
    }
    let run = Command::new("modprobe").args(rest.split_whitespace()).stdin(Stdio::null()).output();
    let out = run.map_err(|e| format!("modprobe: {e}"))?;
    Ok(String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).trim_end().to_string())
}

/// `w` with `psboot.` when it is one of psboot's options.
fn word_of(w: &str) -> String {
    let k = config::key(w);
    if crate::options().contains(&k) { format!("psboot.{w}") } else { w.into() }
}

fn set(words: &str, extra_args: bool) -> String {
    for w in words.split_whitespace().map(word_of) {
        if !extra_args && !w.starts_with("psboot.") {
            return format!("{w}: Secure Boot: no kernel arguments");
        }
        if config::key(&w).strip_prefix("psboot.").is_some_and(|k| crate::KERNEL_ONLY.contains(&k)) {
            return format!("{}: only on the kernel command line", config::key(&w));
        }
        if let Err(e) = config::set(&w) {
            return e;
        }
    }
    let now = config::words();
    if now.is_empty() { "the config is empty".into() } else { now.join("\n") }
}

/// Tab: for the first word psboot's commands and the programs sh finds; after `root` the disks, after `linux`,
/// `initrd` and `uki` files on the root; after sh's commands files as sh sees them.
fn complete(t: &Typed, before: &str) -> Vec<String> {
    let starts = |all: Vec<String>, word: &str| {
        let mut found: Vec<String> = all.into_iter().filter(|c| c.starts_with(word)).collect();
        found.sort();
        found.dedup();
        found
    };
    let commands = || COMMANDS.iter().map(|c| c.0.to_string());
    let Some((word, rest)) = before.split_once(char::is_whitespace) else {
        // sh's own, when none is set.
        let path = std::env::var("PATH").unwrap_or_else(|_| "/sbin:/usr/sbin:/bin:/usr/bin".into());
        let programs = path.split(':').flat_map(|d| fs::read_dir(d).into_iter().flatten().flatten());
        return starts(
            commands().chain(programs.map(|e| e.file_name().to_string_lossy().into_owned())).collect(),
            before,
        );
    };
    let last = rest.rsplit(char::is_whitespace).next().unwrap_or_default();
    match word {
        "linux" | "initrd" | "uki" => typed::complete(before, Path::new(if t.root.is_some() { MNT } else { "/" })),
        "root" => {
            starts(disks().into_iter().flat_map(|d| [vec![d.0.display().to_string()], d.2].concat()).collect(), last)
        }
        "help" => starts(commands().collect(), last),
        "set" => starts(crate::options().iter().map(|o| format!("{o}=")).collect(), last),
        "unset" => {
            starts(config::words().iter().map(|w| w.split('=').next().unwrap_or_default().to_string()).collect(), last)
        }
        "search" | "insmod" => vec![],
        _ => typed::files(Path::new("/"), &std::env::current_dir().unwrap_or_default(), last),
    }
}

/// What `cmd` writes, and how it ended if not well; stopped after [`SH_LIMIT`].
fn command(cmd: &str) -> String {
    let child = Command::new("sh")
        .args(["-c", &format!("exec 2>&1\n{cmd}")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn();
    let mut c = match child {
        Ok(c) => c,
        Err(e) => return format!("sh: {e}"),
    };
    let (tx, rx) = channel();
    let mut so = c.stdout.take().unwrap();
    thread::spawn(move || {
        let mut b = [0; 4096];
        while let Ok(n @ 1..) = so.read(&mut b) {
            if tx.send(b[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let (end, mut out, mut ended, mut how) = (Instant::now() + SH_LIMIT, vec![], None, String::new());
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(b) => out.extend(b),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if ended.is_none() {
            if let Ok(Some(s)) = c.try_wait() {
                ended = Some(Instant::now());
                how = s.code().filter(|&c| c != 0).map(|c| format!("(exit status {c})")).unwrap_or_default();
            } else if Instant::now() > end {
                unsafe { libc::kill(-(c.id() as i32), libc::SIGKILL) };
                let _ = c.wait();
                (ended, how) = (Some(Instant::now()), format!("(stopped after {} s)", SH_LIMIT.as_secs()));
            }
        }
        // What it left running may hold the output open.
        if ended.is_some_and(|t| t.elapsed() > Duration::from_secs(1)) {
            break;
        }
    }
    let out = String::from_utf8_lossy(&out[out.len().saturating_sub(SH_OUTPUT)..]).into_owned();
    [out.trim_end(), &how].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCKED: Policy = Policy::new(true, true);
    const FREE: Policy = Policy::new(false, true);

    fn said(d: Done) -> String {
        match d {
            Done::Said(s) => s,
            _ => panic!("not psboot's, or it did something"),
        }
    }

    #[test]
    fn secure_boot_refuses() {
        let mut t = Typed::default();
        let shell = ["sh", "sh -c id", "cat /proc/cmdline", "ls /"];
        for cmd in ["linux /proc/self/exe quiet", "initrd /proc/self/exe", "uki /proc/self/exe", "boot", "insmod loop"]
            .into_iter()
            .chain(shell)
        {
            assert!(said(exec(&mut t, cmd, &LOCKED)).starts_with("Secure Boot: "), "{cmd}");
        }
        // Nothing of it was taken.
        assert_eq!(said(exec(&mut t, "boot", &FREE)), "no linux yet");
        assert_eq!(set("quiet menu=3", false), "quiet: Secure Boot: no kernel arguments");
        assert!(!set("menu=3", false).contains("Secure Boot"));
        // The rest is as without it.
        assert!(matches!(exec(&mut t, "exit", &LOCKED), Done::Exit));
        assert!(matches!(exec(&mut t, "halt", &LOCKED), Done::Power(Power::Off)));
        assert!(said(exec(&mut t, "help insmod", &LOCKED)).starts_with("insmod <module>"));
    }

    #[test]
    fn whose_command() {
        let mut t = Typed::default();
        for sh in ["ls /mnt/boot", "ls -l", "cat /proc/cmdline", "echo 1 > /proc/sysrq-trigger", "reboot -f", "uname"] {
            assert!(matches!(exec(&mut t, sh, &FREE), Done::Sh), "{sh}");
        }
        assert!(matches!(exec(&mut t, "normal", &FREE), Done::Exit));
        assert!(matches!(exec(&mut t, "sh", &FREE), Done::Shell));
        assert!(matches!(exec(&mut t, "reboot", &FREE), Done::Power(Power::Restart)));
        assert_eq!(said(exec(&mut t, "linux", &FREE)), "linux <file> [<argument>...]");
        assert_eq!(said(exec(&mut t, "search --label", &FREE)), "search [--file|--label|--fs-uuid] <name>");
        assert_eq!(said(exec(&mut t, "help uname", &FREE)), "uname is not psboot's: sh runs it");
        let all = help("");
        assert!(COMMANDS.iter().all(|c| all.contains(&format!("\n{}", c.0))) && all.contains("cat and echo"));
    }

    #[test]
    fn completes() {
        let t = Typed::default();
        assert!(complete(&t, "he").contains(&"help".to_string()));
        assert_eq!(complete(&t, "help li"), ["linux"]);
        assert_eq!(complete(&t, "help s"), ["save", "search", "set", "sh"]);
        assert_eq!(complete(&t, "set me"), ["menu="]);
        assert_eq!(complete(&t, "search --file /pro"), Vec::<String>::new());
        assert_eq!(complete(&t, "cat /proc/cmdl"), ["/proc/cmdline"]);
        assert_eq!(complete(&t, "linux /proc/cmdl"), ["/proc/cmdline"]);
        assert_eq!(complete(&t, "linux /proc/cmdline /pro"), Vec::<String>::new());
    }

    #[test]
    fn its_own_options_get_their_prefix() {
        assert_eq!(word_of("count=always"), "psboot.count=always");
        assert_eq!(word_of("shell"), "psboot.shell");
        assert_eq!(word_of("quiet"), "quiet");
        assert_eq!(set("psboot.quiet=1", true), "psboot.quiet: only on the kernel command line");
        assert_eq!(set("psboot.dir=LABEL=x", true), "psboot.dir: only on the kernel command line");
    }

    /// The README's table has every option and no other; psboot.uefi.entry= is uboot-shim's.
    #[cfg(all(feature = "net", feature = "handoff", feature = "uefi"))]
    #[test]
    fn the_readme_lists_the_options() {
        let row = |l: &'static str| l.strip_prefix("| `psboot.")?.split(['=', '`']).next();
        let mut listed: Vec<&str> = include_str!("../../../README.md").lines().filter_map(row).collect();
        let mut all = [crate::options_of(&crate::builtin()), crate::KERNEL_ONLY.to_vec(), vec!["uefi.entry"]].concat();
        listed.sort();
        all.sort();
        assert_eq!(listed, all);
    }
}
