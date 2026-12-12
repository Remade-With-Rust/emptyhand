//! Per-turn snapshots of the working directory, for /undo and rewind. A port of Freehand's `snapshots.py` (v0.1.5).
//!
//! Every folder worked in has one private git repository under `$EMPTYHAND_HOME/snapshots/`, shared by all its
//! sessions: its work tree is the folder, and before every turn the current files are committed there; /undo compares
//! that checkpoint with the files now and restores what the turn changed. A session keeps only the list of its own
//! checkpoints (snapshots.json). In a git repository the private one borrows the project's object store
//! (objects/info/alternates). Nothing is ever written to the project's own repository, index or branches; files the
//! project's .gitignore excludes are not snapshotted. Upstream drives the `git` program, and so does this port: the
//! same plumbing, the same merges (`git merge-file`), the same answers.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Condvar, Mutex};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use emptyhand_api::{Value, json};
use sha2::{Digest, Sha256};

pub const TIMEOUT_S: u64 = 30;
/// Left out of snapshots: a file larger than this, and what can be made again. A file once left out stays out.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
pub const ALWAYS_LEFT_OUT: &[&str] = &[
    "node_modules/",
    ".venv/",
    "venv/",
    "__pycache__/",
    "*.pyc",
    ".mypy_cache/",
    ".pytest_cache/",
    ".ruff_cache/",
    ".tox/",
    ".DS_Store",
];
/// The project's .git/config is read by rev-parse here, and core.fsmonitor there would run a command it names.
/// `core.autocrlf=false` keeps a restore byte for byte where Git for Windows would turn LF into CRLF on checkout.
const GIT: &[&str] = &["-c", "core.fsmonitor=false", "-c", "core.quotePath=false", "-c", "core.autocrlf=false"];
const IDENTITY: &[&str] =
    &["-c", "user.name=emptyhand", "-c", "user.email=emptyhand@localhost", "-c", "commit.gpgsign=false"];

#[derive(Debug, Clone, PartialEq)]
pub enum SnapshotError {
    Failed(String),
    Timeout(String),
    /// Someone changed the same lines a turn changed. Nothing was restored; force overwrites the paths.
    Conflict(Vec<String>),
}

impl std::fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SnapshotError::Failed(m) | SnapshotError::Timeout(m) => f.write_str(m),
            SnapshotError::Conflict(paths) => {
                let mut shown = paths.iter().take(10).cloned().collect::<Vec<_>>().join(", ");
                if paths.len() > 10 {
                    shown.push_str(&format!(" and {} more", paths.len() - 10));
                }
                write!(
                    f,
                    "{shown} changed after the agent edited {}, in the same places. Nothing was restored, so \
                           those changes are kept.",
                    if paths.len() > 1 { "them" } else { "it" }
                )
            }
        }
    }
}

type Result<T> = std::result::Result<T, SnapshotError>;

/// (status, path) per file: A added, M modified, D deleted.
pub type Changes = Vec<(String, String)>;

fn fail(m: impl Into<String>) -> SnapshotError {
    SnapshotError::Failed(m.into())
}

fn resolve(p: &Path) -> PathBuf {
    let c = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = c.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => c,
    }
}

/// The folder's snapshot repository, shared by every session that works in it.
pub fn store_for(workdir: &Path) -> PathBuf {
    let r = resolve(workdir);
    let key = Sha256::digest(r.to_string_lossy().as_bytes()).iter().map(|b| format!("{b:02x}")).collect::<String>();
    let name = r
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "root".into());
    emptyhand_core::home::home().join("snapshots").join(format!("{name}-{}", &key[..16]))
}

fn swapcase(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_uppercase() { c.to_lowercase().collect::<String>() } else { c.to_uppercase().collect() })
        .collect()
}

/// Whether names in `folder` ignore case (a Windows drive, macOS by default). An entry with a letter in its name tells;
/// the folder's own name speaks for its parent, as a fallback.
pub fn ignores_case(folder: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(folder) else { return false };
    let mut paths: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).take(200).collect();
    paths.push(folder.to_path_buf());
    for path in paths {
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        let swapped = swapcase(&name);
        if swapped == name {
            continue;
        }
        let Ok(own) = std::fs::symlink_metadata(&path) else { continue };
        let Ok(other) = std::fs::symlink_metadata(path.with_file_name(&swapped)) else { return false };
        return same_file(&own, &other, &path, &path.with_file_name(&swapped));
    }
    false
}

#[cfg(unix)]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata, _: &Path, _: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

#[cfg(not(unix))]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata, pa: &Path, pb: &Path) -> bool {
    // No inode numbers in std here: the same canonical path, size and times is the same file.
    a.len() == b.len() && a.modified().ok() == b.modified().ok() && resolve(pa) == resolve(pb)
}

