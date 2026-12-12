//! What the agent does, as it scrolls up: your messages on a band (`› …`), the model's replies as Markdown hanging
//! off the turn's thread, each run of commands folded into one summary line once it is done (a failed one stays in
//! sight with the end of its output), notices, and the turn's receipt closing the thread ("✓ Worked for 12s").
//!
//! The renderer is an observer on the runtime: it never changes what the model sees. It prints blocks to the log,
//! each built at the width it is drawn at, so a resize lays it all out again.

use crate::log::{Build, Ctx, Log};
use crate::markdown;
use crate::text::{self, Line, Spans, St, clean, fit, width, wrap};
use emptyhand_api::py;
use serde_json::{Map, Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Obj = Map<String, Value>;

pub const PIPE: &str = " │";
pub const BRANCH: &str = " ├─ ";
pub const CLOSE: &str = " ╰─ ";
pub const INDENT: &str = " │    ";
const FAILED_LINES: usize = 8;
const FAILED_SHOWN: usize = 3;
const WAIT_NOTE_S: f64 = 5.0;
pub const STOPPED: &str = "[stopped]";
pub const THINKING: &[&str] = &["titles", "full", "off"];

/// A body drawn beside a mark: its lines at a width.
pub type Body = Arc<dyn Fn(usize) -> Vec<Line> + Send + Sync>;

pub fn text_body(spans: Spans) -> Body {
    Arc::new(move |w| wrap(&spans, w))
}

pub fn plain_body(st: St, text: &str) -> Body {
    text_body(vec![(st, text.to_string())])
}

pub fn md_body(text: &str) -> Body {
    let text = text.to_string();
    Arc::new(move |w| markdown::render(&text, w))
}

/// `body` drawn beside `mark` (before its first line) and `rest` (before the others; blank by default), with no
/// blank lines above or below and no trailing spaces; each line says where its text starts, for a copy.
pub fn gutter(mark: Spans, body: Body, rest: Option<Spans>) -> Build {
    let mark_w: usize = mark.iter().map(|(_, t)| width(t)).sum();
    let rest = rest.unwrap_or_else(|| vec![(St::PLAIN, " ".repeat(mark_w))]);
    Arc::new(move |ctx: &Ctx| gutter_lines(&mark, &rest, &body, ctx.width))
}

pub fn gutter_lines(mark: &Spans, rest: &Spans, body: &Body, cols: usize) -> Vec<Line> {
    let mark_w: usize = mark.iter().map(|(_, t)| width(t)).sum();
    let mut rows = body(cols.saturating_sub(mark_w).max(10));
    while rows.first().is_some_and(|l| l.spans.is_empty()) {
        rows.remove(0);
    }
    while rows.last().is_some_and(|l| l.spans.is_empty()) {
        rows.pop();
    }
    rows.into_iter()
        .enumerate()
        .map(|(i, mut r)| {
            if r.join.is_none() {
                r.trim_end();
            }
            let mut line = Line::new(if i == 0 { mark.clone() } else { rest.clone() });
            line.extend(r.spans);
            line.text_start = Some(mark_w);
            line.join = r.join;
            line
        })
        .collect()
}

fn lines_build(lines: Vec<Line>) -> Build {
    Arc::new(move |_: &Ctx| lines.clone())
}

fn rule(t: &str) -> (St, String) {
    (St::fg("rule"), t.to_string())
}

/// A bash result as (output, succeeded, status such as "2.0s" or "exit 1 · 2.0s").
pub fn bash_parts(result: &str) -> (String, bool, String) {
    let (body, tail) = match result.rsplit_once('\n') {
        Some((b, t)) => (b.to_string(), t.to_string()),
        None => (String::new(), result.to_string()),
    };
    let (body, tail) = if tail.starts_with('[') { (body, tail) } else { (result.to_string(), String::new()) };
    let ok = tail.starts_with("[exit 0");
    let parts: Vec<&str> =
        if tail.is_empty() { vec!["not run"] } else { tail.trim_matches(['[', ']']).split(", ").collect() };
    let status = if ok { parts[1..].join(" · ") } else { parts.join(" · ") };
    (body, ok, status)
}

const IRREGULAR: &[(&str, &str)] = &[
    ("being", "was"),
    ("beginning", "began"),
    ("breaking", "broke"),
    ("bringing", "brought"),
    ("building", "built"),
    ("buying", "bought"),
    ("catching", "caught"),
    ("choosing", "chose"),
    ("coming", "came"),
    ("cutting", "cut"),
    ("dealing", "dealt"),
    ("digging", "dug"),
    ("doing", "did"),
    ("drawing", "drew"),
    ("feeling", "felt"),
    ("finding", "found"),
    ("getting", "got"),
    ("giving", "gave"),
    ("going", "went"),
    ("having", "had"),
    ("hitting", "hit"),
    ("holding", "held"),
    ("keeping", "kept"),
    ("knowing", "knew"),
    ("laying", "laid"),
    ("leading", "led"),
    ("leaving", "left"),
    ("letting", "let"),
    ("losing", "lost"),
    ("making", "made"),
    ("meaning", "meant"),
    ("meeting", "met"),
    ("paying", "paid"),
    ("putting", "put"),
    ("reading", "read"),
    ("running", "ran"),
    ("saying", "said"),
    ("seeing", "saw"),
    ("seeking", "sought"),
    ("selling", "sold"),
    ("sending", "sent"),
    ("setting", "set"),
    ("shooting", "shot"),
    ("showing", "showed"),
    ("sitting", "sat"),
    ("speaking", "spoke"),
    ("spending", "spent"),
    ("splitting", "split"),
    ("standing", "stood"),
    ("sticking", "stuck"),
    ("taking", "took"),
    ("teaching", "taught"),
    ("telling", "told"),
    ("thinking", "thought"),
    ("understanding", "understood"),
    ("winning", "won"),
    ("writing", "wrote"),
];
const NOT_VERBS: &[&str] = &[
    "anything",
    "billing",
    "ceiling",
    "evening",
    "everything",
    "morning",
    "nothing",
    "pricing",
    "something",
    "spring",
    "string",
    "thing",
    "things",
];

/// "Clarifying the task" -> "Clarified the task": a reasoning step's title once the step is over. Only a leading
/// -ing word changes (and one joined to it by "and" or "or").
pub fn past_tense(title: &str) -> String {
    fn past(word: &str) -> Option<String> {
        let low = word.to_lowercase();
        if !low.ends_with("ing")
            || low.chars().count() < 5
            || !low.chars().all(char::is_alphabetic)
            || NOT_VERBS.contains(&low.as_str())
        {
            return None;
        }
        let mut done = None;
        for prefix in ["", "re", "un", "over", "out", "mis", "under"] {
            if let Some(stem) = low.strip_prefix(prefix)
                && let Some((_, p)) = IRREGULAR.iter().find(|(k, _)| *k == stem)
            {
                done = Some(format!("{prefix}{p}"));
                break;
            }
        }
        let done = done.unwrap_or_else(|| {
            let stem = &low[..low.len() - 3];
            let second_last = stem.chars().rev().nth(1);
            if stem.ends_with('y') && second_last.is_some_and(|c| !"aeiou".contains(c)) {
                format!("{}ied", &stem[..stem.len() - 1])
            } else if stem.ends_with('e') {
                format!("{stem}d")
            } else {
                format!("{stem}ed")
            }
        });
        Some(if word.chars().next().is_some_and(char::is_uppercase) {
            let mut c = done.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        } else {
            done
        })
    }
    let mut words: Vec<String> = title.split(' ').map(str::to_string).collect();
    let Some(first) = words.first().and_then(|w| past(w)) else { return title.to_string() };
    words[0] = first;
    for i in 1..words.len().saturating_sub(1) {
        if (words[i] == "and" || words[i] == "or")
            && let Some(j) = past(&words[i + 1])
        {
            words[i + 1] = j;
        }
    }
    words.join(" ")
}

const KINDS: &[(&str, &str, &str, &str, &str)] = &[
    ("search", "Searching for", "Searched for", "pattern", "patterns"),
    ("read", "Reading", "Read", "file", "files"),
    ("list", "Listing", "Listed", "directory", "directories"),
    ("run", "Running", "Ran", "shell command", "shell commands"),
];

/// Whether `command` writes a file (not /dev/null or another descriptor): `cat > f << EOF` writes, it does not read.
fn writes(command: &str) -> bool {
    let b: Vec<char> = command.chars().collect();
    for i in 0..b.len() {
        if b[i] == '>' && (i == 0 || !(b[i - 1].is_ascii_digit() || b[i - 1] == '&')) {
            let mut j = i + 1;
            if j < b.len() && b[j] == '>' {
                j += 1;
            }
            while j < b.len() && b[j].is_whitespace() {
                j += 1;
            }
            let rest: String = b[j..].iter().collect();
            if j < b.len()
                && !rest.starts_with('&')
                && !(rest.starts_with("/dev/null")
                    && rest[9..].chars().next().is_none_or(|c| !c.is_alphanumeric() && c != '_'))
                && !b[j].is_whitespace()
            {
                return true;
            }
        }
    }
    let words: Vec<&str> = command.split_whitespace().collect();
    if words.contains(&"tee") || command.contains(" -delete") || command.contains(" -exec") {
        return true;
    }
    for (i, w) in words.iter().enumerate() {
        if *w == "sed" {
            let mut k = i + 1;
            while k < words.len() && words[k].starts_with('-') && words[k] != "-i" {
                k += 1;
            }
            if words.get(k) == Some(&"-i") || words.get(k).is_some_and(|w| w.starts_with("-i")) {
                return true;
            }
        }
    }
    false
}

/// search, read, list or run, from the first command that is not a cd or an export. What writes a file is run.
pub fn command_kind(command: &str) -> &'static str {
    if writes(command) {
        return "run";
    }
    let mut segs: Vec<String> = vec![String::new()];
    let chars: Vec<char> = command.trim().chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let two: String = chars[i..(i + 2).min(chars.len())].iter().collect();
        if two == "&&" || two == "||" {
            segs.push(String::new());
            i += 2;
        } else if chars[i] == ';' || chars[i] == '|' || chars[i] == '\n' {
            segs.push(String::new());
            i += 1;
        } else {
            segs.last_mut().expect("one").push(chars[i]);
            i += 1;
        }
    }
    for seg in segs {
        let words: Vec<&str> = seg.split_whitespace().collect();
        if words.is_empty() || ["cd", "export", "set", "source", ".", "pushd", "popd"].contains(&words[0]) {
            continue;
        }
        let first = if words.len() > 1 && words[0] == "git" && words[1] == "grep" { "git grep" } else { words[0] };
        return if ["grep", "rg", "ag", "ack", "find", "fd", "git grep"].contains(&first) {
            "search"
        } else if ["cat", "head", "tail", "less", "more", "nl", "wc", "bat"].contains(&first) {
            "read"
        } else if ["ls", "tree", "du", "exa", "eza"].contains(&first) {
            "list"
        } else {
            "run"
        };
    }
    "run"
}

