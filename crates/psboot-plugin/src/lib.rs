//! psboot's plugins: programs in addons (`etc/psboot/plugins/<name>` holds the command that starts one) that
//! talk to psboot in lines of JSON on their stdin and stdout. psboot draws everything; a plugin offers items
//! and, once one is picked, asks psboot to show lists and prompts, until it is done or asks for a boot.
use psboot_core::json::{Json, quote};
use std::io::{self, BufRead, Write};

/// Where plugins are named, under the initramfs' root.
pub const DIR: &str = "etc/psboot/plugins";

/// Something to pick: in a plugin's [`Item`]s, or in a list it shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    pub id: String,
    /// "advanced" (in the Advanced menu), "entries" (after the boot entries) or "corner" (a small icon).
    pub place: String,
    pub title: String,
    /// The line under the title.
    pub sub: String,
    /// A theme's icon id ("folder", "disk", "wifi"...).
    pub icon: String,
    /// Grey.
    pub off: bool,
}

/// What psboot says.
#[derive(Debug, PartialEq)]
pub enum ToPlugin {
    Hello {
        arch: String,
        locked: bool,
    },
    /// The item with this id was picked.
    Pick(String),
    /// Item n of the list shown.
    Chose(usize),
    Typed(String),
    /// Esc on a list or prompt.
    Back,
    /// A message was read, a boot was refused.
    Ok,
    Error(String),
    Stop,
}

/// What a plugin says.
#[derive(Debug, PartialEq)]
pub enum FromPlugin {
    /// Its item, new or changed (by id).
    Item(Item),
    /// Done with the pick: back to the menu.
    Done,
    /// A list to pick one of; answered by Chose or Back.
    Choose {
        head: String,
        items: Vec<Item>,
        default: usize,
    },
    /// Text to type, starting as `text`; `secret` shows dots. Answered by Typed or Back.
    Ask {
        label: String,
        note: String,
        text: String,
        secret: bool,
    },
    /// Shown until the next message.
    Busy {
        text: String,
        note: String,
    },
    /// Shown until a key; answered by Ok.
    Tell {
        label: String,
        note: String,
    },
    /// Text to read; answered by Ok.
    Show {
        head: String,
        text: String,
    },
    /// Boot this; answered by Error when it cannot.
    Boot {
        title: String,
        kernel: String,
        initrd: String,
        cmdline: String,
        root: String,
    },
    Log(String),
}

fn fields(pairs: &[(&str, String)]) -> String {
    let v: Vec<String> = pairs.iter().map(|(k, v)| format!("{}:{v}", quote(k))).collect();
    format!("{{{}}}", v.join(","))
}

fn q(s: &str) -> String {
    quote(s)
}

impl Item {
    fn json(&self) -> String {
        let mut f = vec![("id", q(&self.id)), ("title", q(&self.title))];
        for (k, v) in [("place", &self.place), ("sub", &self.sub), ("icon", &self.icon)] {
            if !v.is_empty() {
                f.push((k, q(v)));
            }
        }
        if self.off {
            f.push(("off", "true".into()));
        }
        fields(&f)
    }

    fn from(j: &Json) -> Item {
        let s = |k| j.str(k).unwrap_or_default().to_string();
        Item {
            id: s("id"),
            place: s("place"),
            title: s("title"),
            sub: s("sub"),
            icon: s("icon"),
            off: j.get("off") == Some(&Json::Bool(true)),
        }
    }
}

fn str_of(j: &Json, k: &str) -> String {
    j.str(k).unwrap_or_default().to_string()
}

impl ToPlugin {
    pub fn line(&self) -> String {
        match self {
            ToPlugin::Hello { arch, locked } => {
                fields(&[("hello", "1".into()), ("arch", q(arch)), ("locked", locked.to_string())])
            }
            ToPlugin::Pick(id) => fields(&[("pick", q(id))]),
            ToPlugin::Chose(n) => fields(&[("chose", n.to_string())]),
            ToPlugin::Typed(t) => fields(&[("typed", q(t))]),
            ToPlugin::Back => fields(&[("back", "true".into())]),
            ToPlugin::Ok => fields(&[("ok", "true".into())]),
            ToPlugin::Error(e) => fields(&[("error", q(e))]),
            ToPlugin::Stop => fields(&[("stop", "true".into())]),
        }
    }

