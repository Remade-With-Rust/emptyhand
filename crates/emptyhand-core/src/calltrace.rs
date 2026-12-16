//! A lossless record of what the model was sent and what came back, cheap enough to keep for every call. The format
//! is upstream's (`runtime/calltrace.py`): `blobs.jsonl` holds every distinct JSON value once by the SHA-256 of its
//! compact JSON; `requests.jsonl` holds per call a request line (frame hash, kept prefix, added item hashes) and its
//! outcome, plus context edits and notes. It lives outside every directory the model reads.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use emptyhand_api::{Obj, Value, json};
use sha2::{Digest, Sha256};

const HOLE: &str = "<items>";

/// Where the trace of a run rooted at `root` goes: beside it, never inside.
pub fn trace_dir(root: &Path) -> PathBuf {
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match root.parent() {
        Some(parent) if parent.file_name().is_some_and(|n| n == "sessions") => {
            parent.parent().unwrap_or(parent).join("trace").join(name)
        }
        Some(parent) => parent.join(format!(".{name}.trace")),
        None => PathBuf::from(format!(".{name}.trace")),
    }
}

pub fn sha_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

fn compact(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

/// Items with a prompt-cache breakpoint on the last content block of each item in `points`.
pub fn mark_cache_points(items: &[Value], points: Option<&[usize]>) -> Vec<Value> {
    let mut out = items.to_vec();
    for &i in points.unwrap_or(&[]) {
        if let Some(Value::Array(content)) = out.get_mut(i).and_then(|it| it.get_mut("content"))
            && let Some(last) = content.last_mut()
        {
            last["cache_control"] = json!({"type": "ephemeral"});
        }
    }
    out
}

pub struct Trace {
    /// Off for an in-memory session: requests are numbered and nothing is kept.
    on: bool,
    blobs: PathBuf,
    requests: PathBuf,
    seen: HashSet<String>,
    n: u64,
    last: Vec<String>,
}

impl Trace {
    /// A trace that keeps nothing, for a session that writes no files.
    pub fn off() -> Self {
        Self {
            on: false,
            blobs: PathBuf::new(),
            requests: PathBuf::new(),
            seen: HashSet::new(),
            n: 0,
            last: Vec::new(),
        }
    }

    pub fn new(dir: &Path) -> Self {
        let _ = fs::create_dir_all(dir);
        let blobs = dir.join("blobs.jsonl");
        let requests = dir.join("requests.jsonl");
        let mut seen = HashSet::new();
        if let Ok(f) = fs::File::open(&blobs) {
            for line in BufReader::new(f).lines().map_while(Result::ok) {
                // `get`, not indexing: a damaged or hand-edited file may put a multi-byte character across byte 70.
                if let Some(h) = line.strip_prefix("{\"h\":\"").and_then(|_| line.get(6..70)) {
                    seen.insert(h.to_string());
                }
            }
        }
        let mut t = Self { on: true, blobs, requests, seen, n: 0, last: Vec::new() };
        for rec in read_lines(&t.requests) {
            if rec.get("kind").and_then(Value::as_str) == Some("request") {
                t.n = rec.get("n").and_then(Value::as_u64).unwrap_or(t.n);
                let keep = rec.get("keep").and_then(Value::as_u64).unwrap_or(0) as usize;
                t.last.truncate(keep);
                t.last.extend(hashes(rec.get("add")));
            }
        }
        t
    }

    pub fn put(&mut self, v: &Value) -> String {
        let text = compact(v);
        let h = sha_hex(text.as_bytes());
        if self.on && !self.seen.contains(&h) {
            append(&self.blobs, &format!("{{\"h\":\"{h}\",\"v\":{text}}}"));
            self.seen.insert(h.clone());
        }
        h
    }

    /// Record a request about to be sent; returns its number.
    pub fn request(&mut self, body: &Value, key: &str, turn: i64, cache_points: Option<&[usize]>) -> u64 {
        if !self.on {
            self.n += 1;
            return self.n;
        }
        let items: &[Value] = body.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice);
        let hs: Vec<String> = items.iter().map(|it| self.put(it)).collect();
        let mut keep = 0;
        while keep < hs.len().min(self.last.len()) && hs[keep] == self.last[keep] {
            keep += 1;
        }
        let sent = match cache_points {
            Some(p) => {
                let mut b = body.clone();
                b[key] = Value::Array(mark_cache_points(items, Some(p)));
                b
            }
            None => body.clone(),
        };
        let raw = serde_json::to_vec(&sent).unwrap_or_default();
        self.n += 1;
        let frame: Obj = body
            .as_object()
            .map(|o| o.iter().map(|(k, v)| (k.clone(), if k == key { json!(HOLE) } else { v.clone() })).collect())
            .unwrap_or_default();
        let frame_h = self.put(&Value::Object(frame));
        let mut rec = json!({"n": self.n, "kind": "request", "ts": ts(), "turn": turn, "frame": frame_h, "key": key,
                             "keep": keep, "add": hs[keep..], "items": hs.len(), "sha": sha_hex(&raw), "bytes": raw.len()});
        if let Some(p) = cache_points {
            rec["cache_points"] = json!(p);
        }
        self.write(&rec);
        self.last = hs;
        self.n
    }

    pub fn response(&mut self, n: u64, ok: bool, mut fields: Obj) {
        if !self.on {
            return;
        }
        if let Some(Value::Array(out)) = fields.get("output").cloned() {
            let hs: Vec<Value> = out.iter().map(|it| json!(self.put(it))).collect();
            fields.insert("output".into(), Value::Array(hs));
        }
        let mut rec = Obj::new();
        rec.insert("n".into(), json!(n));
        rec.insert("kind".into(), json!("response"));
        rec.insert("ts".into(), json!(ts()));
        rec.insert("ok".into(), json!(ok));
        rec.extend(fields);
        self.write(&Value::Object(rec));
    }

    pub fn note(&mut self, n: Option<u64>, kind: &str, fields: Obj) {
        let mut rec = Obj::new();
        rec.insert("n".into(), json!(n));
        rec.insert("kind".into(), json!(kind));
        rec.insert("ts".into(), json!(ts()));
        rec.extend(fields);
        self.write(&Value::Object(rec));
    }

    pub fn edit(&mut self, turn: i64, when: &str, old: &[Value], new: &[Value]) {
        if !self.on {
            return;
        }
        let before: Vec<String> = old.iter().map(|it| self.put(it)).collect();
        let after: Vec<String> = new.iter().map(|it| self.put(it)).collect();
        let removed: Vec<&String> = before.iter().filter(|h| !after.contains(h)).collect();
        let added: Vec<&String> = after.iter().filter(|h| !before.contains(h)).collect();
        self.write(&json!({"kind": "edit", "ts": ts(), "turn": turn, "when": when, "removed": removed,
                           "added": added, "after": after}));
    }

    fn write(&self, rec: &Value) {
        if !self.on {
            return;
        }
        append(&self.requests, &compact(rec));
    }
}