/// "Read 2 files, ran 1 shell command", or while one runs "Reading 2 files, running 1 shell command…".
pub fn summary_text(commands: &[String], active: bool) -> Spans {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for c in commands {
        let k = command_kind(c);
        match counts.iter_mut().find(|(n, _)| *n == k) {
            Some(e) => e.1 += 1,
            None => counts.push((k, 1)),
        }
    }
    let mut out: Spans = Vec::new();
    let mut i = 0;
    for (kind, doing, did, one, many) in KINDS {
        let Some((_, n)) = counts.iter().find(|(k, _)| k == kind) else { continue };
        let verb = if active { *doing } else { *did };
        let verb = if i == 0 { verb.to_string() } else { format!(", {}{}", verb[..1].to_lowercase(), &verb[1..]) };
        out.push((St::PLAIN, format!("{verb} ")));
        out.push((St::PLAIN.bold(), n.to_string()));
        out.push((St::PLAIN, format!(" {}", if *n == 1 { one } else { many })));
        i += 1;
    }
    if active {
        out.push((St::PLAIN, "…".into()));
    }
    out
}

/// The last `limit` lines of a command's output, where a failure says why; what is left out is counted first.
pub fn tail_lines(body: &str, limit: usize, hint: &str) -> Vec<String> {
    let lines: Vec<&str> = body.trim_end_matches('\n').lines().collect();
    if lines.len() <= limit {
        return lines.into_iter().map(str::to_string).collect();
    }
    std::iter::once(format!("… +{} earlier lines{hint}", lines.len() - limit + 1))
        .chain(lines[lines.len() - (limit - 1)..].iter().map(|s| s.to_string()))
        .collect()
}

/// The shell commands between two other things on the thread, shown as one summary line once done.
#[derive(Default)]
pub struct Commands {
    pub calls: Vec<(String, Value, Option<String>)>, // command, args, result (None while it runs)
    pub done: bool,
    pub block: Option<usize>,
}

/// What a running command has written: shared with the blocks that draw it whole (ctrl+o).
#[derive(Default)]
pub struct ToolFile(pub Mutex<Option<String>>);

impl ToolFile {
    pub fn output_so_far(&self) -> String {
        let path = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let text = path
            .and_then(|p| std::fs::read(p).ok())
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        if text.starts_with("$ ")
            && let Some((_, rest)) = text.split_once('\n')
        {
            rest.to_string()
        } else {
            text
        }
    }
}