    pub fn parse(line: &str) -> Option<ToPlugin> {
        let j = Json::parse(line)?;
        Some(if j.get("hello").is_some() {
            ToPlugin::Hello { arch: str_of(&j, "arch"), locked: j.get("locked") == Some(&Json::Bool(true)) }
        } else if let Some(id) = j.str("pick") {
            ToPlugin::Pick(id.into())
        } else if let Some(n) = j.num("chose") {
            ToPlugin::Chose(n as usize)
        } else if let Some(t) = j.str("typed") {
            ToPlugin::Typed(t.into())
        } else if let Some(e) = j.str("error") {
            ToPlugin::Error(e.into())
        } else if j.get("back").is_some() {
            ToPlugin::Back
        } else if j.get("ok").is_some() {
            ToPlugin::Ok
        } else if j.get("stop").is_some() {
            ToPlugin::Stop
        } else {
            return None;
        })
    }
}

impl FromPlugin {
    pub fn line(&self) -> String {
        match self {
            FromPlugin::Item(i) => fields(&[("item", i.json())]),
            FromPlugin::Done => fields(&[("done", "true".into())]),
            FromPlugin::Choose { head, items, default } => {
                let list: Vec<String> = items.iter().map(Item::json).collect();
                let c = fields(&[
                    ("head", q(head)),
                    ("items", format!("[{}]", list.join(","))),
                    ("default", default.to_string()),
                ]);
                fields(&[("choose", c)])
            }
            FromPlugin::Ask { label, note, text, secret } => {
                let a = fields(&[
                    ("label", q(label)),
                    ("note", q(note)),
                    ("text", q(text)),
                    ("secret", secret.to_string()),
                ]);
                fields(&[("ask", a)])
            }
            FromPlugin::Busy { text, note } => fields(&[("busy", fields(&[("text", q(text)), ("note", q(note))]))]),
            FromPlugin::Tell { label, note } => fields(&[("tell", fields(&[("label", q(label)), ("note", q(note))]))]),
            FromPlugin::Show { head, text } => fields(&[("show", fields(&[("head", q(head)), ("text", q(text))]))]),
            FromPlugin::Boot { title, kernel, initrd, cmdline, root } => {
                let b = fields(&[
                    ("title", q(title)),
                    ("kernel", q(kernel)),
                    ("initrd", q(initrd)),
                    ("cmdline", q(cmdline)),
                    ("root", q(root)),
                ]);
                fields(&[("boot", b)])
            }
            FromPlugin::Log(t) => fields(&[("log", q(t))]),
        }
    }

    pub fn parse(line: &str) -> Option<FromPlugin> {
        let j = Json::parse(line)?;
        let Json::Obj(m) = &j else { return None };
        let (k, v) = m.iter().next()?;
        let s = |k| str_of(v, k);
        Some(match k.as_str() {
            "item" => FromPlugin::Item(Item::from(v)),
            "done" => FromPlugin::Done,
            "choose" => FromPlugin::Choose {
                head: s("head"),
                items: v.list("items").iter().map(Item::from).collect(),
                default: v.num("default").unwrap_or(0.0) as usize,
            },
            "ask" => FromPlugin::Ask {
                label: s("label"),
                note: s("note"),
                text: s("text"),
                secret: v.get("secret") == Some(&Json::Bool(true)),
            },
            "busy" => FromPlugin::Busy { text: s("text"), note: s("note") },
            "tell" => FromPlugin::Tell { label: s("label"), note: s("note") },
            "show" => FromPlugin::Show { head: s("head"), text: s("text") },
            "boot" => FromPlugin::Boot {
                title: s("title"),
                kernel: s("kernel"),
                initrd: s("initrd"),
                cmdline: s("cmdline"),
                root: s("root"),
            },
            "log" => FromPlugin::Log(match v {
                Json::Str(t) => t.clone(),
                _ => String::new(),
            }),
            _ => return None,
        })
    }
}

/// A plugin's end of the conversation: what psboot says on stdin, what it says back on stdout.
pub struct Host {
    input: io::Lines<io::StdinLock<'static>>,
    pub arch: String,
    pub locked: bool,
}

