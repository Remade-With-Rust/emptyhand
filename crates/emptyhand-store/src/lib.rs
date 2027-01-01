//! The record of truth (plan §5.1): every session's state, entry by entry, encrypted, in SpaceDB's storage layer.
//!
//! The model works on files: transcript.json, the journal, the meta. Those stay the working copy, written first and
//! read back by the next turn, in upstream's layout. Each write is also committed here, one entry per transcript item,
//! journal entry and document, sealed under a per-collection key (AES-256-GCM, `spacedb-store`) that is wrapped by the
//! store key in `$EMPTYHAND_HOME/store.key` (owner-only). What the record buys:
//!
//! - **A working copy can be rebuilt.** A transcript.json that is missing or cannot be read (a crash, a disk fault, a
//!   bad hand edit with no last-good copy) is restored from the record.
//! - **Per-entry writes.** A turn commits the items that changed, not the whole transcript.
//! - **One index for the lists**, instead of opening every session's files.
//!
//! Layout: each session has its own database in `.state/record.redb` (only the process holding the session lock
//! writes it, so sessions never wait on each other), and `$EMPTYHAND_HOME/index.redb` holds one entry per session
//! for the lists; it is opened only for the moment of a read or write.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use emptyhand_api::{Obj, Value, json, py};
use emptyhand_core::record::Record;
use sha2::{Digest, Sha256};
use spacedb_store::{
    Bytes, Collection, Compression, Durability, KeyProvider, KvEngine, RedbEngine, StaticKeyProvider, WriteTx,
};

pub mod ui;

pub const RECORD_FILE: &str = "record.redb";
pub const INDEX_FILE: &str = "index.redb";
pub const KEY_FILE: &str = "store.key";
pub(crate) const SCHEMA: u32 = 1;
/// No fsync per commit. Everything here is written to the working copy first, and opening a record or the index
/// catches up from the files (`sync_from_files`, `Entry::of`), so a crash can cost the record its last commits but
/// never a session: spacedb-store's "convergent cache that recovers by re-syncing" case. Collections are still
/// provisioned durably (spacedb-store does that itself).
pub(crate) const DURABILITY: Durability = Durability::Eventual;

pub type Result<T> = std::result::Result<T, String>;

pub(crate) fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// The store key: `$EMPTYHAND_HOME/store.key`, made owner-only on first use.
pub fn key(home: &Path) -> Result<Arc<dyn KeyProvider>> {
    std::fs::create_dir_all(home).map_err(err)?;
    let k = spacedb_store::load_or_create_key_file(&home.join(KEY_FILE)).map_err(|e| format!("store key: {e}"))?;
    Ok(Arc::new(StaticKeyProvider::new(k)))
}

