//! A WebSocket client for the Responses API's WebSocket mode: a port of Freehand's `runtime/wsclient.py`. Text frames
//! of JSON both ways, and as much of RFC 6455 as that needs: the handshake, masked client frames, fragmented server
//! messages, ping and close. A message can be sent from another thread while one is waiting to read (a steer while
//! the response streams): reads poll the socket in short slices and let go of the connection between them.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use emptyhand_api::{Cancel, NetError, NetKind, Value, py};
use sha1::{Digest, Sha1};

use crate::http::{self, Conn, Url};

const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// How long one read waits before letting a writer in.
const SLICE: Duration = Duration::from_millis(20);

#[derive(Debug)]
pub enum WsError {
    /// The server did not switch protocols: its HTTP answer.
    Handshake {
        status: u16,
        body: String,
        headers: Vec<(String, String)>,
    },
    /// The connection ended (a close frame, or the socket went away).
    Closed(String),
    Net(NetError),
    Cancelled,
}

impl std::fmt::Display for WsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WsError::Handshake { status, .. } => write!(f, "HTTP {status}"),
            WsError::Closed(m) => f.write_str(m),
            WsError::Net(e) => write!(f, "{e}"),
            WsError::Cancelled => f.write_str("cancelled"),
        }
    }
}

pub struct WebSocket {
    conn: Mutex<Conn>,
    sock: TcpStream,
    buf: Mutex<Vec<u8>>,
    closed: AtomicBool,
    /// A sender wants the connection: the reader stands aside between slices (the lock is not fair).
    writer_waiting: AtomicBool,
    timeout: Duration,
}

fn b64(data: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(data)
}

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    if getrandom::fill(&mut b).is_err() {
        // never on the systems Emptyhand runs on; a time-seeded key is still a valid handshake
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        for (i, x) in b.iter_mut().enumerate() {
            *x = (t >> ((i % 16) * 8)) as u8;
        }
    }
    b
}

fn io(e: &std::io::Error) -> WsError {
    WsError::Net(http::io_error(e))
}