/// A version of a file in a tree: (mode, object id), its merged bytes, or absent.
#[derive(Clone, Debug, PartialEq)]
pub enum Version {
    Tree(String, String),
    Bytes(Vec<u8>),
}

/// One step of a restore plan: what going back does to a file.
#[derive(Clone, Debug)]
pub struct Step {
    pub path: String,
    /// "restore" (no one else touched it), "kept" (taken back around someone else's change), "conflict".
    pub how: String,
    pub result: Option<Version>,
    pub source: String,
}

/// A reentrant lock across threads, plus a file lock across processes while held.
struct Held {
    owner: Option<ThreadId>,
    depth: usize,
    file: Option<std::fs::File>,
}

pub struct Snapshots {
    pub git_dir: PathBuf,
    pub index: PathBuf,
    pub workdir: PathBuf,
    pub disabled: Mutex<Option<String>>,
    permanent_disabled: Mutex<bool>,
    consecutive_timeouts: Mutex<u32>,
    /// (commit of the files before, paths) after a forced restore over a conflict.
    pub overwritten: Mutex<Option<(String, Vec<String>)>>,
    held: Mutex<Held>,
    free: Condvar,
    ignore_case: Mutex<Option<bool>>,
    pub left_out: Mutex<usize>,
}

struct Guard<'a> {
    s: &'a Snapshots,
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        let mut h = self.s.held.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        h.depth -= 1;
        if h.depth == 0 {
            h.owner = None;
            h.file = None; // releases the file lock
            self.s.free.notify_all();
        }
    }
}

fn clean_env(cmd: &mut Command) {
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(k);
        }
    }
}

/// Run `cmd` with a timeout; (status ok, stdout bytes, stderr bytes).
fn run(cmd: &mut Command, timeout: Duration) -> std::result::Result<(bool, Vec<u8>, Vec<u8>), String> {
    use std::io::Read;
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound { "git is not installed".to_string() } else { e.to_string() }
    })?;
    let mut out = child.stdout.take().expect("stdout");
    let mut err = child.stderr.take().expect("stderr");
    let t_out = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = out.read_to_end(&mut b);
        b
    });
    let t_err = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = err.read_to_end(&mut b);
        b
    });
    let start = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break st;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err("timeout".into());
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    Ok((status.success(), t_out.join().unwrap_or_default(), t_err.join().unwrap_or_default()))
}

fn literal(path: &str) -> String {
    let mut out: String =
        path.chars().map(|c| if "*?[]\\!#".contains(c) { format!("\\{c}") } else { c.to_string() }).collect();
    if out.ends_with(' ') {
        out.pop();
        out.push_str("\\ ");
    }
    out
}

fn pairs(out: &str) -> Vec<(String, String)> {
    let parts: Vec<&str> = out.split('\0').filter(|p| !p.is_empty()).collect();
    parts.chunks(2).filter(|c| c.len() == 2).map(|c| (c[0].to_string(), c[1].to_string())).collect()
}

/// As changes_since says it: A (the file is there now, and goes), D (it is not, and comes back), M.
fn status(now: Option<&Version>, result: Option<&Version>) -> &'static str {
    if now.is_none() {
        "D"
    } else if result.is_none() {
        "A"
    } else {
        "M"
    }
}

impl Snapshots {
    pub fn new(session_dir: &Path, workdir: &Path) -> Self {
        let own = session_dir.join("snapshots.git"); // a session from before the shared store keeps its own
        let git_dir = if own.join("HEAD").exists() { own } else { store_for(workdir) };
        let mut disabled = None;
        let mut permanent = false;
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(|h| resolve(Path::new(&h)));
        let w = resolve(workdir);
        if Some(&w) == home.as_ref() || w.parent().is_none() {
            disabled = Some(format!("undo is off when working directly in {}", emptyhand_core::home::shown(workdir)));
            permanent = true;
        }
        Self {
            git_dir,
            index: session_dir.join("snapshots.json"),
            workdir: workdir.to_path_buf(),
            disabled: Mutex::new(disabled),
            permanent_disabled: Mutex::new(permanent),
            consecutive_timeouts: Mutex::new(0),
            overwritten: Mutex::new(None),
            held: Mutex::new(Held { owner: None, depth: 0, file: None }),
            free: Condvar::new(),
            ignore_case: Mutex::new(None),
            left_out: Mutex::new(0),
        }
    }

    pub fn disabled(&self) -> Option<String> {
        self.disabled.lock().ok().and_then(|d| d.clone())
    }

