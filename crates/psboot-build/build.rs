//! sets/, the sets that come with psboot-build, as a table of their files' paths and bytes.
use std::path::Path;
use std::{env, fs};

fn walk(dir: &Path, rel: &str, rows: &mut String) {
    let mut names: Vec<String> =
        fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    for n in names {
        let (p, rel) = (dir.join(&n), format!("{rel}{n}"));
        if p.is_dir() {
            walk(&p, &format!("{rel}/"), rows);
        } else {
            rows.push_str(&format!("({rel:?}, include_bytes!({p:?}) as &[u8]),\n"));
        }
    }
}

fn main() {
    let mut rows = String::new();
    walk(&Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("sets"), "", &mut rows);
    fs::write(Path::new(&env::var("OUT_DIR").unwrap()).join("sets.rs"), format!("&[\n{rows}]")).unwrap();
    println!("cargo:rerun-if-changed=sets");
}