/// redb holds a database file for one process at a time: wait a moment for the other one to finish.
pub(crate) fn open_engine(path: &Path, wait: Duration) -> Result<RedbEngine> {
    let start = Instant::now();
    loop {
        match RedbEngine::open(path) {
            Ok(e) => return Ok(e),
            Err(e) if e.to_string().to_lowercase().contains("already open") && start.elapsed() < wait => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
}

fn sha(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

// ---- one session's record ---------------------------------------------------------------------------------------- //

/// A session's record: documents (meta, config, session), transcript items, journal entries.
pub struct SessionRecord {
    engine: RedbEngine,
    docs: Collection<String, Bytes>,
    items: Collection<u64, Bytes>,
    journal: Collection<u64, Bytes>,
    /// What the record holds now: a hash per transcript item, and the journal's length.
    item_hashes: Vec<[u8; 32]>,
    journal_len: u64,
}

impl SessionRecord {
    /// Open (creating) the record of the session in `dir`.
    pub fn open(dir: &Path, key: Arc<dyn KeyProvider>) -> Result<Self> {
        let state = dir.join(".state");
        std::fs::create_dir_all(&state).map_err(err)?;
        let engine = open_engine(&state.join(RECORD_FILE), Duration::from_secs(2))?;
        spacedb_store::open_meta(&engine).map_err(err)?;
        // Transcript items and journal entries carry tool output (attacker-influenced) beside what the person typed:
        // not compressed before sealing, so their lengths say nothing about the one through the other.
        let docs = Collection::open_or_create(&engine, key.clone(), "docs", SCHEMA).map_err(err)?;
        let items =
            Collection::open_or_create_with(&engine, key.clone(), "items", SCHEMA, Compression::Off).map_err(err)?;
        let journal =
            Collection::open_or_create_with(&engine, key, "journal", SCHEMA, Compression::Off).map_err(err)?;
        let mut rec = Self { engine, docs, items, journal, item_hashes: Vec::new(), journal_len: 0 };
        let r = rec.engine.begin_read().map_err(err)?;
        rec.item_hashes =
            rec.items.range(&r, &0, &u64::MAX).map_err(err)?.into_iter().map(|(_, b)| sha(&b.0)).collect();
        rec.journal_len = rec.journal.range(&r, &0, &u64::MAX).map_err(err)?.len() as u64;
        drop(r);
        Ok(rec)
    }

    /// Commit the transcript: the items that differ from what the record holds, and drop any past its end.
    pub fn put_transcript(&mut self, items: &[Value]) -> Result<usize> {
        let encoded: Vec<Vec<u8>> = items.iter().map(|it| serde_json::to_vec(it).unwrap_or_default()).collect();
        let hashes: Vec<[u8; 32]> = encoded.iter().map(|b| sha(b)).collect();
        let same = hashes.iter().zip(&self.item_hashes).take_while(|(a, b)| a == b).count();
        if same == hashes.len() && same == self.item_hashes.len() {
            return Ok(0);
        }
        let mut w = self.engine.begin_write(DURABILITY).map_err(err)?;
        for (i, raw) in encoded.iter().enumerate().skip(same) {
            self.items.put(&mut w, &(i as u64), &Bytes(raw.clone())).map_err(err)?;
        }
        for i in hashes.len()..self.item_hashes.len() {
            self.items.delete(&mut w, &(i as u64)).map_err(err)?;
        }
        w.commit().map_err(err)?;
        let written = hashes.len() - same;
        self.item_hashes = hashes;
        Ok(written)
    }

    /// One transaction: the transcript's changed items, journal entries, documents.
    pub fn commit(&mut self, items: Option<&[Value]>, journal: &[Obj], docs: &[(&str, &Value)]) -> Result<()> {
        let unchanged = items.is_none_or(|it| {
            it.len() == self.item_hashes.len()
                && it.iter().zip(&self.item_hashes).all(|(v, h)| sha(&serde_json::to_vec(v).unwrap_or_default()) == *h)
        });
        if unchanged && journal.is_empty() && docs.is_empty() {
            return Ok(());
        }
        let mut w = self.engine.begin_write(DURABILITY).map_err(err)?;
        let mut hashes = None;
        if let Some(items) = items {
            let encoded: Vec<Vec<u8>> = items.iter().map(|it| serde_json::to_vec(it).unwrap_or_default()).collect();
            let h: Vec<[u8; 32]> = encoded.iter().map(|b| sha(b)).collect();
            let same = h.iter().zip(&self.item_hashes).take_while(|(a, b)| a == b).count();
            for (i, raw) in encoded.iter().enumerate().skip(same) {
                self.items.put(&mut w, &(i as u64), &Bytes(raw.clone())).map_err(err)?;
            }
            for i in h.len()..self.item_hashes.len() {
                self.items.delete(&mut w, &(i as u64)).map_err(err)?;
            }
            hashes = Some(h);
        }
        for (n, e) in journal.iter().enumerate() {
            self.journal
                .put(&mut w, &(self.journal_len + n as u64), &Bytes(serde_json::to_vec(e).map_err(err)?))
                .map_err(err)?;
        }
        for (name, v) in docs {
            self.docs.put(&mut w, &name.to_string(), &Bytes(serde_json::to_vec(v).map_err(err)?)).map_err(err)?;
        }
        w.commit().map_err(err)?;
        if let Some(h) = hashes {
            self.item_hashes = h;
        }
        self.journal_len += journal.len() as u64;
        Ok(())
    }

    pub fn put_doc(&mut self, name: &str, value: &Value) -> Result<()> {
        let mut w = self.engine.begin_write(DURABILITY).map_err(err)?;
        self.docs.put(&mut w, &name.to_string(), &Bytes(serde_json::to_vec(value).map_err(err)?)).map_err(err)?;
        w.commit().map_err(err)
    }

    pub fn append_journal(&mut self, entry: &Obj) -> Result<()> {
        let mut w = self.engine.begin_write(DURABILITY).map_err(err)?;
        self.journal.put(&mut w, &self.journal_len, &Bytes(serde_json::to_vec(entry).map_err(err)?)).map_err(err)?;
        w.commit().map_err(err)?;
        self.journal_len += 1;
        Ok(())
    }

    pub fn doc(&self, name: &str) -> Result<Option<Value>> {
        let r = self.engine.begin_read().map_err(err)?;
        match self.docs.get(&r, &name.to_string()).map_err(err)? {
            Some(b) => serde_json::from_slice(&b.0).map(Some).map_err(err),
            None => Ok(None),
        }
    }

    pub fn transcript(&self) -> Result<Vec<Value>> {
        let r = self.engine.begin_read().map_err(err)?;
        self.items
            .range(&r, &0, &u64::MAX)
            .map_err(err)?
            .into_iter()
            .map(|(_, b)| serde_json::from_slice(&b.0).map_err(err))
            .collect()
    }

    pub fn journal(&self) -> Result<Vec<Obj>> {
        let r = self.engine.begin_read().map_err(err)?;
        Ok(self
            .journal
            .range(&r, &0, &u64::MAX)
            .map_err(err)?
            .into_iter()
            .filter_map(|(_, b)| serde_json::from_slice::<Value>(&b.0).ok())
            .filter_map(|v| v.as_object().cloned())
            .collect())
    }

    pub fn item_count(&self) -> usize {
        self.item_hashes.len()
    }

    pub fn journal_len(&self) -> u64 {
        self.journal_len
    }

    /// Bring the record level with the working copy as it is now (a session started before the store, an import,
    /// or one Freehand ran): documents, transcript, and the journal entries the record has not seen.
    pub fn sync_from_files(&mut self, dir: &Path) -> Result<()> {
        let mut docs: Vec<(&str, Value)> = Vec::new();
        for (name, rel) in [("session", "session.json"), ("config", "config.json"), ("meta", ".state/meta.json")] {
            if let Some(v) = std::fs::read(dir.join(rel)).ok().and_then(|r| serde_json::from_slice::<Value>(&r).ok())
                && self.doc(name)?.as_ref() != Some(&v)
            {
                docs.push((name, v));
            }
        }
        let items = read_items(dir);
        let entries: Vec<Obj> = std::fs::read_to_string(dir.join("log").join("journal.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter_map(|v| v.as_object().cloned())
            .skip(self.journal_len as usize)
            .collect();
        let docs: Vec<(&str, &Value)> = docs.iter().map(|(n, v)| (*n, v)).collect();
        self.commit(items.as_deref(), &entries, &docs)
    }

    /// Rebuild the working copy's files that are missing or unreadable from the record. Returns what was restored.
    pub fn restore(&self, dir: &Path) -> Result<Vec<&'static str>> {
        let mut done = Vec::new();
        if read_items(dir).is_none() && !self.item_hashes.is_empty() {
            let items = self.transcript()?;
            emptyhand_core::write_json(&dir.join("transcript.json"), &json!({"items": items})).map_err(err)?;
            done.push("transcript.json");
        }
        for (name, rel, label) in [
            ("meta", ".state/meta.json", "meta.json"),
            ("config", "config.json", "config.json"),
            ("session", "session.json", "session.json"),
        ] {
            let readable = std::fs::read(dir.join(rel))
                .ok()
                .and_then(|r| serde_json::from_slice::<Value>(&r).ok())
                .is_some_and(|v| v.is_object());
            if !readable && let Some(v) = self.doc(name)? {
                emptyhand_core::write_json(&dir.join(rel), &v).map_err(err)?;
                done.push(label);
            }
        }
        let journal = dir.join("log").join("journal.jsonl");
        if !journal.exists() && self.journal_len > 0 {
            let lines: String =
                self.journal()?.into_iter().map(|e| format!("{}\n", py::dumps(&Value::Object(e), false))).collect();
            std::fs::create_dir_all(dir.join("log")).map_err(err)?;
            std::fs::write(&journal, lines).map_err(err)?;
            done.push("journal.jsonl");
        }
        Ok(done)
    }
}

/// transcript.json's items, or None when the file is missing or is not a transcript.
pub fn read_items(dir: &Path) -> Option<Vec<Value>> {
    let v: Value = serde_json::from_slice(&std::fs::read(dir.join("transcript.json")).ok()?).ok()?;
    match v {
        Value::Object(mut o) => match o.remove("items") {
            Some(Value::Array(a)) => Some(a),
            _ => None,
        },
        Value::Array(a) => Some(a),
        _ => None,
    }
}

/// The agent's [`Record`]: each write committed to the session's record, and its index entry kept current.
pub struct Recorder {
    rec: SessionRecord,
    index: Option<Index>,
    sid: String,
    dir: PathBuf,
    error: Option<String>,
    /// Written to the files, not yet to the record: committed together with the next meta, in one transaction.
    /// Nothing is lost if the process dies first: opening the record catches it up from the files.
    pending_items: Option<Vec<Value>>,
    pending_journal: Vec<Obj>,
}

impl Recorder {
    /// The recorder for the session in `dir`, its index under `home`. Files the record can rebuild are restored first
    /// (a crash or a fault left them unreadable), then the record is brought level with the files, so a session that
    /// ran without the store (or in Freehand) is complete in it from here on. Returns what was restored.
    pub fn open(dir: &Path, home: &Path) -> Result<(Self, Vec<&'static str>)> {
        let key = key(home)?;
        let mut rec = SessionRecord::open(dir, key.clone())?;
        let restored = rec.restore(dir)?;
        rec.sync_from_files(dir)?;
        let sid = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let me = Self {
            rec,
            index: Some(Index::new(home, key, INDEX_ENCODING)),
            sid,
            dir: dir.to_path_buf(),
            error: None,
            pending_items: None,
            pending_journal: Vec::new(),
        };
        Ok((me, restored))
    }

    pub fn record(&self) -> &SessionRecord {
        &self.rec
    }

    fn note(&mut self, r: Result<()>) {
        if let Err(e) = r {
            self.error = Some(e);
        }
    }
}

impl Recorder {
    /// Commit what is pending, with `meta` when given.
    pub fn flush(&mut self, meta: Option<&Obj>) {
        let items = self.pending_items.take();
        let journal = std::mem::take(&mut self.pending_journal);
        let meta = meta.map(|m| Value::Object(m.clone()));
        let docs: Vec<(&str, &Value)> = meta.iter().map(|m| ("meta", m)).collect();
        emptyhand_core::faults::point("record: before its commit");
        let r = self.rec.commit(items.as_deref(), &journal, &docs);
        emptyhand_core::faults::point("record: committed");
        self.note(r);
    }
}

impl Record for Recorder {
    fn transcript(&mut self, items: &[Value]) {
        self.pending_items = Some(items.to_vec());
    }

    fn meta(&mut self, meta: &Obj) {
        self.flush(Some(meta));
    }

    fn journal(&mut self, entry: &Obj) {
        self.pending_journal.push(entry.clone());
    }

    fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.flush(None);
        // The index is a cache the lists check against each session's files (`list`): written once, at the end.
        if let Some(index) = &self.index {
            let _ = index.put(&Entry::of(&self.dir, &self.sid));
        }
    }
}

// ---- the index the lists read ------------------------------------------------------------------------------------ //

/// One session in the lists: what `sessions`, `-c` and the resume picker show and sort by.
#[derive(
    Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, rusty_bincode::Encode, rusty_bincode::Decode,
)]
pub struct Entry {
    pub id: String,
    pub cwd: String,
    pub project: Option<String>,
    pub created: String,
    pub title: String,
    pub interactive: bool,
    pub turns: i64,
    pub status: String,
    pub updated: f64,
    pub model_calls: i64,
    pub input_tokens: i64,
    pub cached_tokens: i64,
    pub output_tokens: i64,
    pub cost_usd: f64,
}

impl Entry {
    /// The entry for the session in `dir`, from its files.
    pub fn of(dir: &Path, sid: &str) -> Self {
        let read = |rel: &str| {
            std::fs::read(dir.join(rel))
                .ok()
                .and_then(|r| serde_json::from_slice::<Value>(&r).ok())
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default()
        };
        let s = read("session.json");
        let m = read(".state/meta.json");
        let mtime = |rel: &str| {
            std::fs::metadata(dir.join(rel))
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0.0, |d| d.as_secs_f64())
        };
        let updated = if m.is_empty() { mtime("session.json") } else { mtime(".state/meta.json") };
        let int = |o: &Obj, k: &str| o.get(k).and_then(py::int_of).unwrap_or(0);
        let float = |o: &Obj, k: &str| o.get(k).and_then(py::float_of).unwrap_or(0.0);
        Entry {
            id: sid.to_string(),
            cwd: py::str_or_empty(s.get("cwd")),
            project: s.get("project").filter(|v| !v.is_null()).map(|v| py::str_of(Some(v))),
            created: py::str_or_empty(s.get("created")),
            title: if py::truthy(s.get("title")) {
                py::str_of(s.get("title"))
            } else {
                emptyhand_session::first_user_text(dir)
            },
            interactive: py::truthy(s.get("interactive")),
            turns: int(&m, "turn"),
            status: py::str_or_empty(m.get("status")),
            updated,
            model_calls: int(&m, "model_calls"),
            input_tokens: int(&m, "input_tokens"),
            cached_tokens: int(&m, "cached_tokens"),
            output_tokens: int(&m, "output_tokens"),
            cost_usd: float(&m, "cost_usd"),
        }
    }
}

