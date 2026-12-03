//! The menu's command line (C): psboot's commands ([`HELP`]), else sh's.
use crate::{Boot, Picked, Place, Plugin, disk, fail, launch, log, mount, title, ui};
use psboot_core::{MNT, config, cpio, kexec};
use std::fs;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, Instant};

const NOTE: &str = "help lists psboot's commands; others run by sh. Esc goes back";

const HELP: &str = "psboot's commands are these; any other line runs by sh, with no input, for 30 s at most, and \
its output is shown.

root <disk>: mounts a disk read-only on /mnt: LABEL=, UUID=, PARTUUID= or /dev/...
linux <kernel> [arguments]: the kernel to boot, on the root (without one, in psboot's initramfs), and its \
arguments, as they are.
initrd <file>: its initramfs.
boot: boots them (not under Secure Boot).

set: shows psboot/config, words read after the kernel command line on every start.
set <word>...: puts words in it for this boot: psboot's options (menu=, entry=, theme=, ui=, uefi=...; \
psboot. is added) or kernel arguments for every entry (not under Secure Boot). A word replaces the one \
with the same key.
unset <key>...: takes words out of it for this boot.
save: writes it to psboot/config on the disk it came from.

cd <dir>: the directory sh's commands run in.
sh: leaves for a shell on the console; its exit comes back to the menu.
help: this.
exit, or Esc: back to the menu.";

/// psboot's options, which `set` gives `psboot.`.
const OPTIONS: &[&str] = &["root", "entry", "menu", "wait", "shell", "url", "uefi", "handoff", "theme", "ui"];

/// What `root`, `linux` and `initrd` set.
#[derive(Default)]
struct Typed {
    root: Option<PathBuf>,
    linux: Option<(PathBuf, Vec<String>)>,
    initrd: Option<PathBuf>,
}

impl Typed {
    /// A file on the root, or in psboot's own initramfs without one.
    fn file(&self, f: &str) -> Result<PathBuf, String> {
        let at = match self.root {
            Some(_) => Path::new(MNT).join(f.trim_start_matches('/')),
            None => PathBuf::from(f),
        };
        if at.is_file() { Ok(at) } else { Err(format!("{f}: no such file")) }
    }

    fn root(&mut self, spec: &str) -> Result<String, String> {
        if spec.is_empty() {
            return Ok(self.root.as_ref().map_or("no root".into(), |d| d.display().to_string()));
        }
        let dev = disk::node(spec).or_else(|| Some(PathBuf::from(spec)).filter(|p| p.exists()));
        let dev = dev.ok_or_else(|| format!("{spec}: not found"))?;
        if self.root.take().is_some() {
            disk::umount(c"/mnt");
        }
        mount(&dev).map_err(|e| format!("cannot mount {}: {e}", dev.display()))?;
        self.root = Some(dev.clone());
        Ok(format!("{} on {MNT}, read-only", dev.display()))
    }

    fn boot(&self) -> String {
        if kexec::locked_down() {
            return "Secure Boot: only the menu's entries boot".into();
        }
        let Some((kernel, options)) = self.linux.clone() else { return "no linux yet".into() };
        let initrd = match &self.initrd {
            Some(i) => i.clone(),
            // kexec takes an empty cpio for none.
            None => {
                let none = PathBuf::from("/tmp/psboot-no-initrd");
                if let Err(e) = fs::write(&none, cpio::EMPTY) {
                    return format!("{}: {e}", none.display());
                }
                none
            }
        };
        let dev = self.root.clone().unwrap_or_default();
        let spec = dev.display().to_string();
        let title = format!("{} (typed)", kernel.display());
        let file = kernel.clone();
        launch(Boot { dev, spec, id: String::new(), title, kernel, initrd, options, extra: vec![], file })
    }
}

pub struct Commands;

impl Plugin for Commands {
    fn name(&self) -> &'static str {
        "commands"
    }

    fn items(&self, place: Place) -> Vec<ui::Item> {
        if place != Place::Advanced {
            return vec![];
        }
        let look = ui::Look::system("terminal", "Command line", 0x6b7280);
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
}

/// Commands typed until Esc or `exit`.
fn run() {
    let title = title();
    let mut t = Typed::default();
    loop {
        log!("Command?");
        let Some(cmd) = ui::ask_text(title, "Command", NOTE) else { break };
        let cmd = cmd.trim();
        let (word, rest) = cmd.split_once(' ').map_or((cmd, ""), |(w, r)| (w, r.trim()));
        let out = match word {
            "" => continue,
            "exit" => break,
            "sh" if rest.is_empty() => fail("shell from the boot menu"),
            "root" => t.root(rest).unwrap_or_else(|e| e),
            "linux" => {
                let mut args = rest.split_whitespace().map(String::from);
                match args.next().map(|k| t.file(&k)) {
                    Some(Ok(k)) => {
                        t.linux = Some((k, args.collect()));
                        String::new()
                    }
                    Some(Err(e)) => e,
                    None => "linux <kernel> [arguments]".into(),
                }
            }
            "initrd" => match t.file(rest) {
                Ok(i) => {
                    t.initrd = Some(i);
                    String::new()
                }
                Err(_) if rest.is_empty() => "initrd <file>".into(),
                Err(e) => e,
            },
            "boot" => t.boot(),
            "set" => set(rest),
            "unset" => {
                let gone: Vec<&str> =
                    rest.split_whitespace().filter(|k| config::unset(&word_of(k)) || config::unset(k)).collect();
                format!("{} taken out", if gone.is_empty() { "nothing".into() } else { gone.join(" ") })
            }
            "save" => match config::save() {
                Ok(d) => format!("psboot/config on {}: {}", d.display(), config::words().join(" ")),
                Err(e) => format!("cannot save psboot/config: {e}"),
            },
            "help" => HELP.into(),
            "cd" => std::env::set_current_dir(if rest.is_empty() { "/" } else { rest })
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default(),
            _ => {
                let _b = ui::busy(title, &format!("$ {cmd}"), "");
                command(cmd)
            }
        };
        log!("$ {cmd}");
        // Quiet when it worked, as in GRUB.
        if !out.is_empty() {
            ui::show(title, &format!("$ {cmd}"), &out);
        }
    }
    if t.root.is_some() {
        disk::umount(c"/mnt");
    }
}

/// `w` with `psboot.` when it is one of psboot's options.
fn word_of(w: &str) -> String {
    let k = w.split_once('=').map_or(w, |(k, _)| k);
    if OPTIONS.contains(&k) { format!("psboot.{w}") } else { w.into() }
}

fn set(words: &str) -> String {
    for w in words.split_whitespace().map(word_of) {
        if kexec::locked_down() && !w.starts_with("psboot.") {
            return format!("{w}: Secure Boot: no kernel arguments");
        }
        if let Err(e) = config::set(&w) {
            return e;
        }
    }
    let now = config::words();
    if now.is_empty() { "psboot/config is empty".into() } else { now.join("\n") }
}

/// What `cmd` writes, and how it ended if not well; stopped after 30 s.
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
    let (end, mut out, mut ended, mut how) = (Instant::now() + Duration::from_secs(30), vec![], None, String::new());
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
                (ended, how) = (Some(Instant::now()), "(stopped after 30 s)".into());
            }
        }
        // What it left running may hold the output open.
        if ended.is_some_and(|t| t.elapsed() > Duration::from_secs(1)) {
            break;
        }
    }
    let out = String::from_utf8_lossy(&out[out.len().saturating_sub(256 << 10)..]).into_owned();
    let out = [out.trim_end(), &how].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
    if out.is_empty() { "(no output)".into() } else { out }
}