impl Host {
    /// Waits for psboot's hello.
    pub fn new() -> Host {
        let mut h = Host { input: io::stdin().lock().lines(), arch: String::new(), locked: false };
        while let Some(m) = h.said() {
            if let ToPlugin::Hello { arch, locked } = m {
                (h.arch, h.locked) = (arch, locked);
                break;
            }
        }
        h
    }

    pub fn send(&self, m: &FromPlugin) {
        let mut o = io::stdout().lock();
        let _ = writeln!(o, "{}", m.line());
        let _ = o.flush();
    }

    /// The next message; None when psboot is gone or says stop.
    pub fn said(&mut self) -> Option<ToPlugin> {
        loop {
            let line = self.input.next()?.ok()?;
            match ToPlugin::parse(&line) {
                Some(ToPlugin::Stop) => return None,
                Some(m) => return Some(m),
                None => continue,
            }
        }
    }

    fn answer(&mut self, m: FromPlugin) -> Option<ToPlugin> {
        self.send(&m);
        self.said()
    }

    /// The item picked, None for Esc.
    pub fn choose(&mut self, head: &str, items: Vec<Item>, default: usize) -> Option<usize> {
        match self.answer(FromPlugin::Choose { head: head.into(), items, default })? {
            ToPlugin::Chose(n) => Some(n),
            _ => None,
        }
    }

    /// The text typed, None for Esc.
    pub fn ask(&mut self, label: &str, note: &str, text: &str) -> Option<String> {
        let ask = FromPlugin::Ask { label: label.into(), note: note.into(), text: text.into(), secret: false };
        match self.answer(ask)? {
            ToPlugin::Typed(t) => Some(t),
            _ => None,
        }
    }

    pub fn tell(&mut self, label: &str, note: &str) {
        self.answer(FromPlugin::Tell { label: label.into(), note: note.into() });
    }

    pub fn busy(&self, text: &str) {
        self.send(&FromPlugin::Busy { text: text.into(), note: String::new() });
    }

    pub fn log(&self, text: &str) {
        self.send(&FromPlugin::Log(text.into()));
    }

    /// Asks psboot to boot; returns why it did not.
    pub fn boot(&mut self, title: &str, kernel: &str, initrd: &str, cmdline: &str, root: &str) -> String {
        let b = FromPlugin::Boot {
            title: title.into(),
            kernel: kernel.into(),
            initrd: initrd.into(),
            cmdline: cmdline.into(),
            root: root.into(),
        };
        match self.answer(b) {
            Some(ToPlugin::Error(e)) => e,
            _ => "psboot did not boot it".into(),
        }
    }
}

impl Default for Host {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let item =
            Item { id: "a".into(), place: "advanced".into(), title: "Browse \"files\"".into(), ..Default::default() };
        let from = [
            FromPlugin::Item(item.clone()),
            FromPlugin::Done,
            FromPlugin::Choose { head: "kroot: /".into(), items: vec![item.clone(), Item::default()], default: 1 },
            FromPlugin::Ask { label: "Arguments".into(), note: String::new(), text: "quiet".into(), secret: true },
            FromPlugin::Busy { text: "x".into(), note: "y".into() },
            FromPlugin::Tell { label: "x".into(), note: String::new() },
            FromPlugin::Show { head: "h".into(), text: "a\nb".into() },
            FromPlugin::Boot {
                title: "t".into(),
                kernel: "/k".into(),
                initrd: String::new(),
                cmdline: "c=1".into(),
                root: "/dev/vda".into(),
            },
            FromPlugin::Log("hi".into()),
        ];
        for m in from {
            assert_eq!(FromPlugin::parse(&m.line()), Some(m));
        }
        let to = [
            ToPlugin::Hello { arch: "x86_64".into(), locked: true },
            ToPlugin::Pick("browse".into()),
            ToPlugin::Chose(3),
            ToPlugin::Typed("a b".into()),
            ToPlugin::Back,
            ToPlugin::Ok,
            ToPlugin::Error("no".into()),
            ToPlugin::Stop,
        ];
        for m in to {
            assert_eq!(ToPlugin::parse(&m.line()), Some(m));
        }
        assert_eq!(FromPlugin::parse("{\"what\":1}"), None);
    }
}