/// Index entries stay JSON: oxicode was measured (plan §5.8, docs/evals/2026-12-09-store.md) and did not list 1,000
/// sessions faster than JSON outside the noise floor, so the readable encoding is kept.
pub const INDEX_ENCODING: Encoding = Encoding::Json;

/// How index entries are written: the Phase 3 measurement (plan §5.8) runs both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Json,
    Oxicode,
}

impl Encoding {
    pub fn encode(self, e: &Entry) -> Result<Vec<u8>> {
        match self {
            Encoding::Json => serde_json::to_vec(e).map_err(err),
            Encoding::Oxicode => rusty_bincode::encode_to_vec(e).map_err(err),
        }
    }

    pub fn decode(self, b: &[u8]) -> Result<Entry> {
        match self {
            Encoding::Json => serde_json::from_slice(b).map_err(err),
            Encoding::Oxicode => rusty_bincode::decode_value(b).map_err(err),
        }
    }

    fn collection(self) -> &'static str {
        match self {
            Encoding::Json => "sessions_json",
            Encoding::Oxicode => "sessions",
        }
    }
}

pub struct Index {
    path: PathBuf,
    key: Arc<dyn KeyProvider>,
    encoding: Encoding,
}

impl Index {
    pub fn new(home: &Path, key: Arc<dyn KeyProvider>, encoding: Encoding) -> Self {
        Self { path: home.join(INDEX_FILE), key, encoding }
    }

