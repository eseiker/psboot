//! A plugin with every hook of the ABI, each called through its line as psboot sends it: a hook added, removed or
//! changed fails here, not in a plugin built elsewhere.
use psboot_plugin::{Answer, Boot, GetError, Hook, Item, Picked, Place, Plugin, Root, Status};
use std::sync::Mutex;

struct Every(Mutex<Vec<&'static str>>);

impl Every {
    fn called(&self, hook: &'static str) {
        self.0.lock().unwrap().push(hook);
    }
}

fn root(name: &str) -> Root {
    Root { dev: format!("/run/{name}"), spec: name.into(), name: name.into(), icon: "disk".into() }
}

impl Plugin for Every {
    fn early(&self) {
        self.called("early");
    }

    fn scanning(&self, dev: &str, root: &str) {
        assert_eq!((dev, root), ("/dev/vda1", "/mnt"));
        self.called("scanning");
    }

    fn scanned(&self, roots: &[Root]) {
        assert_eq!(roots, [root("a")]);
        self.called("scanned");
    }

    fn roots(&self) -> Vec<Root> {
        self.called("roots");
        vec![root("own")]
    }

    fn arguments(&self, roots: &[Root]) -> Vec<String> {
        self.called("arguments");
        vec![format!("roots={}", roots.len())]
    }

    fn start(&self) {
        self.called("start");
    }

    fn items(&self, place: Place) -> Vec<Item> {
        self.called("items");
        vec![Item { id: place.name().into(), title: "Item".into(), ..Default::default() }]
    }

    fn picked(&self, _place: Place, id: &str) -> Picked {
        self.called("picked");
        if id == "rescan" { Picked::Rescan } else { Picked::Roots(vec![root(id)]) }
    }

    fn prepare(&self, b: &mut Boot) {
        self.called("prepare");
        b.extra.push("prepared".into());
    }

    fn stop(&self) {
        self.called("stop");
    }

    fn thread(&self, id: &str) {
        assert_eq!(id, "worker");
        self.called("thread");
    }

    fn get(&self, url: &str, _to: &str, max: u64, _headers: &[String]) -> Option<Result<u64, GetError>> {
        self.called("get");
        match url {
            "https://a/missing" => Some(Err(GetError::Status(Status { code: 404, authenticate: None }))),
            _ => Some(Ok(max)),
        }
    }

    fn address(&self, text: &str) -> Option<Picked> {
        self.called("address");
        Some(Picked::Roots(vec![root(text)]))
    }

    fn open(&self, _file: &str) -> Option<Picked> {
        self.called("open");
        Some(Picked::Rescan)
    }
}

/// The trait method a hook line calls; no wildcard, so a new hook is named here.
fn method(h: &Hook) -> &'static str {
    match h {
        Hook::Early => "early",
        Hook::Scanning { .. } => "scanning",
        Hook::Scanned(_) => "scanned",
        Hook::Roots => "roots",
        Hook::Arguments(_) => "arguments",
        Hook::Start => "start",
        Hook::Items(_) => "items",
        Hook::Picked(..) => "picked",
        Hook::Prepare(_) => "prepare",
        Hook::Stop => "stop",
        Hook::Thread(_) => "thread",
        Hook::Get { .. } => "get",
        Hook::Address(_) => "address",
        Hook::Open(_) => "open",
    }
}

/// The methods `trait_line` declares in `src`.
fn declared<'a>(src: &'a str, trait_line: &str) -> Vec<&'a str> {
    let body = src.split_once(trait_line).unwrap().1.split_once("\n}\n").unwrap().0;
    body.lines().filter_map(|l| l.strip_prefix("    fn ")?.split('(').next()).collect()
}

#[test]
fn every_hook_is_called_through_its_line() {
    let p = Every(Mutex::new(vec![]));
    let get = |url: &str| Hook::Get { url: url.into(), to: "/run/x".into(), max: 7, headers: vec![] };
    let boot = Boot { kernel: "/k".into(), ..Default::default() };
    let calls = [
        (Hook::Early, Answer::Done),
        (Hook::Scanning { dev: "/dev/vda1".into(), root: "/mnt".into() }, Answer::Done),
        (Hook::Scanned(vec![root("a")]), Answer::Done),
        (Hook::Roots, Answer::Roots(vec![root("own")])),
        (Hook::Arguments(vec![root("a"), root("b")]), Answer::Words(vec!["roots=2".into()])),
        (Hook::Start, Answer::Done),
        (
            Hook::Items(Place::Network),
            Answer::Items(vec![Item { id: "network".into(), title: "Item".into(), ..Default::default() }]),
        ),
        (Hook::Picked(Place::Advanced, "x".into()), Answer::Roots(vec![root("x")])),
        (Hook::Picked(Place::Advanced, "rescan".into()), Answer::Rescan),
        (Hook::Prepare(boot.clone()), Answer::Boot(Boot { extra: vec!["prepared".into()], ..boot })),
        (Hook::Stop, Answer::Done),
        (Hook::Thread("worker".into()), Answer::Done),
        (get("https://a/b"), Answer::Size(7)),
        (get("https://a/missing"), Answer::Status(Status { code: 404, authenticate: None })),
        (Hook::Address("image:1".into()), Answer::Roots(vec![root("image:1")])),
        (Hook::Open("/run/a.wim".into()), Answer::Rescan),
    ];
    let mut sent = vec![];
    for (hook, answer) in calls {
        sent.push(method(&hook));
        let line = hook.line();
        let back = Hook::parse(&line).unwrap().call(&p).line();
        assert_eq!(Answer::parse(&back), Some(answer), "{line}");
    }
    assert_eq!(*p.0.lock().unwrap(), sent);
    let mut all = declared(include_str!("../src/lib.rs"), "pub trait Plugin: Sync {");
    all.sort();
    sent.sort();
    sent.dedup();
    assert_eq!(sent, all, "each hook of the trait is called above");
}