    /// One git at a time in the repository: across threads, and across processes (a file lock).
    fn locked(&self) -> Guard<'_> {
        let me = std::thread::current().id();
        let mut h = self.held.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            match h.owner {
                Some(o) if o == me => {
                    h.depth += 1;
                    return Guard { s: self };
                }
                None => break,
                Some(_) => h = self.free.wait(h).unwrap_or_else(std::sync::PoisonError::into_inner),
            }
        }
        h.owner = Some(me);
        h.depth = 1;
        let _ = std::fs::create_dir_all(&self.git_dir);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .read(true)
            .open(self.git_dir.join("emptyhand.lock"))
            .ok();
        let flocked = file.as_ref().is_some_and(|f| f.lock().is_ok());
        if flocked {
            let _ = std::fs::remove_file(self.git_dir.join("index.lock")); // a stale one from a killed git
        }
        h.file = file;
        Guard { s: self }
    }

    fn git_bytes(&self, args: &[&str], check: bool) -> Result<Vec<u8>> {
        let case = {
            let mut c = self.ignore_case.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *c.get_or_insert_with(|| ignores_case(&self.workdir))
        };
        let _g = self.locked();
        let mut cmd = Command::new("git");
        cmd.args(GIT);
        if case {
            cmd.args(["-c", "core.ignorecase=true"]);
        }
        cmd.arg(format!("--git-dir={}", self.git_dir.display()))
            .arg(format!("--work-tree={}", self.workdir.display()))
            .args(IDENTITY)
            .args(args)
            .current_dir(&self.workdir);
        clean_env(&mut cmd);
        match run(&mut cmd, Duration::from_secs(TIMEOUT_S)) {
            Err(e) if e == "git is not installed" => {
                *self.permanent_disabled.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
                Err(fail(e))
            }
            Err(e) if e == "timeout" => {
                let _ = std::fs::remove_file(self.git_dir.join("index.lock"));
                Err(SnapshotError::Timeout(format!("snapshot took longer than {TIMEOUT_S}s (too many files?)")))
            }
            Err(e) => Err(fail(e)),
            Ok((ok, out, err)) => {
                if check && !ok {
                    let msg = if err.is_empty() { out } else { err };
                    let text = String::from_utf8_lossy(&msg).trim().to_string();
                    return Err(fail(text.chars().take(500).collect::<String>()));
                }
                Ok(out)
            }
        }
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        self.git_bytes(args, true).map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    pub fn entries(&self) -> Vec<Value> {
        std::fs::read(&self.index)
            .ok()
            .and_then(|r| serde_json::from_slice::<Value>(&r).ok())
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
    }

    pub fn save(&self, entries: &[Value]) {
        let _ = emptyhand_core::write_json(&self.index, &Value::Array(entries.to_vec()));
    }

    fn has_commit(&self, path: &str) -> bool {
        let mut cmd = Command::new("git");
        cmd.args(GIT).args(["rev-parse", "--verify", "-q", "HEAD"]).current_dir(self.workdir.join(path));
        clean_env(&mut cmd);
        run(&mut cmd, Duration::from_secs(TIMEOUT_S)).is_ok_and(|(ok, _, _)| ok)
    }

    fn borrow_objects(&self) {
        let mut cmd = Command::new("git");
        cmd.args(GIT).args(["rev-parse", "--git-common-dir"]).current_dir(&self.workdir);
        clean_env(&mut cmd);
        let Ok((true, out, _)) = run(&mut cmd, Duration::from_secs(TIMEOUT_S)) else { return };
        let common = String::from_utf8_lossy(&out).trim().to_string();
        if common.is_empty() {
            return;
        }
        let objects = resolve(&self.workdir.join(&common)).join("objects");
        if objects.is_dir() && resolve(&objects) != resolve(&self.git_dir.join("objects")) {
            let _ = std::fs::create_dir_all(self.git_dir.join("objects").join("info"));
            let _ = std::fs::write(
                self.git_dir.join("objects").join("info").join("alternates"),
                format!("{}\n", objects.display()),
            );
        }
    }

    /// Files not in the snapshots yet larger than MAX_FILE_BYTES: excluded for good. Returns the nested git
    /// repositories not in the snapshots yet ("name/").
    fn leave_out_large(&self) -> Result<Vec<String>> {
        let (mut big, mut nested) = (Vec::new(), Vec::new());
        for path in self.git(&["ls-files", "--others", "--exclude-standard", "-z"])?.split('\0') {
            if path.ends_with('/') {
                nested.push(path.to_string());
                continue;
            }
            if !path.is_empty() && std::fs::metadata(self.workdir.join(path)).is_ok_and(|m| m.len() > MAX_FILE_BYTES) {
                big.push(path.to_string());
            }
        }
        if !big.is_empty() {
            use std::io::Write;
            if let Ok(mut f) =
                std::fs::OpenOptions::new().append(true).create(true).open(self.git_dir.join("info").join("exclude"))
            {
                let _ = f.write_all(big.iter().map(|p| format!("/{}\n", literal(p))).collect::<String>().as_bytes());
            }
        }
        *self.left_out.lock().unwrap_or_else(std::sync::PoisonError::into_inner) += big.len();
        Ok(nested)
    }

    fn commit(&self, message: &str) -> Result<String> {
        let _g = self.locked();
        if !self.git_dir.join("HEAD").exists() {
            self.git(&["init", "-q"])?;
            let _ = std::fs::create_dir_all(self.git_dir.join("info"));
            use std::io::Write;
            if let Ok(mut f) =
                std::fs::OpenOptions::new().append(true).create(true).open(self.git_dir.join("info").join("exclude"))
            {
                let _ = f.write_all(format!("{}\n", ALWAYS_LEFT_OUT.join("\n")).as_bytes());
            }
            let _ = std::fs::write(self.git_dir.join("workdir"), format!("{}\n", resolve(&self.workdir).display()));
            self.borrow_objects();
        }
        // A nested repository with no commit cannot be a gitlink, and `add -A` fails on it: skipped until it has one.
        let unborn: Vec<String> = self.leave_out_large()?.into_iter().filter(|p| !self.has_commit(p)).collect();
        let excludes: Vec<String> =
            unborn.iter().map(|p| format!(":(exclude,literal){}", p.trim_end_matches('/'))).collect();
        let mut args: Vec<&str> = vec!["add", "-A", "--", "."];
        args.extend(excludes.iter().map(String::as_str));
        self.git(&args)?;
        self.git(&["commit", "-q", "--allow-empty", "--no-verify", "-m", message])?;
        Ok(self.git(&["rev-parse", "HEAD"])?.trim().to_string())
    }

    /// Record the files as they are before a turn. Returns the commit, or None when undo is unavailable.
    pub fn checkpoint(&self, label: &str) -> Option<String> {
        if *self.permanent_disabled.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
            return None;
        }
        let label200: String = label.chars().take(200).collect();
        match self.commit(&format!("before: {label200}")) {
            Err(SnapshotError::Timeout(m)) => {
                let mut t = self.consecutive_timeouts.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                *t += 1;
                let msg = if *t >= 2 {
                    *self.permanent_disabled.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
                    format!("undo is off for this session: {m}")
                } else {
                    format!("undo is off until the next checkpoint succeeds: {m}")
                };
                *self.disabled.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(msg);
                None
            }
            Err(e) => {
                *self.consecutive_timeouts.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = 0;
                let permanent = *self.permanent_disabled.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let reason = if permanent { "for this session" } else { "until the next checkpoint succeeds" };
                *self.disabled.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(format!("undo is off {reason}: {e}"));
                None
            }
            Ok(commit) => {
                *self.consecutive_timeouts.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = 0;
                *self.disabled.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                let mut entries = self.entries();
                let owner = self
                    .index
                    .parent()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                entries.push(
                    json!({"commit": commit, "label": label200, "time": emptyhand_core::agent::now(), "owner": owner}),
                );
                self.save(&entries);
                Some(commit)
            }
        }
    }

    /// Record the end of a turn, so undo cannot claim later edits as that turn's work.
    pub fn finish(&self, commit: &str, end: &str) {
        let _g = self.locked();
        let mut entries = self.entries();
        for e in entries.iter_mut() {
            if e.get("commit").and_then(Value::as_str) == Some(commit) {
                e["end"] = json!(end);
                e["end_time"] = json!(emptyhand_core::agent::now());
            }
        }
        self.save(&entries);
    }

    fn tree(&self, commit: &str, paths: &[String]) -> Result<BTreeMap<String, Version>> {
        let wanted: BTreeSet<&String> = paths.iter().collect();
        let mut found = BTreeMap::new();
        for chunk in paths.chunks(200) {
            let mut args: Vec<&str> = vec!["ls-tree", "-r", "-z", "--full-tree", commit, "--"];
            args.extend(chunk.iter().map(String::as_str));
            for row in self.git(&args)?.split('\0') {
                let Some((meta, path)) = row.split_once('\t') else { continue };
                if wanted.contains(&path.to_string()) {
                    let mut m = meta.split(' ');
                    let (mode, _, oid) = (m.next().unwrap_or(""), m.next(), m.next().unwrap_or(""));
                    found.insert(path.to_string(), Version::Tree(mode.to_string(), oid.to_string()));
                }
            }
        }
        Ok(found)
    }

    fn blob(&self, oid: &str) -> Result<Vec<u8>> {
        let mut cmd = Command::new("git");
        cmd.args(GIT).arg(format!("--git-dir={}", self.git_dir.display())).args(["cat-file", "blob", oid]);
        clean_env(&mut cmd);
        match run(&mut cmd, Duration::from_secs(TIMEOUT_S)) {
            Ok((true, out, _)) => Ok(out),
            Ok((false, _, err)) => {
                Err(fail(String::from_utf8_lossy(&err).trim().chars().take(500).collect::<String>()))
            }
            Err(e) => Err(fail(e)),
        }
    }

    /// A version's bytes when lines can be merged: not absent, binary, a link or a nested repository.
    fn text(&self, v: Option<&Version>) -> Result<Option<Vec<u8>>> {
        let bytes = match v {
            Some(Version::Tree(mode, oid)) if mode == "100644" || mode == "100755" => Some(self.blob(oid)?),
            Some(Version::Bytes(b)) => Some(b.clone()),
            _ => None,
        };
        Ok(bytes.filter(|b| !b.contains(&0)))
    }

    /// `ours` with the change from `base` to `theirs` applied, or None when they overlap.
    fn merge(
        &self,
        ours: Option<&Version>,
        base: Option<&Version>,
        theirs: Option<&Version>,
    ) -> Result<Option<Vec<u8>>> {
        let texts = [self.text(ours)?, self.text(base)?, self.text(theirs)?];
        if texts.iter().any(Option::is_none) {
            return Ok(None);
        }
        let tmp = std::env::temp_dir().join(format!(
            "emptyhand-merge-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let _ = std::fs::create_dir_all(&tmp);
        let names: Vec<PathBuf> = ["current", "turn-end", "turn-start"].iter().map(|n| tmp.join(n)).collect();
        for (p, t) in names.iter().zip(&texts) {
            let _ = std::fs::write(p, t.as_ref().expect("checked"));
        }
        let mut cmd = Command::new("git");
        cmd.args(GIT).args(["merge-file", "-p"]).args(&names);
        let out = run(&mut cmd, Duration::from_secs(TIMEOUT_S));
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(match out {
            Ok((true, bytes, _)) => Some(bytes),
            _ => None,
        })
    }

    /// What going back before `entries` (oldest first) does to each file they changed. None for checkpoints without
    /// an end. Also returns the commit of the files now.
    pub fn plan(&self, entries: &[Value]) -> Result<Option<(String, Vec<Step>)>> {
        if entries.is_empty()
            || !entries.iter().all(|e| e.get("end").is_some_and(|v| emptyhand_api::py::truthy(Some(v))))
        {
            return Ok(None);
        }
        let s = |e: &Value, k: &str| e.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let f = |e: &Value, k: &str| e.get(k).and_then(Value::as_f64);
        let (first, last) = (&entries[0], &entries[entries.len() - 1]);
        // Checkpoints overlapping across sessions in the same folder: authorship cannot be established.
        let ours: BTreeSet<String> = entries.iter().map(|e| s(e, "commit")).collect();
        if let Some(root) = self.index.parent().and_then(Path::parent)
            && let Ok(rd) = std::fs::read_dir(root)
        {
            for dir in rd.filter_map(|e| e.ok()).map(|e| e.path()) {
                let idx = dir.join("snapshots.json");
                if idx == self.index || !idx.exists() {
                    continue;
                }
                let (Some(others), Some(cfg)) = (
                    std::fs::read(&idx).ok().and_then(|r| serde_json::from_slice::<Value>(&r).ok()),
                    std::fs::read(dir.join("config.json")).ok().and_then(|r| serde_json::from_slice::<Value>(&r).ok()),
                ) else {
                    continue;
                };
                let wd = cfg.get("workdir").and_then(Value::as_str).unwrap_or("/");
                if resolve(Path::new(wd)) != resolve(&self.workdir) {
                    continue;
                }
                let owner = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                for other in others.as_array().into_iter().flatten() {
                    if other.get("owner").and_then(Value::as_str) != Some(owner.as_str())
                        || ours.contains(&s(other, "commit"))
                    {
                        continue;
                    }
                    if f(other, "time").unwrap_or(0.0) < f(last, "end_time").unwrap_or(0.0)
                        && f(other, "end_time").unwrap_or(f64::INFINITY) > f(first, "time").unwrap_or(0.0)
                    {
                        return Err(fail(
                            "Another session overlapped this turn in the same folder. Authorship is ambiguous; \
                                review the diff and restore individual changes in Git, or use separate worktrees for parallel work.",
                        ));
                    }
                }
            }
        }
        let now = self.commit("before safe restore")?;
        let mut owned: BTreeSet<String> = BTreeSet::new();
        for e in entries {
            for (_, p) in
                pairs(&self.git(&["diff", "--name-status", "--no-renames", "-z", &s(e, "commit"), &s(e, "end")])?)
            {
                owned.insert(p);
            }
        }
        let owned: Vec<String> = owned.into_iter().collect();
        let mut commits: BTreeSet<String> = BTreeSet::new();
        commits.insert(now.clone());
        for e in entries {
            commits.insert(s(e, "commit"));
            commits.insert(s(e, "end"));
        }
        let mut trees: BTreeMap<String, BTreeMap<String, Version>> = BTreeMap::new();
        for c in commits {
            let t = self.tree(&c, &owned)?;
            trees.insert(c, t);
        }
        let mut out = Vec::new();
        for path in &owned {
            let mut result: Option<Version> = trees[&now].get(path).cloned();
            let (mut how, mut source) = ("restore".to_string(), now.clone());
            for entry in entries.iter().rev() {
                let before = trees[&s(entry, "commit")].get(path).cloned();
                let after = trees[&s(entry, "end")].get(path).cloned();
                if before == after {
                    continue;
                }
                if result == after {
                    result = before;
                    source = s(entry, "commit");
                    continue;
                }
                match self.merge(result.as_ref(), after.as_ref(), before.as_ref())? {
                    None => {
                        how = "conflict".into();
                        source = s(first, "commit");
                        result = trees[&source].get(path).cloned();
                        break;
                    }
                    Some(m) => {
                        result = Some(Version::Bytes(m));
                        how = "kept".into();
                    }
                }
            }
            let current = trees[&now].get(path);
            let unchanged = result.as_ref() == current
                || matches!(&result, Some(Version::Bytes(b)) if self.text(current)?.as_ref() == Some(b));
            if !unchanged {
                out.push(Step { path: path.clone(), how, result, source });
            }
        }
        Ok(Some((now, out)))
    }

    /// (status, path) for every file that differs between `commit` and the files now.
    pub fn changes_since(&self, commit: &str) -> Result<Vec<(String, String)>> {
        let now = self.commit("now")?;
        Ok(pairs(&self.git(&["diff", "--name-status", "--no-renames", "-z", commit, &now])?))
    }

    /// What changed between `commit` and `to` (the files now when None): files with status and line counts, and the
    /// unified diff cut at `max_chars`. `path` narrows it to a file or folder, `paths` to a list.
    pub fn diff(
        &self,
        commit: &str,
        to: Option<&str>,
        max_chars: usize,
        path: &str,
        paths: &[String],
    ) -> Result<Value> {
        let _g = self.locked();
        let to = match to {
            Some(t) => t.to_string(),
            None => self.commit("now")?,
        };
        let spec: Vec<String> = if !path.is_empty() {
            vec!["--".into(), path.into()]
        } else if !paths.is_empty() {
            std::iter::once("--".to_string()).chain(paths.iter().map(|p| format!(":(literal){p}"))).collect()
        } else {
            Vec::new()
        };
        let with =
            |base: &[&str]| -> Vec<String> { base.iter().map(|s| s.to_string()).chain(spec.iter().cloned()).collect() };
        let a = with(&["diff", "--name-status", "--no-renames", "-z", commit, &to]);
        let status: BTreeMap<String, String> = pairs(&self.git(&a.iter().map(String::as_str).collect::<Vec<_>>())?)
            .into_iter()
            .map(|(s, p)| (p, s))
            .collect();
        let mut files = Vec::new();
        let b = with(&["diff", "--numstat", "--no-renames", "-z", commit, &to]);
        for row in self.git(&b.iter().map(String::as_str).collect::<Vec<_>>())?.split('\0') {
            let Some((added, rest)) = row.split_once('\t') else { continue };
            let Some((deleted, p)) = rest.split_once('\t') else { continue };
            if !p.is_empty() {
                files.push(json!({"path": p, "status": status.get(p).cloned().unwrap_or_else(|| "M".into()), "binary": added == "-",
                                  "added": added.parse::<u64>().unwrap_or(0), "deleted": deleted.parse::<u64>().unwrap_or(0)}));
            }
        }
        let patch = if max_chars > 0 {
            let c = with(&["diff", "--no-renames", "--no-color", "--no-ext-diff", "--unified=3", commit, &to]);
            self.git(&c.iter().map(String::as_str).collect::<Vec<_>>())?
        } else {
            String::new()
        };
        let cut = patch.chars().count() > max_chars;
        Ok(
            json!({"commit": commit, "to": to, "files": files, "patch": emptyhand_api::py::take_chars(&patch, max_chars), "cut": cut}),
        )
    }

    /// Take back the last turn's edits and drop its checkpoint. Returns (checkpoint, changes), or None.
    pub fn undo(&self, require_end: bool, force: bool) -> Result<Option<(Value, Changes)>> {
        let entries = self.entries();
        let Some(last) = entries.last().cloned() else { return Ok(None) };
        let _g = self.locked();
        let planned = self.plan(std::slice::from_ref(&last))?;
        if require_end && planned.is_none() {
            return Err(fail(
                "This checkpoint has no recorded turn end. Its authorship cannot be established; inspect the \
                             diff and restore individual files in Git instead.",
            ));
        }
        let commit = last.get("commit").and_then(Value::as_str).unwrap_or("").to_string();
        let changes = match planned {
            None => self.restore_inner(&commit, None)?,
            Some((now, steps)) => self.apply(&now, &steps, force)?,
        };
        self.save(&entries[..entries.len() - 1]);
        Ok(Some((last, changes)))
    }

    /// Rewind: take back the edits of the turns from `commit` on; it and the later checkpoints are dropped.
    pub fn restore_to(&self, commit: &str, require_end: bool, force: bool) -> Result<Vec<(String, String)>> {
        let _g = self.locked();
        let entries = self.entries();
        let at = entries
            .iter()
            .position(|e| e.get("commit").and_then(Value::as_str) == Some(commit))
            .unwrap_or(entries.len());
        let planned = self.plan(&entries[at..])?;
        if require_end && planned.is_none() {
            return Err(fail("These checkpoints have no recorded turn end. Use Git to restore reviewed files."));
        }
        let changes = match planned {
            None => self.restore_inner(commit, None)?,
            Some((now, steps)) => self.apply(&now, &steps, force)?,
        };
        self.save(&entries[..at]);
        Ok(changes)
    }

    /// What rewinding to `commit` would do to each file, without doing it.
    pub fn preview_restore_to(&self, commit: &str) -> Result<Vec<Value>> {
        let _g = self.locked();
        let entries = self.entries();
        let at = entries
            .iter()
            .position(|e| e.get("commit").and_then(Value::as_str) == Some(commit))
            .unwrap_or(entries.len());
        let Some((now, steps)) = self.plan(&entries[at..])? else {
            return Err(fail("These checkpoints have no recorded turn end. Use Git to restore reviewed files."));
        };
        let paths: Vec<String> = steps.iter().map(|s| s.path.clone()).collect();
        let current = self.tree(&now, &paths)?;
        self.check_restore(
            &steps
                .iter()
                .map(|s| (status(current.get(&s.path), s.result.as_ref()).to_string(), s.path.clone()))
                .collect::<Vec<_>>(),
        )?;
        let mut stats: BTreeMap<String, Value> = BTreeMap::new();
        let sources: BTreeSet<String> =
            steps.iter().filter(|s| !matches!(s.result, Some(Version::Bytes(_)))).map(|s| s.source.clone()).collect();
        for source in sources {
            let ps: Vec<String> = steps
                .iter()
                .filter(|s| s.source == source && !matches!(s.result, Some(Version::Bytes(_))))
                .map(|s| s.path.clone())
                .collect();
            let d = self.diff(&now, Some(&source), 0, "", &ps)?;
            for f in d["files"].as_array().into_iter().flatten() {
                stats.insert(f["path"].as_str().unwrap_or("").to_string(), f.clone());
            }
        }
        let mut files = Vec::new();
        for s in &steps {
            let mut row = json!({"path": s.path, "status": status(current.get(&s.path), s.result.as_ref()), "kept": s.how == "kept",
                                 "conflict": s.how == "conflict", "binary": false, "added": 0, "deleted": 0});
            if let Some(Version::Bytes(b)) = &s.result {
                let old = self.text(current.get(&s.path))?.unwrap_or_default();
                let (a, d) = counts(&old, b);
                row["added"] = json!(a);
                row["deleted"] = json!(d);
            } else if let Some(st) = stats.get(&s.path) {
                for k in ["binary", "added", "deleted"] {
                    row[k] = st[k].clone();
                }
            }
            files.push(row);
        }
        Ok(files)
    }

    fn apply(&self, now: &str, steps: &[Step], force: bool) -> Result<Vec<(String, String)>> {
        let conflicts: Vec<String> = steps.iter().filter(|s| s.how == "conflict").map(|s| s.path.clone()).collect();
        if !conflicts.is_empty() && !force {
            return Err(SnapshotError::Conflict(conflicts));
        }
        let paths: Vec<String> = steps.iter().map(|s| s.path.clone()).collect();
        let current = self.tree(now, &paths)?;
        let changes: Vec<(String, String)> = steps
            .iter()
            .map(|s| (status(current.get(&s.path), s.result.as_ref()).to_string(), s.path.clone()))
            .collect();
        self.check_restore(&changes)?;
        let mut by_source: Vec<(String, Vec<String>)> = Vec::new();
        for s in steps {
            match &s.result {
                None => self.remove(&s.path),
                Some(Version::Bytes(b)) => {
                    self.clear_dir(&s.path);
                    let target = self.workdir.join(&s.path);
                    if let Some(p) = target.parent() {
                        let _ = std::fs::create_dir_all(p);
                    }
                    std::fs::write(&target, b).map_err(|e| fail(e.to_string()))?;
                }
                Some(Version::Tree(..)) => {
                    self.clear_dir(&s.path);
                    match by_source.iter_mut().find(|(src, _)| *src == s.source) {
                        Some((_, v)) => v.push(s.path.clone()),
                        None => by_source.push((s.source.clone(), vec![s.path.clone()])),
                    }
                }
            }
        }
        for (source, ps) in by_source {
            for chunk in ps.chunks(200) {
                let mut args: Vec<&str> = vec!["checkout", &source, "--"];
                args.extend(chunk.iter().map(String::as_str));
                self.git(&args)?;
            }
        }
        *self.overwritten.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            if conflicts.is_empty() { None } else { Some((now.to_string(), conflicts)) };
        Ok(changes)
    }

    /// Put back only `paths`, of the files that changed since `commit`; the checkpoint stays.
    pub fn restore_paths(&self, commit: &str, paths: &[String]) -> Result<Vec<(String, String)>> {
        let _g = self.locked();
        let changes: Vec<(String, String)> =
            self.changes_since(commit)?.into_iter().filter(|(_, p)| paths.contains(p)).collect();
        self.restore_inner(commit, Some(changes))
    }

    /// Put back every file that changed since `commit`.
    pub fn restore(&self, commit: &str) -> Result<Vec<(String, String)>> {
        let _g = self.locked();
        self.restore_inner(commit, None)
    }

    /// Gitlinks save commit IDs, not the repositories that a directory replacement would erase.
    fn check_restore(&self, changes: &[(String, String)]) -> Result<()> {
        let check = |dir: &Path| -> Result<()> {
            if std::fs::symlink_metadata(dir.join(".git")).is_ok() {
                let rel =
                    dir.strip_prefix(&self.workdir).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
                return Err(fail(format!(
                    "Cannot restore files: nested Git repository at {rel}. The checkpoint does not contain \
                    its files or history. No files were changed; checkpoints were kept. Restore other files individually or \
                    use Git for this repository."
                )));
            }
            Ok(())
        };
        let mut checked: BTreeSet<PathBuf> = BTreeSet::new();
        for (_, path) in changes {
            let target = self.workdir.join(path);
            let mut parent = target.parent();
            while let Some(p) = parent {
                if p == self.workdir || checked.contains(p) || !p.starts_with(&self.workdir) {
                    break;
                }
                check(p)?;
                checked.insert(p.to_path_buf());
                parent = p.parent();
            }
            let is_link = std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_symlink());
            if target.is_dir() && !is_link {
                let mut stack = vec![target.clone()];
                while let Some(d) = stack.pop() {
                    check(&d)?;
                    let rd = std::fs::read_dir(&d).map_err(|e| {
                        fail(format!("Cannot check restore paths: {e}. No files were changed; checkpoints were kept."))
                    })?;
                    for e in rd.filter_map(|e| e.ok()) {
                        if e.file_type().is_ok_and(|t| t.is_dir()) {
                            stack.push(e.path());
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn remove(&self, path: &str) {
        let target = self.workdir.join(path);
        let is_link = std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_symlink());
        if target.is_dir() && !is_link {
            let _ = std::fs::remove_dir_all(&target);
        } else {
            let _ = std::fs::remove_file(&target);
        }
        let mut parent = target.parent().map(Path::to_path_buf);
        while let Some(p) = parent {
            if p == self.workdir || !p.is_dir() || std::fs::read_dir(&p).map(|mut r| r.next().is_some()).unwrap_or(true)
            {
                break;
            }
            let _ = std::fs::remove_dir(&p);
            parent = p.parent().map(Path::to_path_buf);
        }
    }

    fn clear_dir(&self, path: &str) {
        let target = self.workdir.join(path);
        let is_link = std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_symlink());
        if target.is_dir() && !is_link {
            let _ = std::fs::remove_dir_all(&target);
        }
    }

    fn restore_inner(&self, commit: &str, changes: Option<Vec<(String, String)>>) -> Result<Vec<(String, String)>> {
        let changes = match changes {
            Some(c) => c,
            None => self.changes_since(commit)?,
        };
        self.check_restore(&changes)?;
        let mut to_checkout: Vec<String> = Vec::new();
        for (st, path) in &changes {
            if st == "A" {
                self.remove(path);
            } else {
                self.clear_dir(path);
                to_checkout.push(path.clone());
            }
        }
        for chunk in to_checkout.chunks(200) {
            let mut args: Vec<&str> = vec!["checkout", commit, "--"];
            args.extend(chunk.iter().map(String::as_str));
            self.git(&args)?;
        }
        Ok(changes)
    }
}

/// Lines added and removed between two texts (difflib's opcodes on lines).
fn counts(old: &[u8], new: &[u8]) -> (usize, usize) {
    let split =
        |b: &[u8]| -> Vec<Vec<u8>> { String::from_utf8_lossy(b).lines().map(|l| l.as_bytes().to_vec()).collect() };
    let (a, b) = (split(old), split(new));
    // longest common subsequence of lines: what difflib's matching blocks find in practice for these sizes
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] { dp[i + 1][j + 1] + 1 } else { dp[i + 1][j].max(dp[i][j + 1]) };
        }
    }
    let common = dp[0][0] as usize;
    (m - common, n - common)
}