    /// The index under `home` as the command line reads it.
    pub fn open(home: &Path) -> Result<Self> {
        Ok(Self::new(home, key(home)?, INDEX_ENCODING))
    }

    fn with<T>(&self, f: impl FnOnce(&RedbEngine, &Collection<String, Bytes>) -> Result<T>) -> Result<T> {
        let engine = open_engine(&self.path, Duration::from_secs(5))?;
        spacedb_store::open_meta(&engine).map_err(err)?;
        let c =
            Collection::open_or_create(&engine, self.key.clone(), self.encoding.collection(), SCHEMA).map_err(err)?;
        f(&engine, &c)
    }

    pub fn put(&self, e: &Entry) -> Result<()> {
        self.put_all(std::slice::from_ref(e))
    }

    pub fn put_all(&self, entries: &[Entry]) -> Result<()> {
        self.with(|engine, c| {
            let mut w = engine.begin_write(DURABILITY).map_err(err)?;
            for e in entries {
                c.put(&mut w, &e.id, &Bytes(self.encoding.encode(e)?)).map_err(err)?;
            }
            w.commit().map_err(err)
        })
    }

    pub fn remove(&self, sid: &str) -> Result<()> {
        self.with(|engine, c| {
            let mut w = engine.begin_write(DURABILITY).map_err(err)?;
            c.delete(&mut w, &sid.to_string()).map_err(err)?;
            w.commit().map_err(err)
        })
    }

