//! A small HTTP/1.1 client: what Freehand's `urllib` calls do, with sockets the agent can cut from another thread.
//!
//! One request per connection (`Connection: close`), as urllib sends it. TLS is rustls on the aws-lc provider with
//! the platform's certificate verifier: aws-lc because rustls's CNSA 2.0 key-exchange groups (ML-KEM-1024) exist only
//! there (building-the-new-internet stack.md §8, rule 7). Proxies come from the environment the way urllib reads
//! them (`https_proxy`, `http_proxy`, `no_proxy`, lowercase first).

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
#[cfg(feature = "tls")]
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use emptyhand_api::{Cancel, NetError, NetKind};

/// One line of an answer (one server-sent event's line, one MCP message) longer than this is refused: a line holds
/// one event, a few MB at most (an image), and a line that never ends must not take the process's memory with it.
pub const LINE_MAX: usize = 64 << 20;
/// A whole answer body larger than this is refused.
pub const BODY_MAX: usize = 64 << 20;

/// `read_until(b'\n')` that holds at most `max` bytes: `(n, false)` for a whole line (`n` = 0 at the end of input),
/// `(n, true)` when the line ran past `max` (its first `max` bytes are in `buf`; the rest is still unread).
pub fn read_line_max<R: BufRead + ?Sized>(r: &mut R, buf: &mut Vec<u8>, max: usize) -> io::Result<(usize, bool)> {
    let mut n = 0;
    loop {
        let avail = match r.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if avail.is_empty() {
            return Ok((n, false));
        }
        let room = max.saturating_sub(n);
        if room == 0 {
            return Ok((n, true));
        }
        let lim = avail.len().min(room);
        if let Some(i) = avail[..lim].iter().position(|&b| b == b'\n') {
            buf.extend_from_slice(&avail[..=i]);
            r.consume(i + 1);
            return Ok((n + i + 1, false));
        }
        buf.extend_from_slice(&avail[..lim]);
        r.consume(lim);
        n += lim;
    }
}

/// Everything left in `r`, refused past `max` bytes.
pub fn read_to_end_max<R: Read + ?Sized>(r: &mut R, max: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    r.take(max as u64 + 1).read_to_end(&mut out)?;
    if out.len() > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("an answer larger than {} MB", max >> 20)));
    }
    Ok(out)
}
#[cfg(feature = "tls")]
use rustls::{ClientConfig, ClientConnection, StreamOwned, pki_types::ServerName};

/// A parsed `http(s)://host[:port]/path` URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    pub https: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl Url {
    pub fn parse(url: &str) -> Result<Self, NetError> {
        let bad = || NetError::new(NetKind::Other, format!("unknown url type: {url:?}"));
        let (https, rest) = if let Some(r) = url.strip_prefix("https://") {
            (true, r)
        } else if let Some(r) = url.strip_prefix("http://") {
            (false, r)
        } else {
            return Err(bad());
        };
        let (authority, path) = match rest.find(['/', '?']) {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
            let (h, after) = v6.split_once(']').ok_or_else(bad)?;
            (h.to_string(), after.strip_prefix(':').map(str::to_string))
        } else {
            match authority.rsplit_once(':') {
                Some((h, p)) => (h.to_string(), Some(p.to_string())),
                None => (authority.to_string(), None),
            }
        };
        if host.is_empty() {
            return Err(NetError::new(NetKind::Other, "no host given"));
        }
        let port = match port {
            Some(p) if !p.is_empty() => {
                p.parse().map_err(|_| NetError::new(NetKind::Other, format!("nonnumeric port: {p:?}")))?
            }
            _ => {
                if https {
                    443
                } else {
                    80
                }
            }
        };
        let path = if path.starts_with('?') { format!("/{path}") } else { path.to_string() };
        Ok(Self { https, host, port, path })
    }

    pub(crate) fn host_header(&self) -> String {
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        if self.port == (if self.https { 443 } else { 80 }) { host } else { format!("{host}:{}", self.port) }
    }
}

/// A response whose body is read as it arrives.
pub struct Response {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Box<dyn BufRead + Send>,
}

impl Response {
    /// A header by name, case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn read_all(&mut self) -> Result<Vec<u8>, NetError> {
        read_to_end_max(&mut self.body, BODY_MAX).map_err(|e| io_error(&e))
    }
}