fn header_parts(name: &str, args: &Value, room: usize) -> Spans {
    if name == "bash" {
        let cmd = clean(&py::str_or_empty(args.get("command")));
        let lines: Vec<&str> = cmd.trim().lines().collect();
        let lines = if lines.is_empty() { vec![""] } else { lines };
        let mut notes: Spans = Vec::new();
        if lines.len() > 1 {
            notes
                .push((St::fg("dim"), format!(" +{} line{}", lines.len() - 1, if lines.len() > 2 { "s" } else { "" })));
        }
        if let Some(t) = args.get("timeout_s").filter(|t| py::truthy(Some(t))).and_then(py::float_of) {
            notes.push((St::fg("dim"), format!(" · timeout {}", text::duration(t))));
        }
        let room = room as isize - 2 - notes.iter().map(|(_, t)| t.chars().count() as isize).sum::<isize>();
        let mut out = vec![(St::fg("shell"), "$ ".to_string()), (St::PLAIN, fit(lines[0], room.max(12) as usize))];
        out.extend(notes);
        return out;
    }
    let shown = fit(&clean(&py::dumps(args, false)), room.saturating_sub(name.chars().count() + 2).max(12));
    vec![(St::PLAIN.bold(), name.to_string()), (St::PLAIN, format!("({shown})"))]
}

/// A branch of the thread: the tool call, and on its right what came of it (on a very wide terminal the right edge is
/// column 110, so the outcome stays within sight of the call).
pub fn header(
    cols: usize,
    name: &str,
    args: &Value,
    meta: Option<(St, String)>,
    parts: Option<Spans>,
    lead: &str,
) -> Line {
    let edge = cols.min(110).saturating_sub(1);
    let mut t = Line::default();
    t.push(St::fg("rule"), lead);
    let meta_w = meta.as_ref().map_or(0, |(_, m)| width(m) + 2);
    let room = edge.saturating_sub(width(lead) + meta_w);
    for (st, piece) in parts.unwrap_or_else(|| header_parts(name, args, room)) {
        t.push(st, piece);
    }
    if let Some((st, m)) = meta {
        let pad = edge.saturating_sub(t.width() + width(&m)).max(2);
        t.push(St::PLAIN, " ".repeat(pad));
        t.push(st, m);
    }
    t
}

fn elbow(cols: usize, lines: &[String], st: St, indent: &str) -> Vec<Line> {
    lines
        .iter()
        .map(|l| {
            let mut line = Line::styled(St::fg("rule"), indent);
            line.push(st, fit(&clean(l), cols.saturating_sub(INDENT.chars().count() + 1).max(20)));
            line.text_start = Some(width(indent));
            line
        })
        .collect()
}

fn failure(cols: usize, c: &(String, Value, Option<String>), live: bool) -> Vec<Line> {
    let (body, _, status) = bash_parts(c.2.as_deref().unwrap_or(""));
    let mut out = vec![header(cols, "bash", &c.1, Some((St::fg("err"), status)), None, &format!("{PIPE}    "))];
    let hint = if !live {
        ""
    } else if cols >= 56 {
        " (ctrl+o for all of it)"
    } else {
        " (ctrl+o)"
    };
    for line in tail_lines(&body, FAILED_LINES, hint) {
        let mut l = Line::styled(St::fg("rule"), &format!("{PIPE}      "));
        l.push(St::fg("dim"), fit(&clean(&line), cols.saturating_sub(9).max(20)));
        out.push(l);
    }
    out
}

/// The summary line of a run of commands; with ctrl+o every command with its status and whole output.
fn group_lines(cols: usize, g: &Commands, expanded: bool, tool_file: &ToolFile) -> Vec<Line> {
    if expanded {
        return group_detail(cols, g, tool_file);
    }
    let commands: Vec<String> = g.calls.iter().map(|c| c.0.clone()).collect();
    let running = g.calls.last().is_some_and(|c| c.2.is_none());
    let mut line = summary_text(&commands, running);
    if !running {
        line = line.into_iter().map(|(s, t)| (s.patch(St::fg("dim")), t)).collect();
    }
    let failed: Vec<&(String, Value, Option<String>)> =
        g.calls.iter().filter(|c| c.2.as_deref().is_some_and(|r| r != STOPPED && !bash_parts(r).1)).collect();
    if !failed.is_empty() {
        line.push((St::fg("err"), format!(" · {} failed", failed.len())));
    }
    if g.calls.iter().any(|c| c.2.as_deref() == Some(STOPPED)) {
        line.push((St::fg("dim"), " · stopped".into()));
    }
    let mut out = gutter_lines(&vec![rule(BRANCH)], &vec![rule(&format!("{PIPE}  "))], &text_body(line), cols);
    for c in failed.iter().take(FAILED_SHOWN) {
        out.extend(failure(cols, c, true));
    }
    if failed.len() > FAILED_SHOWN {
        let lead = vec![rule(&format!("{PIPE}    "))];
        out.extend(gutter_lines(
            &lead,
            &lead,
            &plain_body(
                St::fg("dim"),
                &format!("… and {} more failed (ctrl+o for every command)", failed.len() - FAILED_SHOWN),
            ),
            cols,
        ));
    }
    out
}

fn group_detail(cols: usize, g: &Commands, tool_file: &ToolFile) -> Vec<Line> {
    let mut out = Vec::new();
    let n = g.calls.len();
    for (i, c) in g.calls.iter().enumerate() {
        if i > 0 {
            out.push(Line::styled(St::fg("rule"), PIPE));
        }
        let (body, ok) = match &c.2 {
            None => {
                out.push(header(cols, "bash", &c.1, Some((St::fg("accent"), "running".into())), None, BRANCH));
                (if i + 1 == n { tool_file.output_so_far() } else { String::new() }, true)
            }
            Some(r) => {
                let (body, ok, status) = bash_parts(r);
                out.push(header(
                    cols,
                    "bash",
                    &c.1,
                    Some((if ok { St::fg("dim") } else { St::fg("err") }, status)),
                    None,
                    BRANCH,
                ));
                (body, ok)
            }
        };
        let _ = ok;
        for line in py::str_or_empty(c.1.get("command")).trim().lines().skip(1) {
            let mut l = Line::styled(St::fg("rule"), &format!("{PIPE}  "));
            l.push(
                St::PLAIN,
                fit(&clean(&format!("  {}", text::expand_tabs(line, 4))), cols.saturating_sub(5).max(20)),
            );
            out.push(l);
        }
        if c.2.is_none() && body.trim().is_empty() {
            continue;
        }
        let mut lines: Vec<String> = body.trim_end_matches('\n').lines().map(str::to_string).collect();
        if lines.is_empty() {
            lines.push("(no output)".into());
        }
        if lines.len() > 500 {
            let more = lines.len() - 500;
            lines.truncate(500);
            lines.push(format!("… +{more} lines"));
        }
        out.extend(elbow(cols, &lines, St::fg("dim"), INDENT));
    }
    out
}