impl WebSocket {
    /// Open `url` (http/https or ws/wss) and complete the handshake; `timeout` is the idle limit for reads.
    pub fn connect(
        url: &str,
        headers: &[(String, String)],
        timeout: Duration,
        cancel: &Cancel,
    ) -> Result<Self, WsError> {
        let http_url = if let Some(r) = url.strip_prefix("wss://") {
            format!("https://{r}")
        } else if let Some(r) = url.strip_prefix("ws://") {
            format!("http://{r}")
        } else {
            url.to_string()
        };
        let u = Url::parse(&http_url).map_err(WsError::Net)?;
        let handshake = timeout.min(Duration::from_secs(15));
        let (mut conn, sock) = http::dial(&u, handshake, cancel).map_err(WsError::Net)?;
        let key = b64(&random::<16>());
        let mut head = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                                Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n",
            u.path,
            u.host_header()
        );
        for (k, v) in headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        conn.write_all(head.as_bytes()).map_err(|e| io(&e))?;
        conn.flush().map_err(|e| io(&e))?;
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 65536];
        let end = loop {
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i;
            }
            let n = conn.read(&mut chunk).map_err(|e| io(&e))?;
            if n == 0 {
                return Err(WsError::Closed("the connection closed during the handshake".into()));
            }
            buf.extend_from_slice(&chunk[..n]);
        };
        let head_text = String::from_utf8_lossy(&buf[..end]).into_owned();
        let mut rest = buf[end + 4..].to_vec();
        let mut lines = head_text.split("\r\n");
        let first = lines.next().unwrap_or("");
        let got: Vec<(String, String)> = lines
            .filter_map(|h| h.split_once(':'))
            .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string()))
            .collect();
        let find = |k: &str| got.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let status: u16 = first.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        if status != 101 {
            let want: usize = find("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
            while rest.len() < want {
                match conn.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => rest.extend_from_slice(&chunk[..n]),
                }
            }
            cancel.untrack_all();
            return Err(WsError::Handshake { status, body: String::from_utf8_lossy(&rest).into_owned(), headers: got });
        }
        let accept = b64(&Sha1::digest(format!("{key}{GUID}").as_bytes()));
        if find("sec-websocket-accept").as_deref() != Some(accept.as_str()) {
            return Err(WsError::Closed("the server's handshake did not match".into()));
        }
        Ok(Self {
            conn: Mutex::new(conn),
            sock,
            buf: Mutex::new(rest),
            closed: AtomicBool::new(false),
            writer_waiting: AtomicBool::new(false),
            timeout,
        })
    }

    /// Send one JSON object as a text frame (`json.dumps` as upstream writes it).
    pub fn send_json(&self, v: &Value) -> Result<(), WsError> {
        self.send(0x1, py::dumps(v, true).as_bytes())
    }

    fn send(&self, opcode: u8, data: &[u8]) -> Result<(), WsError> {
        let n = data.len();
        let mask: [u8; 4] = random();
        let mut frame = Vec::with_capacity(n + 14);
        frame.push(0x80 | opcode);
        if n < 126 {
            frame.push(0x80 | n as u8);
        } else if n < 65536 {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(n as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(n as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        frame.extend(data.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.writer_waiting.store(true, Ordering::SeqCst);
        let conn = self.conn.lock();
        self.writer_waiting.store(false, Ordering::SeqCst);
        let mut conn = conn.map_err(|_| WsError::Closed("the connection is closed".into()))?;
        if self.closed.load(Ordering::SeqCst) {
            return Err(WsError::Closed("the connection is closed".into()));
        }
        conn.set_timeouts(Some(SLICE), Some(self.timeout));
        conn.write_all(&frame).map_err(|e| io(&e))?;
        conn.flush().map_err(|e| io(&e))
    }

    /// Read until `n` bytes are buffered, in short slices so a writer can get in between.
    fn fill(&self, buf: &mut Vec<u8>, n: usize, cancel: &Cancel) -> Result<(), WsError> {
        let mut chunk = [0u8; 65536];
        let mut idle = Instant::now();
        while buf.len() < n {
            if cancel.is_set() {
                return Err(WsError::Cancelled);
            }
            if self.closed.load(Ordering::SeqCst) {
                return Err(WsError::Closed("the connection closed".into()));
            }
            while self.writer_waiting.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            let read = {
                let mut conn = self.conn.lock().map_err(|_| WsError::Closed("the connection closed".into()))?;
                conn.set_timeouts(Some(SLICE), Some(self.timeout));
                conn.read(&mut chunk)
            };
            match read {
                Ok(0) => return Err(WsError::Closed("the connection closed".into())),
                Ok(k) => {
                    buf.extend_from_slice(&chunk[..k]);
                    idle = Instant::now();
                }
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    if idle.elapsed() >= self.timeout {
                        return Err(WsError::Net(NetError::new(NetKind::Timeout, "The read operation timed out")));
                    }
                    std::thread::yield_now();
                }
                Err(e) if cancel.is_set() => {
                    let _ = e;
                    return Err(WsError::Cancelled);
                }
                Err(e) => return Err(io(&e)),
            }
        }
        Ok(())
    }

    fn take(&self, buf: &mut Vec<u8>, n: usize, cancel: &Cancel) -> Result<Vec<u8>, WsError> {
        self.fill(buf, n, cancel)?;
        Ok(buf.drain(..n).collect())
    }

    /// The next message: a JSON value for a text message, None for a binary one.
    pub fn recv_json(&self, cancel: &Cancel) -> Result<Option<Value>, WsError> {
        let mut buf = self.buf.lock().map_err(|_| WsError::Closed("the connection closed".into()))?;
        let mut message: Vec<u8> = Vec::new();
        let mut opcode = 0u8;
        loop {
            let h = self.take(&mut buf, 2, cancel)?;
            let (b1, b2) = (h[0], h[1]);
            let mut n = (b2 & 0x7f) as usize;
            if n == 126 {
                let e = self.take(&mut buf, 2, cancel)?;
                n = u16::from_be_bytes([e[0], e[1]]) as usize;
            } else if n == 127 {
                let e = self.take(&mut buf, 8, cancel)?;
                n = u64::from_be_bytes(e.try_into().unwrap_or([0; 8])) as usize;
            }
            let mask = if b2 & 0x80 != 0 { Some(self.take(&mut buf, 4, cancel)?) } else { None };
            let mut payload = self.take(&mut buf, n, cancel)?;
            if let Some(m) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i % 4];
                }
            }
            match b1 & 0x0f {
                0x9 => {
                    self.send(0xA, &payload)?;
                    continue;
                }
                0xA => continue,
                0x8 => {
                    let code = if payload.len() >= 2 { u16::from_be_bytes([payload[0], payload[1]]) } else { 0 };
                    let why = String::from_utf8_lossy(payload.get(2..).unwrap_or(&[])).into_owned();
                    return Err(WsError::Closed(format!("closed by the server ({code}) {why}").trim().to_string()));
                }
                op @ (0x1 | 0x2) => opcode = op,
                _ => {}
            }
            message.extend_from_slice(&payload);
            if b1 & 0x80 != 0 {
                return Ok(if opcode == 0x1 {
                    serde_json::from_slice(&message).map(Some).map_err(|e| WsError::Closed(format!("bad JSON: {e}")))?
                } else {
                    None
                });
            }
        }
    }

    pub fn close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.sock.shutdown(std::net::Shutdown::Both);
    }
}

impl Drop for WebSocket {
    fn drop(&mut self) {
        self.close();
    }
}
