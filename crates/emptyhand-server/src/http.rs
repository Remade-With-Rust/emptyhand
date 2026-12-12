//! A small HTTP/1.1 server on the loopback interface, standard library only, as Freehand's `ThreadingHTTPServer`: a
//! thread per connection, keep-alive, bodies by Content-Length, and streams (server-sent events) that hold the
//! connection until the client goes. Nothing here decides who may ask: that is the handler's.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// The most a request line and its headers may take.
const HEAD_MAX: usize = 64 * 1024;
/// Connections served at once; one more is closed at once (a local process cannot run the server out of threads).
const CONNECTIONS_MAX: usize = 256;
/// How long a read may wait: an idle keep-alive connection or a stalled request is closed after this.
const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

pub struct Request {
    pub method: String,
    /// The path as asked, with its query.
    pub target: String,
    pub path: String,
    pub query: BTreeMap<String, String>,
    /// Header names in lower case.
    pub headers: BTreeMap<String, String>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(&name.to_ascii_lowercase()).map(String::as_str)
    }
}

/// One connection: the handler reads the body when it decides to, and answers once (or streams).
pub struct Conn {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    pub peer: SocketAddr,
    /// The connection ends after this answer (the body was not read, or a stream ran on it).
    pub close: bool,
    body_read: bool,
    pending_len: usize,
}

impl Conn {
    /// The request's body, at most `max` bytes: Err(413) above it, Err(400) for a bad length.
    pub fn body(&mut self, max: usize) -> Result<Vec<u8>, u16> {
        self.body_read = true;
        let n = self.pending_len;
        if n > max {
            self.close = true;
            return Err(413);
        }
        let mut buf = vec![0u8; n];
        if self.reader.read_exact(&mut buf).is_err() {
            self.close = true;
            return Err(400);
        }
        Ok(buf)
    }

    pub fn reply(&mut self, status: u16, body: &[u8], content_type: &str, headers: &[(&str, String)]) {
        if !self.body_read && self.pending_len > 0 {
            self.close = true; // the body was not read: the connection cannot carry another request
        }
        let mut head = format!(
            "HTTP/1.1 {status} {}\r\nServer: emptyhand\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\
                                Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n",
            reason(status),
            body.len()
        );
        if self.close {
            head.push_str("Connection: close\r\n");
        }
        for (k, v) in headers {
            if k.eq_ignore_ascii_case("cache-control") {
                head = head.replace("Cache-Control: no-store\r\n", "");
            }
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        let _ = self.writer.write_all(head.as_bytes());
        let _ = self.writer.write_all(body);
        let _ = self.writer.flush();
    }

    /// Start a stream: the headers go now, then `write` sends each piece until the client goes (false).
    pub fn stream(&mut self, content_type: &str) -> Stream {
        self.close = true;
        let head = format!(
            "HTTP/1.1 200 OK\r\nServer: emptyhand\r\nContent-Type: {content_type}\r\nCache-Control: no-store\r\n\
                            X-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n"
        );
        let _ = self.writer.write_all(head.as_bytes());
        let _ = self.writer.flush();
        Stream { writer: self.writer.try_clone().ok() }
    }
}

pub struct Stream {
    writer: Option<TcpStream>,
}

impl Stream {
    pub fn write(&mut self, data: &str) -> bool {
        let Some(w) = self.writer.as_mut() else { return false };
        w.write_all(data.as_bytes()).and_then(|_| w.flush()).is_ok()
    }
}

pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        302 => "Found",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        _ => "",
    }
}

pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                match u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `a=1&b=2` as a map; the first value of a repeated name, as `parse_qs(...)[k][0]`.
pub fn parse_query(q: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for pair in q.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = percent_decode(v);
        if v.is_empty() {
            continue; // parse_qs leaves out blank values
        }
        out.entry(percent_decode(k)).or_insert(v);
    }
    out
}

/// One line into `line`, of at most `budget` bytes in all (None past it, at the end of input, or on an error): a line
/// that never ends is refused before it is held, not after.
fn read_line_capped(reader: &mut BufReader<TcpStream>, line: &mut String, budget: usize) -> Option<usize> {
    let mut raw = Vec::new();
    loop {
        let buf = reader.fill_buf().ok()?;
        if buf.is_empty() {
            return if raw.is_empty() { Some(0) } else { None };
        }
        let (take, done) = match buf.iter().position(|&b| b == b'\n') {
            Some(i) => (i + 1, true),
            None => (buf.len(), false),
        };
        if raw.len() + take > budget {
            return None;
        }
        raw.extend_from_slice(&buf[..take]);
        reader.consume(take);
        if done {
            *line = String::from_utf8_lossy(&raw).into_owned();
            return Some(raw.len());
        }
    }
}