/// POST `body` to `url`. `timeout` bounds the connection and every read (urllib's socket timeout); `cancel` can cut
/// the socket at any point.
pub fn post(
    url: &str,
    headers: &[(String, String)],
    body: &[u8],
    timeout: Duration,
    cancel: &Cancel,
) -> Result<Response, NetError> {
    request("POST", url, headers, Some(body), timeout, cancel)
}

pub fn get(url: &str, headers: &[(String, String)], timeout: Duration, cancel: &Cancel) -> Result<Response, NetError> {
    request("GET", url, headers, None, timeout, cancel)
}

pub fn request(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    timeout: Duration,
    cancel: &Cancel,
) -> Result<Response, NetError> {
    let target = Url::parse(url)?;
    let proxy = proxy_for(&target);
    let (mut stream, absolute) = connect(&target, proxy.as_ref(), timeout, cancel)?;
    let path = if absolute { format!("http://{}{}", target.host_header(), target.path) } else { target.path.clone() };
    let mut head =
        format!("{method} {path} HTTP/1.1\r\nHost: {}\r\nAccept-Encoding: identity\r\n", target.host_header());
    if let Some(b) = body {
        head.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).map_err(|e| io_error(&e))?;
    if let Some(b) = body {
        stream.write_all(b).map_err(|e| io_error(&e))?;
    }
    stream.flush().map_err(|e| io_error(&e))?;
    read_response(BufReader::new(stream), method == "HEAD")
}

// ---- connections ------------------------------------------------------------------------------------------------- //

/// An open connection to `url` (through the environment's proxy, TLS when https), with a handle on its socket for
/// timeouts: what the WebSocket client builds on.
pub(crate) fn dial(url: &Url, timeout: Duration, cancel: &Cancel) -> Result<(Conn, TcpStream), NetError> {
    let proxy = proxy_for(url);
    let (conn, _) = connect(url, proxy.as_ref(), timeout, cancel)?;
    let sock = match &conn {
        Conn::Plain(s) => s.try_clone(),
        #[cfg(feature = "tls")]
        Conn::Tls(t) => t.sock.try_clone(),
    }
    .map_err(|e| io_error(&e))?;
    Ok((conn, sock))
}

pub(crate) enum Conn {
    Plain(TcpStream),
    #[cfg(feature = "tls")]
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Conn {
    /// Timeouts on the connection's own socket (an option set on a cloned handle does not reach it on Windows).
    pub(crate) fn set_timeouts(&self, read: Option<Duration>, write: Option<Duration>) {
        let s = match self {
            Conn::Plain(s) => s,
            #[cfg(feature = "tls")]
            Conn::Tls(t) => &t.sock,
        };
        let _ = s.set_read_timeout(read);
        let _ = s.set_write_timeout(write);
    }
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(s) => s.read(buf),
            #[cfg(feature = "tls")]
            // A peer that closes without close_notify ends the body, as Python's ssl module (suppress_ragged_eofs).
            Conn::Tls(s) => match s.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(0),
                other => other,
            },
        }
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(s) => s.write(buf),
            #[cfg(feature = "tls")]
            Conn::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Conn::Plain(s) => s.flush(),
            #[cfg(feature = "tls")]
            Conn::Tls(s) => s.flush(),
        }
    }
}

#[cfg(feature = "tls")]
fn tls_config() -> Result<Arc<ClientConfig>, NetError> {
    static CONFIG: OnceLock<Result<Arc<ClientConfig>, String>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            use rustls_platform_verifier::ConfigVerifierExt;
            let mut cfg = ClientConfig::with_platform_verifier().map_err(|e| e.to_string())?;
            cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
            Ok(Arc::new(cfg))
        })
        .clone()
        .map_err(|e| NetError::new(NetKind::Tls, format!("TLS could not be set up: {e}")))
}

fn tcp(host: &str, port: u16, timeout: Duration, cancel: &Cancel) -> Result<TcpStream, NetError> {
    if cancel.is_set() {
        return Err(NetError::new(NetKind::Other, "cancelled"));
    }
    let addrs: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_err(|e| NetError::new(NetKind::Dns, format!("could not resolve {host}: {e}")))?
        .collect();
    if addrs.is_empty() {
        return Err(NetError::new(NetKind::Dns, format!("could not resolve {host}")));
    }
    let mut last = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(s) => {
                s.set_read_timeout(Some(timeout)).map_err(|e| io_error(&e))?;
                s.set_write_timeout(Some(timeout)).map_err(|e| io_error(&e))?;
                let _ = s.set_nodelay(true);
                cancel.track(&s).map_err(|_| NetError::new(NetKind::Other, "cancelled"))?;
                return Ok(s);
            }
            Err(e) => last = Some(e),
        }
    }
    Err(io_error(&last.unwrap_or_else(|| io::Error::other("no address"))))
}