/// What the model is doing, for the activity line.
pub struct Doing {
    pub doing: String,
    pub tool: Option<(String, Value)>,
    pub phase_t0: Instant,
    pub stream_chars: usize,
    pub tool_file: Option<String>,
}

pub struct Renderer {
    pub log: Arc<Log>,
    open: Option<&'static str>,
    partial: String,
    md: Vec<String>,
    fence: bool,
    in_reply: bool,
    pub thinking: String,
    summary: String,
    summary_shown: usize,
    pub printed: bool,
    pub in_turn: bool,
    pub last_kind: Option<String>,
    phase: Option<&'static str>,
    pub phase_t0: Instant,
    pub tool: Option<(String, Value)>,
    title: Option<String>,
    pub last_output: Option<(Build, String)>,
    pub group: Option<Arc<Mutex<Commands>>>,
    pub expanded: Arc<AtomicBool>,
    pub stream_chars: usize,
    retrying: Option<String>,
    retry_until: f64,
    heard: bool,
    pub server: String,
    pub tool_file: Arc<ToolFile>,
    tail_cache: (Option<(String, u64, u64)>, Vec<String>),
    call_state: Option<(usize, bool, Option<String>, bool, usize)>,
    pub workdir: std::path::PathBuf,
}

impl Renderer {
    pub fn new(log: Arc<Log>, thinking: &str, workdir: &std::path::Path) -> Renderer {
        Renderer {
            log,
            open: None,
            partial: String::new(),
            md: Vec::new(),
            fence: false,
            in_reply: false,
            thinking: if THINKING.contains(&thinking) { thinking.to_string() } else { "titles".into() },
            summary: String::new(),
            summary_shown: 0,
            printed: false,
            in_turn: false,
            last_kind: None,
            phase: None,
            phase_t0: Instant::now(),
            tool: None,
            title: None,
            last_output: None,
            group: None,
            expanded: Arc::new(AtomicBool::new(false)),
            stream_chars: 0,
            retrying: None,
            retry_until: 0.0,
            heard: false,
            server: "the server".into(),
            tool_file: Arc::new(ToolFile::default()),
            tail_cache: (None, Vec::new()),
            call_state: None,
            workdir: workdir.to_path_buf(),
        }
    }

    fn print(&self, tag: &'static str, build: Build) -> usize {
        self.log.print(tag, build)
    }

    pub fn print_lines(&self, lines: Vec<Line>) {
        self.print("", lines_build(lines));
    }

    /// What the model is doing right now: the reasoning step by its title, else writing, running a command, or
    /// thinking; a retry counts down; a call nothing has come back for yet says it waits for the server.
    pub fn doing(&self) -> String {
        if self.tool.as_ref().is_some_and(|(n, _)| n == "bash") {
            return "Running".into();
        }
        if let Some(r) = &self.retrying {
            let left = (self.retry_until - emptyhand_core::agent::now()).ceil() as i64;
            return if left > 0 { format!("Retrying in {left}s · {r}") } else { format!("Retrying now · {r}") };
        }
        if self.phase == Some("thinking") && !self.heard && self.phase_t0.elapsed().as_secs_f64() > WAIT_NOTE_S {
            return format!("Waiting for {} to answer", self.server);
        }
        self.title
            .clone()
            .unwrap_or_else(|| if self.phase == Some("writing") { "Writing".into() } else { "Thinking".into() })
    }

    /// The last lines the running command has written so far (read from its output file, at most every 0.2 s).
    pub fn live_tail(&mut self, limit: usize) -> Vec<String> {
        let path = self.tool_file.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let Some(path) = path else { return Vec::new() };
        if limit == 0 {
            return Vec::new();
        }
        let Ok(meta) = std::fs::metadata(&path) else { return Vec::new() };
        let tick = (emptyhand_core::agent::now() * 5.0) as u64;
        let key = (path.clone(), meta.len(), tick);
        if self.tail_cache.0.as_ref() != Some(&key) {
            use std::io::{Read, Seek, SeekFrom};
            let mut text = String::new();
            if let Ok(mut f) = std::fs::File::open(&path) {
                let _ = f.seek(SeekFrom::Start(meta.len().saturating_sub(16384)));
                let mut raw = Vec::new();
                let _ = f.read_to_end(&mut raw);
                text = String::from_utf8_lossy(&raw).into_owned();
            }
            if meta.len() <= 16384
                && let Some((_, args)) = &self.tool
            {
                let prefix = format!("$ {}\n", py::str_or_empty(args.get("command")));
                if let Some(r) = text.strip_prefix(&prefix) {
                    text = r.to_string();
                }
            }
            let lines: Vec<String> = text
                .replace("\r\n", "\n")
                .trim_end_matches('\n')
                .split('\n')
                .map(|l| l.rsplit('\r').next().unwrap_or("").to_string())
                .filter(|l| !l.trim().is_empty())
                .collect();
            self.tail_cache = (Some(key), if text.trim().is_empty() { Vec::new() } else { lines });
        }
        let v = &self.tail_cache.1;
        v[v.len().saturating_sub(limit)..].to_vec()
    }

    pub fn doing_state(&self) -> Doing {
        Doing {
            doing: self.doing(),
            tool: self.tool.clone(),
            phase_t0: self.phase_t0,
            stream_chars: self.stream_chars,
            tool_file: self.tool_file.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone(),
        }
    }

    // ---- layout helpers ---------------------------------------------------------------------------------------- //
    pub fn gap(&mut self, kind: &str, aside: bool) {
        // something said aside leaves a running command's line to finish where it is
        let running = self.group.as_ref().is_some_and(|g| {
            g.lock().unwrap_or_else(std::sync::PoisonError::into_inner).calls.iter().any(|c| c.2.is_none())
        });
        if !(aside && running) {
            self.end_group();
        }
        if kind != "reply" {
            self.in_reply = false;
        }
        if self.printed {
            self.print_lines(vec![if self.in_turn { Line::styled(St::fg("rule"), PIPE) } else { Line::default() }]);
        }
        self.printed = true;
        self.last_kind = Some(kind.to_string());
    }

    /// End the thread with its closing branch: the turn's receipt, or what went wrong.
    pub fn close_turn(&mut self, text: Spans) {
        self.close_line();
        self.gap("done", false);
        self.print("", gutter(vec![rule(CLOSE)], text_body(text), None));
        self.in_turn = false;
    }

    fn lead(&self) -> Spans {
        if self.in_turn { vec![rule(&format!("{PIPE}  "))] } else { vec![(St::PLAIN, "  ".into())] }
    }

    fn threaded(&self, body: Body, lead: Option<Spans>) -> Build {
        let lead = lead.unwrap_or_else(|| self.lead());
        gutter(lead.clone(), body, Some(lead))
    }

