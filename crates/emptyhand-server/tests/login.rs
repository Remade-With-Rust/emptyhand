//! F-10 of docs/security: a browser is opened with a one-use login, not the token.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;

/// The status line and the Location header of a GET.
fn get(port: u16, path: &str) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").expect("send");
    let mut r = BufReader::new(s);
    let mut line = String::new();
    r.read_line(&mut line).expect("status");
    let code = line.split(' ').nth(1).and_then(|c| c.parse().ok()).expect("code");
    let mut location = String::new();
    loop {
        let mut h = String::new();
        if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
            break;
        }
        if let Some(v) = h.strip_prefix("Location: ") {
            location = v.trim().to_string();
        }
    }
    (code, location)
}

#[test]
fn a_login_link_opens_the_page_once_and_never_carries_the_token() {
    let dir = std::env::temp_dir().join(format!("eh-login-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let (hub, server) = emptyhand_server::serve(&dir, 0).expect("serve");
    let port = server.port();
    let link = emptyhand_server::login_address(&hub);
    assert!(!link.contains(&hub.token), "the link holds the token: {link}");
    let path = link.split_once(&format!(":{port}")).expect("port").1.to_string();
    assert_eq!(get(port, &path), (302, format!("/?token={}", hub.token)));
    assert_eq!(get(port, &path).0, 403, "a login is spent by its first use");
    assert_eq!(get(port, "/?login=made-up").0, 403);
    server.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The background server's state file holds the token: on Unix it is the owner's alone from the moment it exists.
#[cfg(unix)]
#[test]
fn the_state_file_is_written_private() {
    use std::os::unix::fs::PermissionsExt;
    let home = std::env::temp_dir().join(format!("eh-state-{}", std::process::id()));
    std::fs::create_dir_all(&home).expect("dir");
    let path = home.join("web.json");
    std::fs::write(home.join("web.json.tmp"), "left over").expect("stale");
    std::fs::set_permissions(home.join("web.json.tmp"), std::fs::Permissions::from_mode(0o644)).expect("chmod");
    emptyhand_server::daemon::write_private(&path, &emptyhand_api::json!({"token": "t"})).expect("write");
    assert_eq!(std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777, 0o600);
    assert_eq!(
        std::fs::read(&path).expect("read"),
        emptyhand_core::agent::json_bytes(&emptyhand_api::json!({"token": "t"})).expect("bytes")
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// F-11: a client finds the background server through web.json. What answers on that port is trusted only when it
/// proves it holds the token, and the token is not sent to it before then.
#[test]
fn an_impostor_on_the_port_is_not_trusted_and_never_sees_the_token() {
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    let dir = std::env::temp_dir().join(format!("eh-prove-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let (hub, server) = emptyhand_server::serve(&dir, 0).expect("serve");
    let real = emptyhand_api::json!({"url": emptyhand_server::address(&hub), "token": hub.token});
    assert!(emptyhand_server::daemon::proven(&real));
    assert!(emptyhand_server::daemon::ping(&real).is_some());
    server.shutdown();

    // Another process answers every request as the server would, build included, and reads what it is sent.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let heard = Arc::new(Mutex::new(String::new()));
    let h = Arc::clone(&heard);
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let Ok(mut s) = s else { return };
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            h.lock().expect("heard").push_str(&String::from_utf8_lossy(&buf[..n]));
            let body = format!(
                "{{\"build\": \"{}\", \"proof\": \"00\", \"busy\": false}}",
                emptyhand_server::daemon::build_id()
            );
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        }
    });
    let fake =
        emptyhand_api::json!({"url": format!("http://127.0.0.1:{port}/?token={}", hub.token), "token": hub.token});
    assert!(!emptyhand_server::daemon::proven(&fake));
    assert!(emptyhand_server::daemon::ping(&fake).is_none());
    let heard = heard.lock().expect("heard").clone();
    assert!(heard.contains("/api/prove"), "{heard}");
    assert!(!heard.contains(&hub.token), "the token was sent to the impostor: {heard}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// F-11: an answer that never ends is read only up to a cap.
#[test]
fn an_endless_answer_is_cut_off() {
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\n\r\n");
            let chunk = vec![b'a'; 1 << 16];
            while s.write_all(&chunk).is_ok() {}
        }
    });
    let state = emptyhand_api::json!({"url": format!("http://127.0.0.1:{port}/?token=t"), "token": "t"});
    let t = std::time::Instant::now();
    assert!(!emptyhand_server::daemon::proven(&state));
    assert!(t.elapsed() < std::time::Duration::from_secs(5), "{:?}", t.elapsed());
}
