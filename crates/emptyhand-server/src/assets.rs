//! The page's files: from `EMPTYHAND_WEB_DIR` when set (working on the interface), else the build embedded at compile
//! time (build.rs). `/` is `index.html`.

use std::borrow::Cow;

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/assets.rs"));
}

const MISSING: &str = "<!doctype html>\n<html lang=\"en\">\n<head><meta charset=\"utf-8\"><title>Emptyhand</title></head>\n<body \
style=\"font:15px system-ui;margin:3em\"><h1>Emptyhand</h1><p>This build has no web interface. Build it with \
<code>dx build --release --platform web</code> in <code>crates/emptyhand-web</code> and rebuild Emptyhand, or set \
<code>EMPTYHAND_WEB_DIR</code> to the built folder.</p></body>\n</html>\n";

pub fn kind(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "wasm" => "application/wasm",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "json" => "application/json",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

/// The file served at `path`, and its type.
pub fn get(path: &str) -> Option<(Cow<'static, [u8]>, &'static str)> {
    let path = if path == "/" { "/index.html" } else { path };
    if path.contains("..") || path.contains('\\') {
        return None;
    }
    if let Some(dir) = std::env::var_os("EMPTYHAND_WEB_DIR") {
        let file = std::path::Path::new(&dir).join(path.trim_start_matches('/'));
        if let Ok(b) = std::fs::read(&file) {
            return Some((Cow::Owned(b), kind(path)));
        }
    }
    if let Some((_, data)) = embedded::FILES.iter().find(|(p, _)| *p == path) {
        return Some((Cow::Borrowed(*data), kind(path)));
    }
    (path == "/index.html").then(|| (Cow::Borrowed(MISSING.as_bytes()), kind(path)))
}

/// Whether this build carries the interface.
pub fn built() -> bool {
    std::env::var_os("EMPTYHAND_WEB_DIR").is_some() || !embedded::FILES.is_empty()
}