    // ---- streamed text ----------------------------------------------------------------------------------------- //
    pub fn close_line(&mut self) {
        if let Some(kind) = self.open.take() {
            if !self.partial.is_empty() {
                let p = std::mem::take(&mut self.partial);
                self.emit(&p, kind);
            }
            self.partial.clear();
        }
        self.flush_md();
    }

    fn flush_md(&mut self) {
        if self.md.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.md).join("\n");
        self.fence = false;
        self.reply(&text, None);
    }

    pub fn reply(&mut self, text: &str, mark_style: Option<St>) {
        let rest = vec![rule(&format!("{PIPE}  "))];
        let mark = if self.in_reply {
            self.print_lines(vec![Line::styled(St::fg("rule"), PIPE)]);
            rest.clone()
        } else {
            self.gap("reply", false);
            self.in_reply = true;
            let mut m = vec![rule(BRANCH)];
            if let Some(st) = mark_style {
                m.push((st, "✓ ".into()));
            }
            m
        };
        self.print("", gutter(mark, md_body(text), Some(rest)));
        self.last_kind = Some("reply".into());
    }

    fn write(&mut self, text: &str, kind: &'static str) {
        if self.open != Some(kind) {
            self.close_line();
            self.open = Some(kind);
        }
        if kind == "text" {
            self.phase = Some("writing");
        }
        self.partial.push_str(text);
        while let Some(at) = self.partial.find('\n') {
            let line = self.partial[..at].to_string();
            self.partial.drain(..=at);
            self.emit(&line, kind);
        }
    }

    /// Reply text is drawn as Markdown a block at a time: at a blank line, or when a code fence closes.
    fn emit(&mut self, line: &str, kind: &str) {
        if kind == "reasoning" {
            self.flush_md();
            if !line.trim().is_empty() {
                let b = self
                    .threaded(plain_body(St::fg("dim").italic(), &clean(line)), Some(vec![rule(&format!("{PIPE} "))]));
                self.print("", b);
            }
            return;
        }
        let stripped = line.trim();
        if stripped.starts_with("```") || stripped.starts_with("~~~") {
            self.md.push(line.to_string());
            self.fence = !self.fence;
            if !self.fence {
                self.flush_md();
            }
        } else if self.fence {
            self.md.push(line.to_string());
        } else if stripped.is_empty() {
            self.flush_md();
        } else {
            self.md.push(line.to_string());
        }
    }

    fn retry(&mut self, data: &Obj, fallback: bool) {
        self.partial.clear();
        self.open = None;
        self.md.clear();
        self.fence = false;
        self.summary.clear();
        self.summary_shown = 0;
        self.title = None;
        if let Some((mark, printed, last_kind, in_reply, chars)) = self.call_state.clone() {
            self.printed = printed;
            self.last_kind = last_kind;
            self.in_reply = in_reply;
            self.stream_chars = chars;
            self.log.drop_from(mark);
        }
        let reason = py::str_or_empty(data.get("reason"));
        let status = if py::truthy(data.get("status")) {
            format!("HTTP {}", py::str_of(data.get("status")))
        } else if reason.contains("cut") {
            "connection cut".into()
        } else if reason.contains("refused") {
            "connection refused".into()
        } else if reason.contains("answer") || reason.contains("reach") {
            "no answer".into()
        } else if reason.is_empty() {
            "failed".into()
        } else {
            reason.clone()
        };
        let mut detail = py::str_or_empty(data.get("detail"));
        if reason.contains("refused") && !py::truthy(data.get("status")) {
            detail = format!("is the server running at {}?", self.server);
        }
        let mut retrying = if detail.is_empty() { status } else { format!("{status}: {detail}") };
        if py::truthy(data.get("waiting_for_network")) {
            retrying = format!("Waiting for network · {retrying}");
        }
        if !fallback {
            let attempt = data.get("attempt").and_then(py::int_of).unwrap_or(1);
            retrying += &match data.get("max_retries").filter(|v| !v.is_null()) {
                Some(m) => format!(
                    " · {} retry {attempt}/{}",
                    data.get("layer").map_or_else(|| "stream".into(), |l| py::str_of(Some(l))),
                    py::str_of(Some(m))
                ),
                None => format!(" · attempt {}", attempt + 1),
            };
        }
        self.retry_until =
            data.get("retry_at").and_then(py::float_of).filter(|v| *v > 0.0).unwrap_or_else(|| {
                emptyhand_core::agent::now() + data.get("wait_s").and_then(py::float_of).unwrap_or(0.0)
            });
        if fallback {
            self.notice(&retrying, "warn");
        }
        self.retrying = Some(retrying);
    }

    /// The runtime's observer.
    pub fn observe(&mut self, kind: &str, data: &Obj) {
        match kind {
            "model_call" => {
                self.settle(true);
                self.in_reply = false;
                self.retrying = None;
                self.heard = false;
                self.phase = Some("thinking");
                self.phase_t0 = Instant::now();
                self.call_state =
                    Some((self.log.mark(), self.printed, self.last_kind.clone(), self.in_reply, self.stream_chars));
            }
            "retry" => self.retry(data, false),
            "transport_fallback" => {
                let mut d = Obj::new();
                d.insert("reason".into(), data.get("message").cloned().unwrap_or(json!("")));
                d.insert("detail".into(), data.get("detail").cloned().unwrap_or(json!("")));
                d.insert("wait_s".into(), json!(0));
                self.retry(&d, true);
            }
            "stream" => {
                self.retrying = None;
                self.heard = true;
                let event = py::str_or_empty(data.get("event"));
                let d = data.get("data").cloned().unwrap_or(json!({}));
                let delta = py::str_or_empty(d.get("delta"));
                match event.as_str() {
                    "response.output_text.delta" => {
                        self.settle(true);
                        self.stream_chars += delta.chars().count();
                        self.write(&delta, "text");
                    }
                    "response.reasoning_summary_part.added" => self.settle(true),
                    "response.reasoning_summary_text.delta" => {
                        self.stream_chars += delta.chars().count();
                        self.summary.push_str(&delta);
                        self.find_title(false);
                    }
                    "response.reasoning_summary_part.done" => self.find_title(true),
                    "response.output_item.done" | "response.completed" => {
                        self.settle(true);
                        if self.open.is_some() {
                            self.close_line();
                        }
                    }
                    _ => {}
                }
            }
            "tool_start" => {
                self.settle(true);
                *self.tool_file.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                    data.get("output").and_then(Value::as_str).map(str::to_string);
                self.tail_cache = (None, Vec::new());
                self.tool_start(&py::str_or_empty(data.get("name")), data.get("args").cloned().unwrap_or(json!({})));
            }
            "tool_end" => self.tool_end(
                &py::str_or_empty(data.get("name")),
                data.get("args").cloned().unwrap_or(json!({})),
                &py::str_of(data.get("result")),
            ),
            "compaction" | "compaction_failed" => {
                let note = emptyhand_session::export::compaction_note(data);
                self.notice(&note, if py::truthy(data.get("error")) { "warn" } else { "dim" });
            }
            "transcript_edit" => {
                if py::truthy(data.get("viewed")) {
                    self.images_viewed(data)
                } else {
                    self.context_edit(data)
                }
            }
            "delivered" => self.user(&py::str_or_empty(data.get("text")), &[]),
            _ => {}
        }
    }

    /// Reasoning summaries arrive as "**Title**" and a paragraph: while the step is under way its title is the
    /// activity line; a summary without a bold title gets its first line once complete.
    fn find_title(&mut self, final_: bool) {
        if self.title.is_some() {
            return;
        }
        let s = self.summary.trim_start();
        let lead = self.summary.len() - s.len();
        if let Some(rest) = s.strip_prefix("**")
            && let Some(end) = rest.find("**")
        {
            let title = rest[..end].trim().to_string();
            if !title.is_empty() {
                let after = lead + 2 + end + 2;
                let ws = self.summary[after..].len() - self.summary[after..].trim_start().len();
                self.title = Some(title);
                self.summary_shown = after + ws;
                return;
            }
        }
        if final_ && !self.summary.trim().is_empty() {
            let first = self.summary.trim().lines().next().unwrap_or("").to_string();
            let at = self.summary.find(&first).unwrap_or(0) + first.len();
            self.title = Some(first.chars().take(100).collect());
            self.summary_shown = at;
        }
    }

    /// A reasoning step has ended: the interactive conversation leaves thinking out unless /thinking full is set;
    /// full adds the past-tense title and the paragraph.
    pub fn settle(&mut self, finished: bool) {
        self.find_title(true);
        let title = self.title.take();
        let body = self.summary.get(self.summary_shown..).unwrap_or("").trim().to_string();
        self.summary.clear();
        self.summary_shown = 0;
        let Some(title) = title else { return };
        if self.thinking != "full" {
            return;
        }
        self.close_line();
        self.gap("reasoning", false);
        let t = clean(&if finished { past_tense(&title) } else { title });
        self.print_lines(vec![Line::raw(&format!(" ◇ {t}"))]);
        for line in body.lines().filter(|l| !l.trim().is_empty()) {
            let b =
                self.threaded(plain_body(St::fg("dim").italic(), &clean(line)), Some(vec![rule(&format!("{PIPE} "))]));
            self.print("", b);
        }
    }

    // ---- people ------------------------------------------------------------------------------------------------ //
    /// Your message on a shaded band across the full width (its end kept in sight when long).
    pub fn user(&mut self, text: &str, attachments: &[String]) {
        self.close_line();
        self.gap("user", false);
        let mut lines: Vec<String> = text.lines().map(clean).collect();
        if lines.is_empty() {
            lines.push(String::new());
        }
        if lines.len() > 12 {
            let n = lines.len();
            let mut kept: Vec<String> = lines[..6].to_vec();
            kept.push(format!("… {} more lines", n - 9));
            kept.extend(lines[n - 3..].iter().cloned());
            lines = kept;
        }
        let mut body: Spans = vec![(St::PLAIN.bold(), lines.join("\n"))];
        for label in attachments {
            body.push((St::fg("dim"), format!("\n⎿  {label}")));
        }
        let body = text_body(body);
        self.print(
            "user",
            Arc::new(move |ctx: &Ctx| {
                let mut out = gutter_lines(
                    &vec![(St::fg("accent").bold(), " › ".into())],
                    &vec![(St::PLAIN, "   ".into())],
                    &body,
                    ctx.width,
                );
                for l in &mut out {
                    l.underlay(St::PLAIN.on("band"));
                    l.pad_to(ctx.width, St::PLAIN.on("band"));
                }
                out
            }),
        );
        self.in_turn = true;
    }

    /// A slash command as it was typed: not on a band and not the start of a turn.
    pub fn command(&mut self, text: &str) {
        self.close_line();
        self.gap("command", true);
        self.print(
            "",
            gutter(vec![(St::fg("accent").bold(), " › ".into())], plain_body(St::PLAIN, &clean(text)), None),
        );
    }

    pub fn shell(&mut self, command: &str, rc: i32, output: &str, keep: usize) {
        self.gap("shell", false);
        let mut head = Line::styled(St::fg("shell").bold(), " ! ");
        head.push(St::fg("shell"), clean(command));
        let head_b = lines_build(vec![head]);
        self.print("", Arc::clone(&head_b));
        let indent = if self.in_turn { INDENT.to_string() } else { " ".repeat(INDENT.chars().count()) };
        self.output_lines(output, if rc == 0 { String::new() } else { format!("exit {rc}") }, &indent, keep);
        self.last_output = Some((head_b, output.to_string()));
    }

    /// A command's answer, indented under it (beside the thread while a turn is under way).
    pub fn info(&mut self, body: Body, kind: &str) {
        self.close_line();
        let lead = self.lead();
        self.print("", gutter(lead.clone(), body, Some(lead)));
        self.printed = true;
        self.last_kind = Some(kind.to_string());
    }

    pub fn say(&mut self, text: &str, style: &str) {
        self.info(plain_body(St::named(style), &clean(text)), "info");
    }

    pub fn notice(&mut self, text: &str, style: &str) {
        self.close_line();
        self.gap("notice", true);
        let b = self.threaded(plain_body(St::named(style), &clean(text)), None);
        self.print("", b);
    }

    pub fn interrupted(&mut self) {
        if let Some(g) = &self.group {
            let mut g = g.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(last) = g.calls.last_mut()
                && last.2.is_none()
            {
                last.2 = Some(STOPPED.into());
            }
        }
        // the command that was stopped never ends on its own: the next turn's activity line must not say it runs
        self.tool = None;
        *self.tool_file.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.settle(false);
        self.close_turn(vec![
            (St::fg("err"), "Interrupted".into()),
            (St::fg("dim"), " · tell the model what to do instead".into()),
        ]);
    }

    // ---- tools ------------------------------------------------------------------------------------------------- //
    pub fn tool_start(&mut self, name: &str, args: Value) {
        self.close_line();
        self.tool = Some((name.to_string(), args.clone()));
        self.phase = Some("tool");
        self.phase_t0 = Instant::now();
        if name != "bash" {
            return;
        }
        let g = match &self.group {
            Some(g) => Arc::clone(g),
            None => {
                self.gap("tool", false);
                let g = Arc::new(Mutex::new(Commands::default()));
                let (gb, expanded, tf) = (Arc::clone(&g), Arc::clone(&self.expanded), Arc::clone(&self.tool_file));
                let n = self.print(
                    "",
                    Arc::new(move |ctx: &Ctx| {
                        let g = gb.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        group_lines(ctx.width, &g, expanded.load(Ordering::SeqCst), &tf)
                    }),
                );
                g.lock().unwrap_or_else(std::sync::PoisonError::into_inner).block = Some(n);
                self.group = Some(Arc::clone(&g));
                g
            }
        };
        let block = {
            let mut gg = g.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            gg.calls.push((py::str_or_empty(args.get("command")), args, None));
            gg.block
        };
        if let Some(n) = block {
            self.log.changed(n);
        }
    }

    pub fn tool_end(&mut self, name: &str, args: Value, result: &str) {
        self.tool = None;
        self.phase = Some("thinking");
        self.phase_t0 = Instant::now();
        *self.tool_file.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.heard = true;
        if name == "bash" {
            if let Some(g) = &self.group {
                let block = {
                    let mut gg = g.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(c) = gg.calls.iter_mut().find(|c| c.2.is_none()) {
                        c.2 = Some(result.to_string());
                    }
                    gg.block
                };
                let (_, ok, status) = bash_parts(result);
                let a = args.clone();
                self.last_output = Some((
                    Arc::new(move |ctx: &Ctx| {
                        vec![header(
                            ctx.width,
                            "bash",
                            &a,
                            Some((if ok { St::fg("dim") } else { St::fg("err") }, status.clone())),
                            None,
                            BRANCH,
                        )]
                    }),
                    result.to_string(),
                ));
                if let Some(n) = block {
                    self.log.changed(n);
                }
            }
            return;
        }
        let lines: Vec<String> = result.lines().take(3).map(str::to_string).collect();
        self.result(name, args, false, lines);
    }

    /// The run of commands is over: it becomes its summary line.
    pub fn end_group(&mut self) {
        let Some(g) = self.group.take() else { return };
        let block = {
            let mut gg = g.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            gg.done = true;
            gg.block
        };
        if let Some(n) = block {
            self.log.changed(n);
        }
    }

    fn result(&mut self, name: &str, args: Value, ok: bool, lines: Vec<String>) {
        self.gap("tool", false);
        let (n, a) = (name.to_string(), args);
        self.print(
            "",
            Arc::new(move |ctx: &Ctx| {
                vec![header(
                    ctx.width,
                    &n,
                    &a,
                    if ok { None } else { Some((St::fg("err"), "failed".into())) },
                    None,
                    BRANCH,
                )]
            }),
        );
        let st = if ok { St::fg("dim") } else { St::fg("err") };
        self.print("", Arc::new(move |ctx: &Ctx| elbow(ctx.width, &lines, st, INDENT)));
    }

    fn output_lines(&mut self, body: &str, status: String, indent: &str, keep: usize) {
        let mut lines: Vec<String> = body.trim_end_matches('\n').lines().map(str::to_string).collect();
        if lines.len() > keep {
            let (head, tail) = (keep / 2, keep - keep / 2 - 1);
            let more = format!("… +{} lines (ctrl+o for all of it)", lines.len() - head - tail);
            let mut kept: Vec<String> = lines[..head].to_vec();
            kept.push(more);
            kept.extend(lines[lines.len() - tail..].iter().cloned());
            lines = kept;
        }
        if lines.is_empty() {
            lines.push("(no output)".into());
        }
        let indent = indent.to_string();
        self.print(
            "",
            Arc::new(move |ctx: &Ctx| {
                let mut out = elbow(ctx.width, &lines, St::fg("dim"), &indent);
                if !status.is_empty() {
                    let mut l = Line::styled(St::fg("rule"), &indent);
                    l.push(St::fg("err"), clean(&status));
                    out.push(l);
                }
                out
            }),
        );
    }

    /// ctrl+o without the full screen's fold: the last command's whole output.
    pub fn expand_last_inline(&mut self) {
        let Some((head, text)) = self.last_output.clone() else { return };
        self.close_line();
        self.gap("expand", false);
        self.print("", head);
        let lines: Vec<String> = text.trim_end_matches('\n').lines().map(str::to_string).collect();
        self.print("", Arc::new(move |ctx: &Ctx| elbow(ctx.width, &lines, St::fg("dim"), INDENT)));
    }

    fn context_edit(&mut self, data: &Obj) {
        self.close_line();
        self.gap("edit", false);
        let mut t = Line::raw(" ◆ ");
        t.push(
            St::PLAIN.bold(),
            if data.get("when").and_then(Value::as_str) == Some("between turns") {
                "You edited the context"
            } else {
                "The model edited its own context"
            },
        );
        t.push(St::fg("dim"), " · ");
        t.push(St::PLAIN, emptyhand_session::export::edit_note(data));
        self.print_lines(vec![t]);
    }

    fn images_viewed(&mut self, data: &Obj) {
        self.close_line();
        self.gap("tool", false);
        let t0 = data.get("tokens_before").and_then(py::int_of).unwrap_or(0);
        let t1 = data.get("tokens_after_est").filter(|v| !v.is_null()).and_then(py::float_of);
        let meta = match t1 {
            Some(t1) if t0 != 0 => Some((
                St::fg("dim"),
                format!(
                    "≈{}{} tokens",
                    if t1 >= t0 as f64 { "+" } else { "-" },
                    emptyhand_session::export::kfmt((t1 - t0 as f64).abs())
                ),
            )),
            _ => None,
        };
        let viewed = data.get("viewed").and_then(Value::as_array).cloned().unwrap_or_default();
        let parts = vec![
            (St::fg("accent"), "◉ ".to_string()),
            (St::PLAIN, format!("Viewed {}", emptyhand_session::export::viewed_note(&viewed))),
        ];
        self.print(
            "",
            Arc::new(move |ctx: &Ctx| {
                vec![header(ctx.width, "view_image", &json!({}), meta.clone(), Some(parts.clone()), BRANCH)]
            }),
        );
    }

    // ---- replay of a resumed session --------------------------------------------------------------------------- //
    fn cut_note(&mut self) {
        let b = self.threaded(
            plain_body(
                St::fg("dim"),
                "… the rest of this reply was not kept in the log (sessions before this version cut long replies)",
            ),
            Some(vec![rule(&format!("{PIPE}  "))]),
        );
        self.print("", b);
    }

    pub fn replay(&mut self, d: &std::path::Path, e: &Obj) {
        let k = py::str_or_empty(e.get("kind"));
        let args = e.get("args").cloned().unwrap_or(json!({}));
        let truncated = args.get("_truncated").is_some();
        match k.as_str() {
            "user" => {
                let n = e.get("images").and_then(py::int_of).unwrap_or(0);
                let att = if n > 0 { vec![format!("{n} image{}", if n != 1 { "s" } else { "" })] } else { Vec::new() };
                self.user(&py::str_or_empty(e.get("text")), &att);
            }
            "assistant" => {
                self.close_line();
                self.in_reply = false;
                self.write(&(py::str_or_empty(e.get("text")) + "\n"), "text");
                self.close_line();
                if py::truthy(e.get("partial")) {
                    self.cut_note();
                }
            }
            "finish" => {
                self.in_reply = false;
                let s = py::str_or_empty(e.get("summary"));
                if !s.trim().is_empty() {
                    self.reply(&s, Some(St::fg("ok")));
                }
                if py::truthy(e.get("partial")) {
                    self.cut_note();
                }
            }
            "edit" => {
                let mut d = Obj::new();
                d.insert("when".into(), json!(if py::truthy(e.get("you")) { "between turns" } else { "" }));
                for key in
                    ["before", "after", "tokens_before", "tokens_after_est", "images_before", "images_after", "viewed"]
                {
                    d.insert(key.into(), e.get(key).cloned().unwrap_or(Value::Null));
                }
                if py::truthy(d.get("viewed")) { self.images_viewed(&d) } else { self.context_edit(&d) }
            }
            "compaction" | "compaction_failed" => {
                let note = emptyhand_session::export::compaction_note(e);
                self.notice(&note, if py::truthy(e.get("error")) { "warn" } else { "dim" });
            }
            "interrupt" => self.interrupted(),
            "turn_end" if !matches!(e.get("status").and_then(Value::as_str), None | Some("replied" | "done")) => {
                let t = format!("{}: {}", py::str_of(e.get("status")), py::str_or_empty(e.get("summary")));
                self.close_turn(vec![(St::fg("err"), t.trim_end_matches([':', ' ']).to_string())]);
            }
            "bash" if py::truthy(e.get("stopped")) && !py::truthy(e.get("result")) && !truncated => {
                self.tool_start("bash", args.clone());
                self.tool_end("bash", args, STOPPED);
            }
            "bash" if py::truthy(e.get("result")) && !truncated => {
                let r = e.get("result").cloned().unwrap_or(json!({}));
                let tail = if py::truthy(r.get("killed")) {
                    format!("[killed after {}s timeout]", py::str_of(r.get("duration_s")))
                } else {
                    format!(
                        "[exit {}, {:.1}s]",
                        py::str_of(r.get("exit_code")),
                        r.get("duration_s").and_then(py::float_of).unwrap_or(0.0)
                    )
                };
                self.tool_start("bash", args.clone());
                let out = emptyhand_session::export::bash_output(d, e);
                self.tool_end("bash", args, &format!("{}\n{tail}", out.trim_end_matches('\n')));
            }
            "bash" | "apply_patch" | "view_image" => {
                let r = e.get("result").cloned().unwrap_or(json!({}));
                let ok = if k == "bash" {
                    r.get("exit_code").and_then(py::int_of) == Some(0) && !py::truthy(r.get("killed"))
                } else {
                    r.get("ok") != Some(&json!(false))
                };
                self.gap("tool", false);
                let a = if truncated { json!({"command": args["_truncated"]}) } else { args };
                let fail = !(ok && py::truthy(Some(&r)));
                self.print(
                    "",
                    Arc::new(move |ctx: &Ctx| {
                        vec![header(
                            ctx.width,
                            &k,
                            &a,
                            if fail { Some((St::fg("err"), "failed".into())) } else { None },
                            None,
                            BRANCH,
                        )]
                    }),
                );
            }
            _ => {}
        }
    }

    /// Drawn whole while expanded: every run of commands with each command's whole output.
    pub fn set_expanded(&self, on: bool) {
        self.expanded.store(on, Ordering::SeqCst);
    }

    pub fn is_expanded(&self) -> bool {
        self.expanded.load(Ordering::SeqCst)
    }
}