fn read_head(reader: &mut BufReader<TcpStream>) -> Option<(Request, usize)> {
    let mut line = String::new();
    let mut total = 0;
    loop {
        line.clear();
        let n = read_line_capped(reader, &mut line, HEAD_MAX - total)?;
        if n == 0 {
            return None;
        }
        total += n;
        if !line.trim().is_empty() {
            break; // blank lines before a request are allowed (and counted)
        }
    }
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let mut headers = BTreeMap::new();
    loop {
        let mut h = String::new();
        let n = read_line_capped(reader, &mut h, HEAD_MAX - total)?;
        total += n;
        if n == 0 {
            return None;
        }
        let h = h.trim_end_matches(['\r', '\n']);
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let length = headers.get("content-length").map(|v| v.trim().parse::<i64>().unwrap_or(-1)).unwrap_or(0);
    let req =
        Request { method, path: percent_decode_path(path), query: parse_query(query), target: target.clone(), headers };
    Some((req, if length < 0 { usize::MAX } else { length as usize }))
}

/// A path's %XX escapes, without turning `+` into a space (only a query does that).
fn percent_decode_path(p: &str) -> String {
    percent_decode(&p.replace('+', "%2B"))
}

pub type Handler = Arc<dyn Fn(&Request, &mut Conn) + Send + Sync>;

pub struct Server {
    pub addr: SocketAddr,
    stop: Arc<AtomicBool>,
}

impl Server {
    /// Listen on 127.0.0.1 (port 0: any free one) and serve on a thread of its own.
    pub fn start(port: u16, handler: Handler) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port))?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        std::thread::Builder::new().name("emptyhand-web".into()).spawn(move || {
            let open = Arc::new(AtomicUsize::new(0));
            for stream in listener.incoming() {
                if flag.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                if open.load(Ordering::SeqCst) >= CONNECTIONS_MAX {
                    drop(stream);
                    continue;
                }
                open.fetch_add(1, Ordering::SeqCst);
                let (handler, count) = (Arc::clone(&handler), Arc::clone(&open));
                let spawned = std::thread::Builder::new().name("emptyhand-web-conn".into()).spawn(move || {
                    serve(stream, handler);
                    count.fetch_sub(1, Ordering::SeqCst);
                });
                if spawned.is_err() {
                    open.fetch_sub(1, Ordering::SeqCst);
                }
            }
        })?;
        Ok(Self { addr, stop })
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// Stop taking connections (the ones open finish what they are doing).
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr); // wake the accept loop
    }
}

fn serve(stream: TcpStream, handler: Handler) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let Ok(peer) = stream.peer_addr() else { return };
    let Ok(mut writer) = stream.try_clone() else { return };
    let mut reader = BufReader::new(stream);
    loop {
        let Some((req, length)) = read_head(&mut reader) else { return };
        let mut conn = Conn { reader, writer, peer, close: false, body_read: false, pending_len: length };
        if req.header("connection").is_some_and(|c| c.eq_ignore_ascii_case("close")) {
            conn.close = true;
        }
        handler(&req, &mut conn);
        if conn.close || (!conn.body_read && conn.pending_len > 0) {
            return;
        }
        reader = conn.reader;
        writer = conn.writer;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// F-05 of docs/security: a request line that never ends is refused at HEAD_MAX, not held until memory runs out,
    /// and the server goes on serving.
    #[test]
    fn a_line_that_never_ends_is_refused_and_the_server_goes_on() {
        let handler: Handler = Arc::new(|_req, conn| conn.reply(200, b"ok", "text/plain", &[]));
        let server = Server::start(0, handler).expect("server");
        let mut s = TcpStream::connect(server.addr).expect("connect");
        s.set_read_timeout(Some(std::time::Duration::from_secs(10))).expect("timeout");
        let chunk = vec![b'a'; 64 * 1024];
        let mut sent = 0usize;
        let _ = s.write_all(b"GET /");
        while sent < (8 << 20) && s.write_all(&chunk).is_ok() {
            sent += chunk.len();
        }
        let mut buf = [0u8; 16];
        let closed = matches!(s.read(&mut buf), Ok(0) | Err(_));
        assert!(closed, "the connection is closed");
        assert!(sent < (8 << 20), "the server stopped reading long before 8 MB (sent {sent})");
        let mut ok = TcpStream::connect(server.addr).expect("connect");
        ok.write_all(b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").expect("write");
        let mut reply = String::new();
        let _ = ok.read_to_string(&mut reply);
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        server.shutdown();
    }
}