fn ts() -> f64 {
    let now =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    (now * 1000.0).round() / 1000.0
}

fn hashes(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

fn append(path: &Path, line: &str) {
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

pub fn read_lines(path: &Path) -> Vec<Value> {
    let Ok(f) = fs::File::open(path) else { return Vec::new() };
    BufReader::new(f).lines().map_while(Result::ok).filter_map(|l| serde_json::from_str(&l).ok()).collect()
}

/// Rebuilds what a run's model calls sent and received from its trace directory (`emptyhand trace`).
pub struct Reader {
    blobs: std::collections::HashMap<String, Value>,
    pub requests: std::collections::BTreeMap<u64, (Value, Vec<String>)>,
}

impl Reader {
    pub fn open(dir: &Path) -> Self {
        let blobs = read_lines(&dir.join("blobs.jsonl"))
            .into_iter()
            .filter_map(|r| Some((r.get("h")?.as_str()?.to_string(), r.get("v")?.clone())))
            .collect();
        let mut requests = std::collections::BTreeMap::new();
        let mut last: Vec<String> = Vec::new();
        for rec in read_lines(&dir.join("requests.jsonl")) {
            if rec.get("kind").and_then(Value::as_str) == Some("request") {
                let keep = rec.get("keep").and_then(Value::as_u64).unwrap_or(0) as usize;
                last.truncate(keep);
                last.extend(hashes(rec.get("add")));
                if let Some(n) = rec.get("n").and_then(Value::as_u64) {
                    requests.insert(n, (rec.clone(), last.clone()));
                }
            }
        }
        Self { blobs, requests }
    }

    /// The value stored under hash `h`.
    pub fn blob(&self, h: &str) -> Option<&Value> {
        self.blobs.get(h)
    }

    /// Request n exactly as it was sent.
    pub fn body(&self, n: u64) -> Option<Value> {
        let (rec, list) = self.requests.get(&n)?;
        let mut frame = self.blobs.get(rec.get("frame")?.as_str()?)?.clone();
        let key = rec.get("key")?.as_str()?.to_string();
        let items: Vec<Value> = list.iter().map(|h| self.blobs.get(h).cloned().unwrap_or(Value::Null)).collect();
        let points: Option<Vec<usize>> = rec.get("cache_points").and_then(|p| serde_json::from_value(p.clone()).ok());
        frame[key.as_str()] = Value::Array(mark_cache_points(&items, points.as_deref()));
        Some(frame)
    }

    /// Whether request n rebuilds to the bytes that were sent.
    pub fn check(&self, n: u64) -> bool {
        let Some(body) = self.body(n) else { return false };
        let sha =
            self.requests.get(&n).and_then(|(r, _)| r.get("sha")).and_then(Value::as_str).unwrap_or("").to_string();
        sha_hex(&serde_json::to_vec(&body).unwrap_or_default()) == sha
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_blob_file_with_multibyte_text_does_not_panic() {
        let dir = std::env::temp_dir().join(format!("eh-calltrace-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        // 63 ASCII bytes after the prefix, then a 3-byte character spanning bytes 69..72.
        let line = format!("{{\"h\":\"{}\u{20ac}rest\n", "a".repeat(63));
        fs::write(dir.join("blobs.jsonl"), line).expect("write");
        let t = Trace::new(&dir);
        assert!(t.seen.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