/// The connection to `target` (through `proxy` when there is one), and whether the request line takes an absolute
/// URL (plain HTTP through a proxy).
fn connect(target: &Url, proxy: Option<&Url>, timeout: Duration, cancel: &Cancel) -> Result<(Conn, bool), NetError> {
    #[cfg(not(feature = "tls"))]
    if target.https {
        let why = format!("{} needs https, and this build has no TLS (the `tls` feature is off)", target.host);
        return Err(NetError::new(NetKind::Tls, why));
    }
    let sock = match proxy {
        None => tcp(&target.host, target.port, timeout, cancel)?,
        Some(p) => {
            let mut s = tcp(&p.host, p.port, timeout, cancel)?;
            if !target.https {
                return Ok((Conn::Plain(s), true));
            }
            let authority = format!("{}:{}", target.host, target.port);
            let req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n");
            s.write_all(req.as_bytes()).map_err(|e| io_error(&e))?;
            let mut reader = BufReader::new(s.try_clone().map_err(|e| io_error(&e))?);
            let (status, reason, _) = read_head(&mut reader)?;
            if status != 200 {
                return Err(NetError::new(NetKind::Other, format!("Tunnel connection failed: {status} {reason}")));
            }
            s
        }
    };
    if !target.https {
        return Ok((Conn::Plain(sock), false));
    }
    secure(sock, target)
}

#[cfg(feature = "tls")]
fn secure(sock: TcpStream, target: &Url) -> Result<(Conn, bool), NetError> {
    let name = ServerName::try_from(target.host.clone())
        .map_err(|_| NetError::new(NetKind::Other, format!("invalid host name {:?}", target.host)))?;
    let conn = ClientConnection::new(tls_config()?, name).map_err(|e| tls_error(&e))?;
    let mut tls = StreamOwned::new(conn, sock);
    while tls.conn.is_handshaking() {
        tls.conn.complete_io(&mut tls.sock).map_err(|e| io_error(&e))?;
    }
    Ok((Conn::Tls(Box::new(tls)), false))
}

#[cfg(not(feature = "tls"))]
fn secure(_: TcpStream, _: &Url) -> Result<(Conn, bool), NetError> {
    Err(NetError::new(NetKind::Tls, "this build has no TLS"))
}

fn proxy_for(target: &Url) -> Option<Url> {
    let env = |name: &str| {
        std::env::var(name.to_ascii_lowercase())
            .ok()
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var(name.to_ascii_uppercase()).ok().filter(|v| !v.is_empty()))
    };
    let raw = if target.https {
        env("https_proxy")
    } else if std::env::var_os("REQUEST_METHOD").is_some() {
        None // urllib ignores HTTP_PROXY under CGI
    } else {
        env("http_proxy")
    }?;
    if let Some(no) = env("no_proxy")
        && bypass(&no, &target.host, target.port)
    {
        return None;
    }
    let with_scheme = if raw.contains("://") { raw } else { format!("http://{raw}") };
    Url::parse(&with_scheme).ok()
}

/// urllib's `proxy_bypass_environment`.
fn bypass(no_proxy: &str, host: &str, port: u16) -> bool {
    if no_proxy.trim() == "*" {
        return true;
    }
    let host = host.to_ascii_lowercase();
    let host_port = format!("{host}:{port}");
    no_proxy.split(',').map(|n| n.trim().trim_start_matches('.').to_ascii_lowercase()).filter(|n| !n.is_empty()).any(
        |n| host == n || host_port == n || host.ends_with(&format!(".{n}")) || host_port.ends_with(&format!(".{n}")),
    )
}

// ---- responses --------------------------------------------------------------------------------------------------- //

type Head = (u16, String, Vec<(String, String)>);