/// Seconds until `t` as a Duration (0 when past).
pub fn until(t: f64) -> Duration {
    Duration::from_secs_f64((t - emptyhand_core::agent::now()).max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn past_tense_changes_only_a_leading_ing_word() {
        assert_eq!(past_tense("Clarifying the task"), "Clarified the task");
        assert_eq!(past_tense("Reading and writing files"), "Read and wrote files");
        assert_eq!(past_tense("Making a plan"), "Made a plan");
        assert_eq!(past_tense("Nothing to do"), "Nothing to do");
        assert_eq!(past_tense("Rewriting it"), "Rewrote it");
        assert_eq!(past_tense("Copying"), "Copied");
    }

    #[test]
    fn a_command_that_writes_a_file_is_not_summed_up_as_reading_it() {
        assert_eq!(command_kind("cat > notes.txt << EOF"), "run");
        assert_eq!(command_kind("cat a.txt 2>/dev/null"), "read");
        assert_eq!(command_kind("cd src && rg foo"), "search");
        assert_eq!(command_kind("ls -la"), "list");
        assert_eq!(command_kind("sed -i s/a/b/ f"), "run");
        assert_eq!(command_kind("git grep x"), "search");
    }

    #[test]
    fn summaries_count_by_kind() {
        let s: String = summary_text(&["cat a".into(), "cat b".into(), "make".into()], false)
            .iter()
            .map(|(_, t)| t.as_str())
            .collect();
        assert_eq!(s, "Read 2 files, ran 1 shell command");
        let s: String = summary_text(&["rg x".into()], true).iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(s, "Searching for 1 pattern…");
    }

    #[test]
    fn bash_results_split_into_output_and_status() {
        assert_eq!(bash_parts("hi\n[exit 0, 0.1s]"), ("hi".into(), true, "0.1s".into()));
        assert_eq!(bash_parts("boom\n[exit 2, 1.0s]"), ("boom".into(), false, "exit 2 · 1.0s".into()));
        assert_eq!(bash_parts(STOPPED), (String::new(), false, "stopped".into()));
    }

    #[test]
    fn a_turn_reads_as_a_thread() {
        let log = Arc::new(Log::default());
        log.set_size(60, 20, false);
        let mut r = Renderer::new(Arc::clone(&log), "titles", std::path::Path::new("."));
        r.user("hi", &[]);
        let mut d = Obj::new();
        d.insert("event".into(), json!("response.output_text.delta"));
        d.insert("data".into(), json!({"delta": "hello there\n\nsecond para"}));
        r.observe("model_call", &Obj::new());
        r.observe("stream", &d);
        let mut t = Obj::new();
        t.insert("name".into(), json!("bash"));
        t.insert("args".into(), json!({"command": "cat a.txt"}));
        r.observe("tool_start", &t);
        t.insert("result".into(), json!("x\n[exit 0, 0.1s]"));
        r.observe("tool_end", &t);
        r.close_line();
        r.close_turn(vec![(St::fg("ok"), "✓ ".into()), (St::fg("dim"), "Worked for 1s".into())]);
        let text: Vec<String> = log.lines().iter().map(Line::plain).collect();
        assert_eq!(
            text,
            [
                " › hi".to_string() + &" ".repeat(55),
                " │".into(),
                " ├─ hello there".into(),
                " │".into(),
                " │  second para".into(),
                " │".into(),
                " ├─ Read 1 file".into(),
                " │".into(),
                " ╰─ ✓ Worked for 1s".into()
            ]
        );
    }
}
