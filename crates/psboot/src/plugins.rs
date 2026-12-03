//! Plugins ([`psboot_plugin`]): started as the menu comes up, their items in the Advanced menu; psboot shows
//! what they ask for once one is picked, and boots what they hand it.
use crate::{Boot, Opts, Platform, launch, log, ui};
use psboot_core::{cpio, kexec, uki};
use psboot_plugin::{DIR, FromPlugin, Item, ToPlugin};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, Instant};

const COLOR: u32 = 0x2463b5;

struct Plugin {
    name: String,
    child: Child,
    to: ChildStdin,
    /// Taken while psboot talks with it.
    from: Option<Receiver<FromPlugin>>,
    items: Vec<Item>,
}

static PLUGINS: Mutex<Vec<Plugin>> = Mutex::new(vec![]);

/// Starts the plugins named in DIR that are not running yet.
pub fn start() {
    let mut names: Vec<PathBuf> =
        fs::read_dir(Path::new("/").join(DIR)).into_iter().flatten().flatten().map(|e| e.path()).collect();
    names.sort();
    let mut list = PLUGINS.lock().unwrap();
    for f in names {
        let name = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if list.iter().any(|p| p.name == name) {
            continue;
        }
        let cmd = fs::read_to_string(&f).unwrap_or_default();
        let words: Vec<&str> = cmd.split_whitespace().collect();
        let Some((exe, args)) = words.split_first() else { continue };
        let child =
            Command::new(exe).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                log!("plugin {name}: {exe}: {e}");
                continue;
            }
        };
        let (tx, rx) = channel();
        let out = child.stdout.take().unwrap();
        let who = name.clone();
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                match FromPlugin::parse(&line) {
                    Some(m) => {
                        if tx.send(m).is_err() {
                            break;
                        }
                    }
                    None => log!("plugin {who}: {line}"),
                }
            }
        });
        let mut to = child.stdin.take().unwrap();
        let hello = ToPlugin::Hello { arch: std::env::consts::ARCH.into(), locked: kexec::locked_down() };
        let _ = writeln!(to, "{}", hello.line());
        log!("plugin {name}");
        list.push(Plugin { name, child, to, from: Some(rx), items: vec![] });
    }
}

/// What a plugin says outside a pick.
fn note(p: &mut Plugin, m: FromPlugin) {
    match m {
        FromPlugin::Item(i) => match p.items.iter_mut().find(|x| x.id == i.id) {
            Some(x) => *x = i,
            None => p.items.push(i),
        },
        FromPlugin::Log(t) => log!("{}: {t}", p.name),
        _ => {}
    }
}

/// The plugins' items for `place`, by plugin.
pub fn items(place: &str) -> Vec<(usize, Item)> {
    let mut list = PLUGINS.lock().unwrap();
    let mut out = vec![];
    for (k, p) in list.iter_mut().enumerate() {
        // Its first items may be on their way.
        let end = Instant::now() + Duration::from_millis(200);
        while let Some(rx) = &p.from {
            let wait = if p.items.is_empty() { end.saturating_duration_since(Instant::now()) } else { Duration::ZERO };
            match rx.recv_timeout(wait) {
                Ok(m) => note(p, m),
                Err(_) => break,
            }
        }
        out.extend(p.items.iter().filter(|i| i.place == place).map(|i| (k, i.clone())));
    }
    out
}

pub fn ui_item(i: &Item) -> ui::Item {
    let icon = if i.icon.is_empty() { "file" } else { &i.icon };
    ui::Item {
        title: i.title.clone(),
        root: i.sub.clone(),
        look: ui::Look::system(icon, &i.title, COLOR),
        off: i.off,
        ..Default::default()
    }
}

fn send(k: usize, m: &ToPlugin) {
    if let Some(p) = PLUGINS.lock().unwrap().get_mut(k) {
        let _ = writeln!(p.to, "{}", m.line());
    }
}

