//! Emptyhand's desktop app: a window on the page the local server serves, as Freehand's Electron app is (desktop/
//! main.js, v0.1.5). It starts (or finds) the background server with `emptyhand web --background` in the folder used
//! last, loads its address, keeps the server answering while the window is open, and sends links that leave the page
//! to the system browser. Closing the window leaves the server, and any turn running in it, going.

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use wry::{NewWindowResponse, WebViewBuilder};

#[derive(Debug)]
enum Note {
    /// The server answers at a new address (it was started again): the page goes there.
    Address(String),
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn user_home() -> PathBuf {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

fn home() -> PathBuf {
    std::env::var_os("EMPTYHAND_HOME").map(PathBuf::from).unwrap_or_else(|| user_home().join(".emptyhand"))
}

/// The `emptyhand` this app runs: `EMPTYHAND_BIN`, the one beside this app, else the one on PATH.
fn binary() -> PathBuf {
    if let Some(b) = std::env::var_os("EMPTYHAND_BIN") {
        return PathBuf::from(b);
    }
    let name = if cfg!(windows) { "emptyhand.exe" } else { "emptyhand" };
    if let Ok(me) = std::env::current_exe()
        && let Some(dir) = me.parent()
        && dir.join(name).is_file() {
            return dir.join(name);
        }
    PathBuf::from(name)
}

/// The folder the server was started in last (what the page opens on), else the home folder.
fn last_folder() -> PathBuf {
    let state: Value = std::fs::read(home().join("desktop.json")).ok().and_then(|r| serde_json::from_slice(&r).ok()).unwrap_or_default();
    state.get("folder").and_then(Value::as_str).map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(user_home)
}

/// The page's address: the background server of this build, started when there is none. Only the first line of
/// `web --background` is read, then the command is waited for: the server it starts inherits the command's output
/// pipe on Windows, so reading to its end would wait for the server to stop.
fn start_server(bin: &Path) -> Result<String, String> {
    use std::io::BufRead;
    let errors = std::env::temp_dir().join(format!("emptyhand-desktop-{}.err", std::process::id()));
    let mut cmd = Command::new(bin);
    cmd.args(["web", "--background"]).current_dir(last_folder()).stdin(Stdio::null()).stdout(Stdio::piped());
    cmd.stderr(std::fs::File::create(&errors).map(Stdio::from).unwrap_or_else(|_| Stdio::null()));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // no console window for the command
    }
    let mut child = cmd.spawn().map_err(|e| format!("Could not start {}: {e}", bin.display()))?;
    let mut line = String::new();
    if let Some(out) = child.stdout.take() {
        let _ = std::io::BufReader::new(out).read_line(&mut line);
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let said = std::fs::read_to_string(&errors).unwrap_or_default();
    let _ = std::fs::remove_file(&errors);
    let server: Value = serde_json::from_str(line.trim()).map_err(|_| {
        if said.trim().is_empty() { format!("emptyhand web --background exited with {status}") } else { said.trim().to_string() }
    })?;
    let url = server.get("url").and_then(Value::as_str).unwrap_or("").to_string();
    if !url.starts_with("http://127.0.0.1:") || !url.contains("token=") {
        return Err("The command line returned an invalid local service address.".into());
    }
    Ok(url)
}

/// Whether the server at `url` answers its ping.
fn answers(url: &str) -> bool {
    let rest = url.trim_start_matches("http://");
    let host = rest.split('/').next().unwrap_or("");
    let token = url.split("token=").nth(1).unwrap_or("");
    let Ok(addr) = host.parse::<std::net::SocketAddr>() else { return false };
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(5)) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    use std::io::{Read, Write};
    let req = format!("GET /api/ping HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n");
    if s.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut reply = String::new();
    let _ = s.read_to_string(&mut reply);
    reply.starts_with("HTTP/1.1 200")
}

fn open_outside(url: &str) {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = Command::new("open");
        c.arg(url);
        c
    } else {
        let mut c = Command::new("xdg-open");
        c.arg(url);
        c
    };
    let _ = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

/// A page of the app's own (the server's origin), not a link out of it.
fn own(url: &str, origin: &str) -> bool {
    (!origin.is_empty() && url.starts_with(origin)) || url.starts_with("about:") || url.starts_with("data:") || url.starts_with("blob:")
}

fn origin_of(url: &str) -> String {
    url.split("/?").next().unwrap_or(url).trim_end_matches('/').to_string()
}

fn failure_page(message: &str) -> String {
    let safe = message.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    format!("<!doctype html><meta charset=utf-8><title>Emptyhand</title><body style=\"font:15px system-ui;margin:3em;color:#333\">\
             <h1 style=\"font-weight:500\">Emptyhand could not start its local service</h1><p>{safe}</p>\
             <p>Install the <code>emptyhand</code> command line beside this app or on your PATH, or set <code>EMPTYHAND_BIN</code>.</p></body>")
}

fn main() {
    let bin = binary();
    let first = start_server(&bin);
    let event_loop = EventLoopBuilder::<Note>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let window = WindowBuilder::new().with_title("Emptyhand").with_inner_size(LogicalSize::new(1280.0, 860.0))
        .with_min_inner_size(LogicalSize::new(420.0, 520.0)).build(&event_loop).expect("a window");
    let origin = Arc::new(Mutex::new(String::new()));
    let builder = match &first {
        Ok(url) => {
            *lock(&origin) = origin_of(url);
            WebViewBuilder::new().with_url(url.as_str())
        }
        Err(e) => WebViewBuilder::new().with_html(failure_page(e)),
    };
    let (nav_origin, new_origin) = (Arc::clone(&origin), Arc::clone(&origin));
    // wry passes WebView2 arguments of its own, which take the place of WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: what
    // that variable asks for (a debugging port, for tests) is added to wry's defaults here
    #[cfg(windows)]
    let builder = match std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS") {
        Ok(extra) if !extra.trim().is_empty() => {
            use wry::WebViewBuilderExtWindows;
            builder.with_additional_browser_args(format!("--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection {extra}"))
        }
        _ => builder,
    };
    let webview = builder
        // a link out of the page (a reply's web link, a pull request) opens in the system browser
        .with_navigation_handler(move |url| {
            let o = lock(&nav_origin).clone();
            if o.is_empty() || own(&url, &o) {
                return true;
            }
            open_outside(&url);
            false
        })
        .with_new_window_req_handler(move |url, _features| {
            if !own(&url, &lock(&new_origin)) {
                open_outside(&url);
            }
            NewWindowResponse::Deny
        })
        .build(&window)
        .expect("a webview (WebView2 on Windows)");
    if let Ok(url) = first {
        // while the window is open the server is kept answering; started again (a new address) when it stops
        let watch_bin = bin.clone();
        std::thread::spawn(move || {
            let (mut current, mut misses) = (url, 0);
            loop {
                std::thread::sleep(Duration::from_secs(60));
                if answers(&current) {
                    misses = 0;
                    continue;
                }
                misses += 1;
                if misses >= 2 {
                    misses = 0;
                    if let Ok(next) = start_server(&watch_bin) {
                        if next != current {
                            let _ = proxy.send_event(Note::Address(next.clone()));
                        }
                        current = next;
                    }
                }
            }
        });
    }
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => *control_flow = ControlFlow::Exit,
            Event::UserEvent(Note::Address(url)) => {
                *lock(&origin) = origin_of(&url);
                let _ = webview.load_url(&url);
            }
            _ => {}
        }
    });
}