    pub fn list(&self) -> Result<Vec<Entry>> {
        self.with(|engine, c| {
            let r = engine.begin_read().map_err(err)?;
            c.range(&r, &String::new(), &"\u{10ffff}".to_string())
                .map_err(err)?
                .into_iter()
                .map(|(_, b)| self.encoding.decode(&b.0))
                .collect()
        })
    }
}

/// Every session under `home/sessions` that has run a turn, the one used last first, from the index: each entry is
/// checked against its session's meta file (one stat) and read again from the files when it is stale or missing, and
/// entries whose session is gone are dropped. The index is a cache; the files decide.
pub fn list(home: &Path) -> Result<Vec<Entry>> {
    let index = Index::open(home)?;
    let mut known: std::collections::HashMap<String, Entry> =
        index.list()?.into_iter().map(|e| (e.id.clone(), e)).collect();
    let mut out = Vec::new();
    let mut fresh = Vec::new();
    if let Ok(rd) = std::fs::read_dir(home.join("sessions")) {
        for d in rd.filter_map(|e| e.ok()).map(|e| e.path()) {
            if !d.join("session.json").exists() {
                continue;
            }
            let sid = d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let stamp = |rel: &str| {
                std::fs::metadata(d.join(rel))
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs_f64())
            };
            let updated = stamp(".state/meta.json").or_else(|| stamp("session.json")).unwrap_or(0.0);
            let e = match known.remove(&sid) {
                Some(e) if e.updated == updated => e,
                _ => {
                    let e = Entry::of(&d, &sid);
                    fresh.push(e.clone());
                    e
                }
            };
            out.push(e);
        }
    }
    if !fresh.is_empty() {
        index.put_all(&fresh)?;
    }
    for gone in known.keys() {
        index.remove(gone)?;
    }
    out.retain(|e| e.turns > 0);
    out.sort_by(|a, b| b.updated.partial_cmp(&a.updated).unwrap_or(std::cmp::Ordering::Equal));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("eh-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("dir");
        p
    }

    #[test]
    fn transcript_commits_only_what_changed_and_restores() {
        let home = scratch("t");
        let dir = home.join("s1");
        let key = key(&home).expect("key");
        let mut rec = SessionRecord::open(&dir, key.clone()).expect("open");
        let a = vec![json!({"role": "user", "content": "hi"}), json!({"role": "assistant", "content": "yo"})];
        assert_eq!(rec.put_transcript(&a).expect("put"), 2);
        assert_eq!(rec.put_transcript(&a).expect("put"), 0);
        let mut b = a.clone();
        b.push(json!({"role": "user", "content": "more"}));
        assert_eq!(rec.put_transcript(&b).expect("put"), 1);
        assert_eq!(rec.put_transcript(&a[..1]).expect("put"), 0, "a cut writes nothing, it deletes");
        rec.append_journal(json!({"kind": "user", "text": "hi"}).as_object().expect("obj")).expect("journal");
        rec.put_doc("meta", &json!({"turn": 3})).expect("doc");
        drop(rec);
        let rec = SessionRecord::open(&dir, key.clone()).expect("reopen");
        assert_eq!(rec.transcript().expect("items"), a[..1].to_vec());
        assert_eq!(rec.journal().expect("journal").len(), 1);
        let restored = rec.restore(&dir).expect("restore");
        assert_eq!(restored, vec!["transcript.json", "meta.json", "journal.jsonl"]);
        assert_eq!(read_items(&dir).expect("file"), a[..1].to_vec());
        drop(rec);
        // values are sealed: the transcript's text is not in the database file
        let raw = std::fs::read(dir.join(".state").join(RECORD_FILE)).expect("db");
        assert!(!raw.windows(4).any(|w| w == b"more"), "plaintext in the record");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn index_round_trips_in_both_encodings() {
        let home = scratch("i");
        let key = key(&home).expect("key");
        for enc in [Encoding::Json, Encoding::Oxicode] {
            let idx = Index::new(&home, key.clone(), enc);
            let e = Entry {
                id: "20261209-1".into(),
                cwd: "/w".into(),
                project: None,
                created: "c".into(),
                title: "t ü".into(),
                interactive: true,
                turns: 3,
                status: "idle".into(),
                updated: 1.5,
                model_calls: 4,
                input_tokens: 5,
                cached_tokens: 1,
                output_tokens: 2,
                cost_usd: 0.25,
            };
            idx.put(&e).expect("put");
            assert_eq!(idx.list().expect("list"), vec![e.clone()]);
            idx.remove(&e.id).expect("rm");
            assert!(idx.list().expect("list").is_empty());
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The bytes oxicode 0.2.6 wrote for these entries (checked against it when moving to rusty_bincode): an index
    /// written before the move still reads, and one written after reads in 0.5.1.
    #[test]
    fn binary_index_entries_keep_oxicodes_bytes() {
        for (project, hex) in [
            (
                None,
                "0a32303236313230392d31022f77000163047420c3bc01060469646c65000000000000f83f080a0203000000000000d03f",
            ),
            (
                Some("proj"),
                "0a32303236313230392d31022f77010470726f6a0163047420c3bc01060469646c65000000000000f83f080a0203000000000000d03f",
            ),
        ] {
            let e = Entry {
                id: "20261209-1".into(),
                cwd: "/w".into(),
                project: project.map(Into::into),
                created: "c".into(),
                title: "t \u{fc}".into(),
                interactive: true,
                turns: 3,
                status: "idle".into(),
                updated: 1.5,
                model_calls: 4,
                input_tokens: 5,
                cached_tokens: 1,
                output_tokens: -2,
                cost_usd: 0.25,
            };
            let old: Vec<u8> =
                (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
            assert_eq!(Encoding::Oxicode.encode(&e).expect("encode"), old);
            assert_eq!(Encoding::Oxicode.decode(&old).expect("decode"), e);
        }
    }
}

// ---- saved API keys ---------------------------------------------------------------------------------------------- //

/// API keys saved with `emptyhand login <service>`, sealed in `$EMPTYHAND_HOME/keys.redb` under the store key and
/// read when the variable is not set in the environment (upstream keeps them in a private plaintext file).
pub mod keys {
    use super::*;

    pub const FILE: &str = "keys.redb";

    fn with<T>(home: &Path, f: impl FnOnce(&RedbEngine, &Collection<String, Bytes>) -> Result<T>) -> Result<T> {
        let key = key(home)?;
        let engine = open_engine(&home.join(FILE), Duration::from_secs(5))?;
        spacedb_store::open_meta(&engine).map_err(err)?;
        // secrets: never compressed before sealing
        let c = Collection::open_or_create_with(&engine, key, "api_keys", SCHEMA, Compression::Off).map_err(err)?;
        f(&engine, &c)
    }

    pub fn path(home: &Path) -> PathBuf {
        home.join(FILE)
    }

    pub fn save(home: &Path, name: &str, value: &str) -> Result<()> {
        with(home, |engine, c| {
            let mut w = engine.begin_write(Durability::Immediate).map_err(err)?;
            c.put(&mut w, &name.to_string(), &Bytes(value.as_bytes().to_vec())).map_err(err)?;
            w.commit().map_err(err)
        })
    }

    /// Whether a key was saved under `name` (and is now gone).
    pub fn remove(home: &Path, name: &str) -> Result<bool> {
        if !path(home).exists() {
            return Ok(false);
        }
        with(home, |engine, c| {
            let mut w = engine.begin_write(Durability::Immediate).map_err(err)?;
            let had = c.delete(&mut w, &name.to_string()).map_err(err)?;
            w.commit().map_err(err)?;
            Ok(had)
        })
    }

    pub fn get(home: &Path, name: &str) -> Option<String> {
        if !path(home).exists() {
            return None;
        }
        with(home, |engine, c| {
            let r = engine.begin_read().map_err(err)?;
            Ok(c.get(&r, &name.to_string()).map_err(err)?.and_then(|b| String::from_utf8(b.0).ok()))
        })
        .ok()
        .flatten()
        .filter(|k| !k.is_empty())
    }

    /// The names keys are saved under.
    pub fn names(home: &Path) -> Vec<String> {
        if !path(home).exists() {
            return Vec::new();
        }
        with(home, |engine, c| {
            let r = engine.begin_read().map_err(err)?;
            Ok(c.range(&r, &String::new(), &"\u{10ffff}".to_string())
                .map_err(err)?
                .into_iter()
                .map(|(k, _)| k)
                .collect())
        })
        .unwrap_or_default()
    }
}