/// Item `id` of plugin `k` was picked: shows what it asks for until it is done, boots what it hands over.
pub fn pick(p: &'static dyn Platform, o: &Opts, k: usize, id: &str) {
    let Some(rx) = PLUGINS.lock().unwrap().get_mut(k).and_then(|p| p.from.take()) else { return };
    send(k, &ToPlugin::Pick(id.into()));
    let title = p.title();
    let mut busy = None;
    loop {
        let m = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(m) => m,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                log!("the plugin ended");
                break;
            }
        };
        if !matches!(m, FromPlugin::Item(_) | FromPlugin::Log(_)) {
            busy = None;
        }
        let answer = match m {
            FromPlugin::Done => break,
            FromPlugin::Item(_) | FromPlugin::Log(_) => {
                if let Some(pl) = PLUGINS.lock().unwrap().get_mut(k) {
                    note(pl, m);
                }
                continue;
            }
            FromPlugin::Choose { head, items, default } => {
                log!("{head}");
                let shown: Vec<ui::Item> = items.iter().map(ui_item).collect();
                if shown.is_empty() {
                    ToPlugin::Back
                } else {
                    let d = default.min(shown.len() - 1);
                    match ui::choose(&head, &shown, &Vec::new, d, None, &Vec::new, true) {
                        ui::Choice::Boot(i) => ToPlugin::Chose(i),
                        _ => ToPlugin::Back,
                    }
                }
            }
            FromPlugin::Ask { label, note, text, secret } => {
                log!("{label}?");
                let typed = match (secret, text.is_empty()) {
                    (true, _) => ui::ask(title, &label, &note),
                    (false, true) => ui::ask_text(title, &label, &note),
                    (false, false) => ui::edit(title, &label, &note, &text),
                };
                typed.map_or(ToPlugin::Back, ToPlugin::Typed)
            }
            FromPlugin::Busy { text, note } => {
                busy = Some(ui::busy(title, &text, &note));
                continue;
            }
            FromPlugin::Tell { label, note } => {
                ui::tell(title, &label, &note);
                ToPlugin::Ok
            }
            FromPlugin::Show { head, text } => {
                ui::show(title, &head, &text);
                ToPlugin::Ok
            }
            FromPlugin::Boot { title: what, kernel, initrd, cmdline, root } => {
                ToPlugin::Error(boot(p, o, what, &kernel, &initrd, &cmdline, &root))
            }
        };
        send(k, &answer);
    }
    drop(busy);
    if let Some(pl) = PLUGINS.lock().unwrap().get_mut(k) {
        pl.from = Some(rx);
    }
}

/// Kexecs what a plugin handed over; returns why not.
fn boot(
    p: &'static dyn Platform,
    o: &Opts,
    title: String,
    kernel: &str,
    initrd: &str,
    cmdline: &str,
    root: &str,
) -> String {
    if kexec::locked_down() {
        return "Secure Boot: only the menu's entries boot".into();
    }
    let given = PathBuf::from(kernel);
    if !given.is_file() {
        return format!("{kernel}: no such file");
    }
    let files = if uki::info(&given).is_ok() {
        uki::split(&given, Path::new("/tmp/psboot-plugin")).map_err(|e| format!("{kernel}: {e}"))
    } else if initrd.is_empty() {
        // kexec takes an empty cpio for none.
        let none = PathBuf::from("/tmp/psboot-no-initrd");
        fs::write(&none, cpio::write([])).map(|_| (given.clone(), none)).map_err(|e| e.to_string())
    } else {
        Ok((given.clone(), PathBuf::from(initrd)))
    };
    let (kernel, initrd) = match files {
        Ok(f) => f,
        Err(e) => return e,
    };
    let options = cmdline.split_whitespace().map(String::from).collect();
    let b =
        Boot { dev: root.into(), spec: root.into(), id: String::new(), title, kernel, initrd, options, extra: vec![] };
    launch(p, o, b, &given)
}

/// Asks each to stop, then ends the ones still running after a second.
pub fn stop() {
    let Ok(mut list) = PLUGINS.lock() else { return };
    for p in list.iter_mut() {
        let _ = writeln!(p.to, "{}", ToPlugin::Stop.line());
    }
    let end = Instant::now() + Duration::from_secs(1);
    for p in list.iter_mut() {
        while Instant::now() < end && matches!(p.child.try_wait(), Ok(None)) {
            thread::sleep(Duration::from_millis(20));
        }
        let _ = p.child.kill();
        let _ = p.child.wait();
    }
    list.clear();
}