fn read_head(r: &mut impl BufRead) -> Result<Head, NetError> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = read_line(r, &mut line)?;
        if n == 0 {
            return Err(NetError::new(NetKind::Reset, "Remote end closed connection without response"));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let mut parts = trimmed.splitn(3, ' ');
        let version = parts.next().unwrap_or("");
        if !version.starts_with("HTTP/") {
            return Err(NetError::new(NetKind::Protocol, format!("bad status line {trimmed:?}")));
        }
        let status: u16 = parts
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| NetError::new(NetKind::Protocol, format!("bad status line {trimmed:?}")))?;
        let reason = parts.next().unwrap_or("").to_string();
        let mut headers = Vec::new();
        loop {
            line.clear();
            if read_line(r, &mut line)? == 0 {
                break;
            }
            let h = line.trim_end_matches(['\r', '\n']);
            if h.is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                headers.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
        if (100..200).contains(&status) && status != 101 {
            continue; // an interim response (100 Continue): the real one follows
        }
        return Ok((status, reason, headers));
    }
}

fn read_line(r: &mut impl BufRead, out: &mut String) -> Result<usize, NetError> {
    let mut buf = Vec::new();
    let (n, cut) = read_line_max(r, &mut buf, 64 * 1024).map_err(|e| io_error(&e))?;
    if cut {
        return Err(NetError::new(NetKind::Protocol, "header line too long"));
    }
    out.push_str(&String::from_utf8_lossy(&buf));
    Ok(n)
}

fn read_response(mut r: BufReader<Conn>, head_only: bool) -> Result<Response, NetError> {
    let (status, reason, headers) = read_head(&mut r)?;
    let find = |name: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone());
    let chunked = find("Transfer-Encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    let mode = if head_only || status == 204 || status == 304 {
        Framing::Length(0)
    } else if chunked {
        Framing::Chunked { left: 0, done: false }
    } else if let Some(n) = find("Content-Length").and_then(|v| v.trim().parse::<u64>().ok()) {
        Framing::Length(n)
    } else {
        Framing::Eof
    };
    Ok(Response { status, reason, headers, body: Box::new(BufReader::new(Framed { inner: r, mode })) })
}

enum Framing {
    Length(u64),
    Chunked { left: u64, done: bool },
    Eof,
}

struct Framed {
    inner: BufReader<Conn>,
    mode: Framing,
}

impl Read for Framed {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match &mut self.mode {
            Framing::Eof => self.inner.read(buf),
            Framing::Length(left) => {
                if *left == 0 || buf.is_empty() {
                    return Ok(0);
                }
                let want = buf.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
                let n = self.inner.read(&mut buf[..want])?;
                if n == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!("IncompleteRead ({left} bytes left)"),
                    ));
                }
                *left -= n as u64;
                Ok(n)
            }
            Framing::Chunked { left, done } => {
                if *done || buf.is_empty() {
                    return Ok(0);
                }
                if *left == 0 {
                    let mut raw = Vec::new();
                    let (n, cut) = read_line_max(&mut self.inner, &mut raw, 4096)?;
                    if n == 0 {
                        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "IncompleteRead (chunk size)"));
                    }
                    if cut {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "chunk size line too long"));
                    }
                    let mut line = String::from_utf8_lossy(&raw).into_owned();
                    let size = line.trim().split(';').next().unwrap_or("").trim();
                    let size = u64::from_str_radix(size, 16)
                        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, format!("bad chunk size {size:?}")))?;
                    if size == 0 {
                        // trailers, up to the blank line
                        loop {
                            raw.clear();
                            let (n, cut) = read_line_max(&mut self.inner, &mut raw, 64 * 1024)?;
                            if cut {
                                return Err(io::Error::new(io::ErrorKind::InvalidData, "trailer line too long"));
                            }
                            if n == 0 || raw.trim_ascii().is_empty() {
                                break;
                            }
                        }
                        line.clear();
                        *done = true;
                        return Ok(0);
                    }
                    *left = size;
                }
                let want = buf.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
                let n = self.inner.read(&mut buf[..want])?;
                if n == 0 {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "IncompleteRead (chunk)"));
                }
                *left -= n as u64;
                if *left == 0 {
                    let mut crlf = Vec::new();
                    read_line_max(&mut self.inner, &mut crlf, 2)?;
                }
                Ok(n)
            }
        }
    }
}

// ---- errors ------------------------------------------------------------------------------------------------------ //

#[cfg(feature = "tls")]
fn tls_error(e: &rustls::Error) -> NetError {
    match e {
        rustls::Error::InvalidCertificate(c) => {
            NetError::new(NetKind::CertVerify, format!("certificate verify failed: {c:?}"))
        }
        other => NetError::new(NetKind::Tls, format!("TLS error: {other}")),
    }
}

