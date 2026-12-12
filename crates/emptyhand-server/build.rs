//! The page: the Dioxus app built into `crates/emptyhand-web/dist` (or `EMPTYHAND_WEB_DIST`, or the `web/` copy a
//! published crate carries), embedded when there is one. Without it the server still runs, and its page says how to
//! build the interface.

use std::path::{Path, PathBuf};

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            walk(root, &p, out);
        } else if let Ok(rel) = p.strip_prefix(root) {
            out.push((format!("/{}", rel.to_string_lossy().replace('\\', "/")), p.canonicalize().unwrap_or(p)));
        }
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=EMPTYHAND_WEB_DIST");
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    // EMPTYHAND_WEB_DIST; else the copy a published crate carries (web/, put there by tools/publish.sh); else the
    // page built in this checkout
    let packaged = manifest.join("web");
    let dist = std::env::var_os("EMPTYHAND_WEB_DIST").map(PathBuf::from).unwrap_or_else(|| {
        if packaged.join("index.html").is_file() { packaged } else { manifest.join("../emptyhand-web/dist") }
    });
    println!("cargo:rerun-if-changed={}", dist.display());
    let mut files = Vec::new();
    if dist.is_dir() {
        walk(&dist, &dist, &mut files);
    }
    let mut code = String::from("pub static FILES: &[(&str, &[u8])] = &[\n");
    for (served, path) in &files {
        println!("cargo:rerun-if-changed={}", path.display());
        code.push_str(&format!("    ({served:?}, include_bytes!({:?})),\n", path.to_string_lossy()));
    }
    code.push_str("];\n");
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("out dir")).join("assets.rs");
    std::fs::write(out, code).expect("write assets.rs");
}