/// What an I/O error means to the retry policy.
pub fn io_error(e: &io::Error) -> NetError {
    #[cfg(feature = "tls")]
    if let Some(t) = e.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>()) {
        return tls_error(t);
    }
    use io::ErrorKind as K;
    let kind = match e.kind() {
        K::ConnectionRefused => NetKind::Refused,
        K::ConnectionReset | K::ConnectionAborted | K::BrokenPipe | K::UnexpectedEof | K::NotConnected => {
            NetKind::Reset
        }
        K::TimedOut | K::WouldBlock => NetKind::Timeout,
        K::NetworkUnreachable | K::HostUnreachable | K::NetworkDown => NetKind::Unreachable,
        K::InvalidData => NetKind::Protocol,
        _ => NetKind::Other,
    };
    let message = match kind {
        NetKind::Timeout => "timed out".to_string(),
        NetKind::Refused => format!("[Errno 111] Connection refused ({e})"),
        _ => e.to_string(),
    };
    NetError::new(kind, message)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_line_is_held_up_to_its_limit_and_no_further() {
        let mut r = std::io::Cursor::new(b"ab\ncdefgh\nij".to_vec());
        let mut buf = Vec::new();
        assert_eq!(super::read_line_max(&mut r, &mut buf, 4).unwrap(), (3, false));
        assert_eq!(buf, b"ab\n");
        buf.clear();
        assert_eq!(super::read_line_max(&mut r, &mut buf, 4).unwrap(), (4, true), "cut at the limit");
        assert_eq!(buf, b"cdef", "only the limit is held");
        buf.clear();
        assert_eq!(super::read_line_max(&mut r, &mut buf, 4).unwrap(), (3, false), "the rest is still there");
        buf.clear();
        assert_eq!(super::read_line_max(&mut r, &mut buf, 4).unwrap(), (2, false), "a last line without a newline");
        buf.clear();
        assert_eq!(super::read_line_max(&mut r, &mut buf, 4).unwrap(), (0, false), "the end");
        let big = [b'a'; 100];
        assert!(super::read_to_end_max(&mut &big[..], 99).is_err());
        assert_eq!(super::read_to_end_max(&mut &big[..], 100).unwrap().len(), 100);
    }

    use super::*;

    #[test]
    fn urls() {
        let u = Url::parse("https://api.openai.com/v1/responses").unwrap();
        assert_eq!((u.https, u.host.as_str(), u.port, u.path.as_str()), (true, "api.openai.com", 443, "/v1/responses"));
        let u = Url::parse("http://127.0.0.1:8080").unwrap();
        assert_eq!((u.host.as_str(), u.port, u.path.as_str()), ("127.0.0.1", 8080, "/"));
        let u = Url::parse("http://[::1]:9/x?y=1").unwrap();
        assert_eq!(
            (u.host.as_str(), u.port, u.path.as_str(), u.host_header()),
            ("::1", 9, "/x?y=1", "[::1]:9".to_string())
        );
        assert!(Url::parse("ftp://x").is_err());
    }

    #[test]
    fn no_proxy() {
        assert!(bypass("localhost,.example.com", "api.example.com", 443));
        assert!(bypass("*", "x", 1));
        assert!(!bypass("example.com", "badexample.com", 443));
        assert!(bypass("127.0.0.1:8080", "127.0.0.1", 8080));
    }

    #[test]
    fn chunked_and_eof_bodies() {
        use std::net::TcpListener;
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for (i, s) in l.incoming().take(2).enumerate() {
                let mut s = s.unwrap();
                // Read the whole request (head and body) before answering: closing a socket with unread data makes
                // Windows reset the connection under the client.
                let mut reader = BufReader::new(s.try_clone().unwrap());
                let mut length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; length];
                reader.read_exact(&mut body).unwrap();
                let resp: &[u8] = if i == 0 {
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n"
                } else {
                    b"HTTP/1.0 404 Not Found\r\nContent-Type: text/plain\r\n\r\nnope"
                };
                s.write_all(resp).unwrap();
            }
        });
        let c = Cancel::new();
        let mut r = post(&format!("http://127.0.0.1:{port}/a"), &[], b"{}", Duration::from_secs(5), &c).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.read_all().unwrap(), b"hello world");
        let mut r = get(&format!("http://127.0.0.1:{port}/b"), &[], Duration::from_secs(5), &c).unwrap();
        assert_eq!((r.status, r.header("content-type")), (404, Some("text/plain")));
        assert_eq!(r.read_all().unwrap(), b"nope");
    }
}
