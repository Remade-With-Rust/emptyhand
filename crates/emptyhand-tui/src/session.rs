//! The interactive session: the input stays at the bottom while the model works in a background thread. Enter while
//! it works sends a message for its next step; Esc or Ctrl-C stops the turn; Ctrl-D quits when idle.

use crate::input::{FileIndex, History};
use crate::log::Log;
use crate::meter;
use crate::prompt::{Host, InputArea, Read};
use crate::render::{PIPE, Renderer, plain_body};
use crate::screen::Screen;
use crate::style;
use crate::text::{self, Line, Spans, St, fit, width};
use emptyhand_api::{Cancel, py};
use emptyhand_core::agent::{Agent, Inbox, now};
use emptyhand_session::snapshots::Snapshots;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

pub type Obj = Map<String, Value>;
/// Images to send, as (label, bytes).
pub type Images = Vec<(String, Vec<u8>)>;

pub const COMMAND_GROUPS: &[(&str, &[(&str, &str)])] = &[
    (
        "Conversation",
        &[
            ("/diff", "file changes since your last message (/diff all: since the first; /diff PATH: one file)"),
            ("/undo", "put the files back as they were before your last message"),
            ("/copy", "copy the model's last reply (/copy 2: the one before it; /copy code: a code block in it)"),
            ("/fork", "copy this conversation into a new session and go on there (also /branch)"),
            ("/context", "open the model's editable transcript in $EDITOR"),
            ("/thinking", "show the model's reasoning summaries (full) or leave them out"),
            ("/export", "save this session as a web page (or Markdown: /export notes.md)"),
        ],
    ),
    (
        "Session",
        &[
            ("/new", "start a new session in this directory"),
            ("/resume", "switch to an earlier session (ctrl+a: every folder's; ctrl+r renames, ctrl+d deletes)"),
            ("/rename", "give this session a title"),
            ("/status", "model, credentials, context and cost of this session"),
            ("/quit", "leave (Ctrl-D also works)"),
        ],
    ),
    (
        "Model",
        &[
            ("/model", "switch the model"),
            ("/effort", "reasoning effort, among those the model takes"),
            ("/usage", "this session's tokens and cost"),
        ],
    ),
    (
        "Setup",
        &[
            ("/login", "save an API key for OpenAI, Anthropic or another service"),
            ("/logout", "remove a saved API key"),
            ("/mcp", "your MCP servers and their tools"),
            ("/skills", "the skills a new session here is told about"),
            ("/theme", "dark or light colours, or auto (the terminal's)"),
            ("/vim", "vim keys in the input, or back to the usual ones"),
            ("/mouse", "turn mouse capture off (the terminal selects) or back on (wheel scrolls, drag copies)"),
            ("/help", "commands and keys"),
        ],
    ),
];
pub const ALIASES: &[(&str, &str)] = &[("/exit", "/quit"), ("/clear", "/new"), ("/branch", "/fork")];
pub const BUSY_OK: &[&str] =
    &["/help", "/status", "/usage", "/thinking", "/theme", "/skills", "/diff", "/copy", "/quit", "/vim", "/mouse"];
const SCROLLBACK_LINES: usize = 5000;
const REPLAY_STEPS: usize = 40;
const TAIL_LINES: usize = 4;

pub fn commands() -> Vec<(String, String)> {
    COMMAND_GROUPS.iter().flat_map(|(_, g)| g.iter().map(|(n, a)| (n.to_string(), a.to_string()))).collect()
}

pub fn command_names() -> Vec<&'static str> {
    COMMAND_GROUPS.iter().flat_map(|(_, g)| g.iter().map(|(n, _)| *n)).collect()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What the screen and the working thread both see.
#[derive(Default)]
pub struct Shared {
    pub busy: AtomicBool,
    pub stopping: AtomicBool,
    pub queued: Mutex<Vec<String>>,
    pub sent_as: Mutex<HashMap<String, String>>,
    pub given_back: Mutex<Vec<String>>,
    pub flash: Mutex<Option<(String, f64)>>,
    pub turn_t0: Mutex<Option<Instant>>,
    /// The reply being streamed, and whether the call has finished (its reply is in the transcript).
    pub said: Mutex<(String, bool)>,
    /// The session's config and meta as last saved, read while a turn holds the agent.
    pub view: Mutex<(Obj, Obj)>,
    pub slam: Mutex<Option<(meter::Slam, Obj)>>,
    pub held: Mutex<Option<Vec<(String, Obj)>>>,
    pub estimate: Mutex<Option<(f64, i64)>>,
    pub titling: AtomicBool,
    pub snap_warned: AtomicBool,
}

/// One session as the screen drives it.
pub struct Core {
    pub dir: PathBuf,
    pub cwd: PathBuf,
    pub agent: Arc<Mutex<Agent>>,
    pub cancel: Cancel,
    pub inbox: Inbox,
    pub snaps: Arc<Snapshots>,
    pub renderer: Arc<Mutex<Renderer>>,
    pub log: Arc<Log>,
    pub shared: Arc<Shared>,
    pub fresh: AtomicBool,
    pub resumed: bool,
}

pub use emptyhand_control::uitext::{context_share, host_of, key_text, plan_text};

pub fn cost_text(meta: &Obj) -> String {
    emptyhand_control::uitext::cost_text(meta, true)
}

/// Events the observer prints only after the context-edit stage closes, held until then.
fn release(shared: &Shared, renderer: &Mutex<Renderer>) {
    let held = lock(&shared.held).take();
    let first = lock(&shared.slam).take().map(|(_, d)| d);
    let Some(held) = held else { return };
    let mut r = lock(renderer);
    if let Some(d) = first {
        r.observe("transcript_edit", &d);
    }
    for (kind, data) in held {
        r.observe(&kind, &data);
    }
}

fn observe(shared: &Arc<Shared>, renderer: &Arc<Mutex<Renderer>>, kind: &str, data: &Obj) {
    crate::trace(&format!("observe {kind}"));
    if kind == "delivered" {
        let mut q = lock(&shared.queued);
        if !q.is_empty() {
            q.remove(0);
        }
    }
    match kind {
        "model_call" => *lock(&shared.said) = (String::new(), false),
        "stream" => {
            let event = py::str_or_empty(data.get("event"));
            if event == "response.output_text.delta" {
                lock(&shared.said).0.push_str(&py::str_or_empty(data.get("data").and_then(|d| d.get("delta"))));
            } else if event == "response.completed" {
                lock(&shared.said).1 = true;
            }
        }
        "tool_start" => lock(&shared.said).1 = true,
        "retry" | "transport_fallback" | "compaction_start" | "compaction" | "compaction_failed" => {
            lock(&shared.said).0.clear()
        }
        _ => {}
    }
    {
        let mut held = lock(&shared.held);
        if kind == "transcript_edit" && held.is_none() && context_edited(shared, data, true) {
            *held = Some(Vec::new());
            return;
        }
        if kind == "transcript_edit" {
            context_edited(shared, data, false);
        }
        if let Some(h) = held.as_mut() {
            h.push((kind.to_string(), data.clone()));
            return;
        }
    }
    lock(renderer).observe(kind, data);
}

/// Until the next request reports usage, the bar shows the runtime's estimate of the edited context; a move big
/// enough to see plays on the stage (true), and the stage's line is printed when it closes.
fn context_edited(shared: &Shared, data: &Obj, play: bool) -> bool {
    let (cfg, meta) = lock(&shared.view).clone();
    let before = level(shared, &cfg, &meta);
    let window = cfg.get("context_window").and_then(py::float_of).filter(|w| *w > 0.0);
    let t1 = data.get("tokens_after_est").filter(|v| !v.is_null()).and_then(py::float_of);
    let (Some(before), Some(window), Some(t1)) = (before, window, t1) else { return false };
    let after = (t1 / window).min(1.0);
    *lock(&shared.estimate) = Some((after, meta.get("last_context_tokens").and_then(py::int_of).unwrap_or(0)));
    if !play || py::truthy(data.get("viewed")) || (after - before).abs() <= 0.005 {
        return false;
    }
    let by_model = data.get("when").and_then(Value::as_str) != Some("between turns");
    *lock(&shared.slam) =
        Some((meter::Slam::new(before, after, &emptyhand_session::export::edit_note(data), by_model), data.clone()));
    true
}

fn level(shared: &Shared, cfg: &Obj, meta: &Obj) -> Option<f64> {
    if let Some((l, at)) = *lock(&shared.estimate)
        && Some(at) == meta.get("last_context_tokens").and_then(py::int_of)
    {
        return Some(l);
    }
    context_share(cfg, meta)
}

impl Core {
    pub fn open(dir: &Path, cwd: &Path, log: Arc<Log>, renderer: Arc<Mutex<Renderer>>) -> Result<Arc<Core>, String> {
        let mut agent = Agent::new(dir);
        agent.io.log_to_stderr = false;
        agent.login_hint = "/login".into();
        agent.io.steerable = true; // someone types here: a message can steer a running response
        emptyhand_session::hooks::attach(&mut agent, dir, cwd);
        let resumed = agent.start()?;
        let fresh = !resumed || agent.items.is_empty();
        let shared = Arc::new(Shared::default());
        *lock(&shared.view) = (agent.cfg.clone(), agent.meta.clone());
        {
            let (s, r) = (Arc::clone(&shared), Arc::clone(&renderer));
            agent.io.observer = Some(Box::new(move |kind: &str, data: &Obj| observe(&s, &r, kind, data)));
            let s = Arc::clone(&shared);
            agent.meta_tap = Some(Box::new(move |cfg: &Obj, meta: &Obj| *lock(&s.view) = (cfg.clone(), meta.clone())));
        }
        let workdir = agent
            .cfg
            .get("workdir")
            .filter(|w| py::truthy(Some(w)))
            .map_or_else(|| cwd.to_path_buf(), |w| PathBuf::from(py::str_of(Some(w))));
        {
            let mut r = lock(&renderer);
            r.workdir = workdir.clone();
            r.server = host_of(agent.cfg.get("api_base"));
        }
        let snaps = Arc::new(Snapshots::new(dir, &workdir));
        let (cancel, inbox) = (agent.cancel_handle(), agent.inbox_handle());
        Ok(Arc::new(Core {
            dir: dir.to_path_buf(),
            cwd: cwd.to_path_buf(),
            agent: Arc::new(Mutex::new(agent)),
            cancel,
            inbox,
            snaps,
            renderer,
            log,
            shared,
            fresh: AtomicBool::new(fresh),
            resumed,
        }))
    }

    pub fn busy(&self) -> bool {
        self.shared.busy.load(Ordering::SeqCst)
    }

    pub fn view(&self) -> (Obj, Obj) {
        lock(&self.shared.view).clone()
    }

    pub fn r(&self) -> MutexGuard<'_, Renderer> {
        lock(&self.renderer)
    }

    pub fn agent(&self) -> MutexGuard<'_, Agent> {
        lock(&self.agent)
    }

    /// The agent's config and meta copied out for the screen (after a change made between turns).
    pub fn refresh_view(&self) {
        let a = self.agent();
        *lock(&self.shared.view) = (a.cfg.clone(), a.meta.clone());
    }

    pub fn trusted(&self) -> bool {
        self.view().0.get("project_instructions") != Some(&json!(false))
    }

    pub fn interrupt(&self) {
        if self.busy() {
            self.shared.stopping.store(true, Ordering::SeqCst);
            self.cancel.cancel();
        }
    }

    pub fn messages(&self) -> Vec<Value> {
        std::fs::read(self.dir.join("messages.json"))
            .ok()
            .and_then(|r| serde_json::from_slice::<Value>(&r).ok())
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
    }

    pub fn save_messages(&self, records: &[Value]) {
        let _ = emptyhand_core::write_json(&self.dir.join("messages.json"), &Value::Array(records.to_vec()));
    }

    /// Before a turn's last lines: let the context-edit stage close (or cut it short) so its line comes first.
    fn wait_stage(&self, cut: bool) {
        if lock(&self.shared.held).is_none() {
            return;
        }
        if cut {
            release(&self.shared, &self.renderer);
            return;
        }
        let deadline = Instant::now() + std::time::Duration::from_secs_f64(meter::TOTAL / meter::FPS + 1.0);
        while lock(&self.shared.held).is_some() && Instant::now() < deadline {
            if lock(&self.shared.slam).as_ref().is_none_or(|(s, _)| s.done()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        release(&self.shared, &self.renderer);
    }

    /// A failed or stopped turn leaves no invisible messages for the next request: they go back into the input.
    pub fn return_pending(&self) {
        let pending: Vec<String> = self.inbox.take_pending(None).into_iter().map(|(t, _)| t).collect();
        let mut queued = std::mem::take(&mut *lock(&self.shared.queued));
        let sent_as = std::mem::take(&mut *lock(&self.shared.sent_as));
        let mut restored = Vec::new();
        for message in pending {
            let at = queued.iter().position(|t| sent_as.get(t).unwrap_or(t) == &message);
            restored.push(match at {
                Some(i) => queued.remove(i),
                None => message,
            });
        }
        if !restored.is_empty() {
            let firsts: Vec<String> =
                restored.iter().map(|t| t.lines().next().unwrap_or("").chars().take(60).collect()).collect();
            self.r().info(
                plain_body(St::fg("dim"), &format!("Not sent: {} · back in the input", firsts.join(" / "))),
                "info",
            );
            lock(&self.shared.given_back).push(restored.join("\n\n"));
        }
    }

    /// The turn's end, as the browser records it: undo and rewind then take back only the turn's own edits.
    fn finish_snapshot(&self) {
        if self.snaps.disabled().is_some() {
            return;
        }
        let entries = self.snaps.entries();
        if let Some(last) = entries.last()
            && last.get("end").is_none_or(|e| !py::truthy(Some(e)))
        {
            let commit = py::str_or_empty(last.get("commit"));
            if let Ok(d) = self.snaps.diff(&commit, None, 0, "", &[]) {
                self.snaps.finish(&commit, &py::str_or_empty(d.get("to")));
            }
        }
    }

    /// Run one turn (in the working thread). False when it was interrupted or failed.
    fn send(&self, text: &str, images: &[(String, Vec<u8>)]) -> bool {
        let mut agent = self.agent();
        let session_lock = match agent.lock() {
            Ok(l) => l,
            Err(_) => {
                drop(agent);
                self.r().close_turn(vec![(
                    St::fg("err"),
                    "The model is working on this session in another Emptyhand window or terminal; \
                                                        your message was not sent."
                        .into(),
                )]);
                return false;
            }
        };
        agent.sync(); // turns run meanwhile by another Emptyhand on this session come first
        let (at, sent) = (agent.items.len(), now());
        let label = fit(text.trim().lines().next().unwrap_or(""), 80);
        // the files' checkpoint is taken while the model is first called: commands wait for it, the model does not
        let gate = Arc::new(emptyhand_core::agent::Gate::default());
        let ready = {
            let (snaps, gate, dir, asked) =
                (Arc::clone(&self.snaps), Arc::clone(&gate), self.dir.clone(), py::take_chars(text, 4000).to_string());
            std::thread::Builder::new()
                .name("emptyhand-snapshot".into())
                .spawn(move || {
                    let commit = snaps.checkpoint(&label);
                    let path = dir.join("messages.json");
                    let mut records: Vec<Value> = std::fs::read(&path)
                        .ok()
                        .and_then(|r| serde_json::from_slice::<Value>(&r).ok())
                        .and_then(|v| v.as_array().cloned())
                        .unwrap_or_default();
                    records.push(json!({"items": at, "commit": commit, "text": asked, "time": sent}));
                    let _ = emptyhand_core::write_json(&path, &Value::Array(records));
                    gate.open();
                })
                .ok()
        };
        if ready.is_none() {
            gate.open();
        }
        agent.tools_gate = Some(Arc::clone(&gate));
        let mut parts = Vec::new();
        for (_, data) in images {
            let _ = emptyhand_session::export::store_image(&self.dir, data);
            if let Some(p) = emptyhand_control::control::image_part(data) {
                parts.push(p);
            }
        }
        let mut text = text.to_string();
        if self.fresh.swap(false, Ordering::SeqCst) {
            let trusted = agent.cfg.get("project_instructions") != Some(&json!(false));
            let no_servers: &[String] = &[];
            let names = (agent.tools_only() || agent.mcp_native()).then_some(no_servers);
            let index = if names.is_none() { emptyhand_control::mcp_tools::settings_index() } else { None };
            text = emptyhand_session::context_block_indexed(&self.cwd, trusted, names, index.as_deref()) + &text;
        }
        let t0 = Instant::now();
        crate::trace("submit");
        let result = agent.submit(&text, parts);
        while !gate.wait(std::time::Duration::from_secs(1)) {}
        agent.tools_gate = None;
        crate::trace("submitted");
        let elapsed = t0.elapsed().as_secs_f64();
        let Ok((status, summary)) = result else {
            // what the person read of a stopped reply is what the model goes on from, as in the browser
            let (said, done) = std::mem::take(&mut *lock(&self.shared.said));
            let cut = if done { String::new() } else { said.trim().to_string() };
            let kept =
                if cut.is_empty() { None } else { emptyhand_control::control::said_item(agent.provider.name(), &cut) };
            if kept.is_some() {
                agent.journal("assistant", json!({"text": cut}));
            }
            crate::trace("interrupted");
            agent.interrupted();
            if let Some(k) = kept {
                agent.items.push(k);
                agent.save_transcript(true);
                agent.save_meta();
            }
            drop(session_lock);
            drop(agent);
            crate::trace("stage");
            self.wait_stage(true);
            crate::trace("render interrupted");
            self.r().interrupted();
            crate::trace("return pending");
            self.return_pending();
            return false;
        };
        let (window, used) = (
            agent.cfg.get("context_window").and_then(py::float_of),
            agent.meta.get("last_context_tokens").and_then(py::float_of).unwrap_or(0.0),
        );
        drop(session_lock);
        drop(agent);
        crate::trace("finish snapshot");
        self.finish_snapshot();
        crate::trace("finished snapshot");
        if let Some(why) = self.snaps.disabled()
            && !self.shared.snap_warned.swap(true, Ordering::SeqCst)
        {
            self.r().notice(&why, "warn");
        }
        self.wait_stage(false); // a context edit just before the end plays out first
        {
            let mut r = self.r();
            r.settle(true);
            r.close_line();
        }
        let payload = json!({"session": self.dir.file_name().map(|n| n.to_string_lossy().into_owned()),
                             "cwd": emptyhand_core::home::shown(&self.cwd), "status": status, "elapsed_s": (elapsed * 10.0).round() / 10.0});
        emptyhand_session::hooks::run_event("post_turn", payload.as_object().expect("object"), Some(&self.cwd), false);
        let done = status == "replied" || status == "done";
        if status == "context_full" {
            self.r().close_turn(vec![(St::fg("err"), format!("The conversation no longer fits: {summary}. /context opens the transcript so you can \
                cut it down (the model's own edits work the same way), /new starts a fresh session, /model can switch to a model with \
                a larger window."))]);
        } else if !done {
            self.r().close_turn(vec![(St::fg("err"), format!("{status}: {summary}"))]);
        } else {
            self.r().close_turn(vec![
                (St::fg("ok"), "✓ ".into()),
                (St::fg("dim"), format!("Worked for {}", text::duration(elapsed))),
            ]);
            if emptyhand_session::auto_titles() && !self.shared.titling.swap(true, Ordering::SeqCst) {
                let dir = self.dir.clone();
                std::thread::spawn(move || {
                    let _ = emptyhand_session::auto_title(&dir);
                });
            }
        }
        if elapsed >= 30.0 && emptyhand_session::load_settings().get("notify").is_none_or(|n| n != "off") {
            use std::io::Write;
            let mut o = std::io::stdout();
            let _ = o.write_all(b"\x07");
            let _ = o.flush();
        }
        if let Some(w) = window
            && used >= 0.85 * w
            && status != "context_full"
        {
            self.r().notice(&format!("The context is {:.0}% full. The model sees this too and can trim its transcript; /context lets you do it.",
                                         100.0 * used / w), "warn");
        }
        done
    }

    /// Start a turn in the working thread: this message, then what was sent after the model's last step.
    pub fn start_turn(self: &Arc<Self>, text: String, images: Vec<(String, Vec<u8>)>) -> std::thread::JoinHandle<()> {
        self.cancel.reset();
        self.shared.busy.store(true, Ordering::SeqCst);
        self.shared.stopping.store(false, Ordering::SeqCst);
        *lock(&self.shared.turn_t0) = Some(Instant::now());
        self.r().stream_chars = 0;
        let me = Arc::clone(self);
        std::thread::Builder::new()
            .name("emptyhand-turn".into())
            .spawn(move || {
                let mut message = Some((text, images));
                while let Some((text, images)) = message.take() {
                    if !me.send(&text, &images) {
                        break;
                    }
                    let leftovers: Vec<String> = me.inbox.take_pending(None).into_iter().map(|(t, _)| t).collect();
                    if !leftovers.is_empty() {
                        lock(&me.shared.queued).clear();
                        let m = leftovers.join("\n\n");
                        me.r().user(&m, &[]);
                        message = Some((m, Vec::new()));
                    }
                }
                me.return_pending();
                me.shared.stopping.store(false, Ordering::SeqCst);
                me.r().close_line();
                me.shared.busy.store(false, Ordering::SeqCst);
                crate::trace("idle");
                me.log.print("", Arc::new(|_: &crate::log::Ctx| Vec::new())); // a redraw
            })
            .expect("thread")
    }
}

/// What the input asks of the session: the parts the screen's loop does not own.
pub struct HostState {
    pub core: Arc<Core>,
    pub images: BTreeMap<usize, (String, Vec<u8>)>,
    pub image_paths: BTreeMap<usize, String>,
    pub pastes: BTreeMap<usize, String>,
    pub hidden_steps: usize,
    pub redraw_every: bool,
}

pub fn paste_lines(data: &str) -> usize {
    data.trim_end_matches('\n').matches('\n').count() + 1
}

pub fn size_text(n: usize) -> String {
    if n < 1024 {
        format!("{n} bytes")
    } else if n < 1024 * 1024 {
        format!("{} KB", n / 1024)
    } else {
        format!("{:.1} MB", n as f64 / 1024.0 / 1024.0)
    }
}

impl HostState {
    pub fn add_image(&mut self, data: Vec<u8>, label: &str) -> Result<String, String> {
        let limit =
            self.core.view().0.get("image_max_bytes").and_then(py::int_of).filter(|n| *n > 0).unwrap_or(4_000_000)
                as usize;
        if emptyhand_providers::image_mime(&data).is_empty() {
            return Err(format!("{label} is not a png, jpeg, gif or webp image"));
        }
        if data.len() > limit {
            return Err(format!("{label} is {}, above the {} limit", size_text(data.len()), size_text(limit)));
        }
        let n = self.images.len() + 1;
        self.images.insert(n, (label.to_string(), data));
        Ok(format!("[Image #{n}]"))
    }

    pub fn forget(&mut self) {
        self.images.clear();
        self.image_paths.clear();
        self.pastes.clear();
    }
}

impl Host for HostState {
    fn busy(&self) -> bool {
        self.core.busy()
    }

    fn queued(&self) -> usize {
        lock(&self.core.shared.queued).len()
    }

    /// A dot that breathes in the accent; what the model is doing with a band of light running along it; how long
    /// the turn has taken, how much has streamed and the key that stops it. Under it the running command with its own
    /// clock and the end of its output, and the messages waiting for the model's next step.
    fn activity(&self, cols: usize) -> Vec<Line> {
        let p = style::current();
        let secs = lock(&self.core.shared.turn_t0).map_or(0.0, |t| t.elapsed().as_secs_f64());
        let (doing, tool, phase_t0, chars, expanded, tail) = {
            let mut r = self.core.r();
            let d = r.doing_state();
            let tail = r.live_tail(TAIL_LINES);
            (d.doing, d.tool, d.phase_t0, d.stream_chars, r.is_expanded(), tail)
        };
        let stopping = self.core.shared.stopping.load(Ordering::SeqCst);
        let pulse = 0.5 + 0.5 * (secs * 2.0 * std::f64::consts::PI / meter::BREATH).sin();
        let mut first = Line::default();
        first.push(
            St { fg: text::Color::hex(&style::tint(p.get("dim"), p.get("accent"), 0.35 + 0.65 * pulse)), ..St::PLAIN },
            " ● ",
        );
        let mut parts = vec![text::duration(secs)];
        let tokens = (chars as f64 / 4.0).round();
        if tokens > 0.0 {
            parts.push(format!("↓ {} tokens", emptyhand_session::export::kfmt(tokens).to_lowercase()));
        }
        if !stopping {
            parts.push("esc to interrupt".into());
        }
        let doing = if stopping { "Stopping".to_string() } else { doing };
        while parts.len() > 1 && width(&doing) + 2 + parts.join(" · ").chars().count() + 5 > cols {
            parts.pop();
        }
        let tail_text = format!("  {}", parts.join(" · "));
        let doing = fit(&doing, cols.saturating_sub(tail_text.chars().count() + 6).max(12));
        let doing = if doing.ends_with('…') { doing } else { format!("{doing}…") };
        for (ch, c) in doing.chars().zip(style::shimmer(doing.chars().count(), secs, p)) {
            first.push(St { fg: text::Color::hex(&c), ..St::PLAIN }, ch.to_string());
        }
        first.push(St::fg("dim"), tail_text);
        let mut out = vec![first];
        if let Some((name, args)) = &tool
            && name == "bash"
        {
            let clock = format!(" · {}", text::duration(phase_t0.elapsed().as_secs_f64()));
            let cmd = py::str_or_empty(args.get("command"));
            let first_line = cmd.trim().lines().next().unwrap_or("").to_string();
            let mut l = Line::styled(St::fg("rule"), &format!("{PIPE}  "));
            l.push(St::fg("shell"), "$ ");
            l.push(St::PLAIN, fit(&first_line, cols.saturating_sub(8 + clock.chars().count()).max(12)));
            l.push(St::fg("dim"), clock);
            out.push(l);
            if !expanded {
                for line in tail {
                    let mut l = Line::styled(St::fg("rule"), &format!("{PIPE}    "));
                    l.push(St::fg("dim"), fit(&text::plain_line(&line), cols.saturating_sub(8).max(12)));
                    out.push(l);
                }
            }
        }
        let queued = lock(&self.core.shared.queued).clone();
        for (n, t) in queued.iter().enumerate() {
            let first_line = t.lines().next().unwrap_or("").to_string();
            let mut note = " · at the next step".to_string();
            if n + 1 == queued.len() && width(&first_line) + note.len() + 26 <= cols {
                note.push_str(" · ↑ takes it back");
            }
            let mut l = Line::styled(St::fg("rule"), &format!("{PIPE}  "));
            l.push(St::fg("accent"), "↳ ");
            l.push(
                St::fg("dim"),
                format!("{}{note}", fit(&first_line, cols.saturating_sub(8 + note.chars().count()).max(12))),
            );
            out.push(l);
        }
        out
    }

    fn footer_parts(&self) -> (String, Option<f64>, String) {
        let (cfg, meta) = self.core.view();
        let head = format!("{} · {}", py::str_of(cfg.get("model")), py::str_of(cfg.get("reasoning_effort")));
        let cost = cost_text(&meta);
        let tail = if !cost.is_empty() && meta.get("cost_usd").and_then(py::float_of).unwrap_or(0.0) >= 0.01 {
            cost
        } else {
            String::new()
        };
        (head, level(&self.core.shared, &cfg, &meta), tail)
    }

    fn interrupt(&self) {
        self.core.interrupt();
    }

    fn on_paste(&mut self, data: &str) -> String {
        if let Some(path) = crate::images::image_path(data, &self.core.cwd)
            && let Ok(bytes) = std::fs::read(&path)
        {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if let Ok(token) = self.add_image(bytes, &name) {
                self.image_paths.insert(self.images.len(), path.to_string_lossy().into_owned());
                return format!("{token} ");
            }
        }
        let lines = paste_lines(data);
        if data.chars().count() > 1500 || lines > 20 {
            let n = self.pastes.len() + 1;
            self.pastes.insert(n, data.to_string());
            return format!("[Pasted text #{n} +{lines} lines] ");
        }
        data.to_string()
    }

    fn paste_image(&mut self) -> Result<String, String> {
        let data = crate::images::clipboard_image()
            .ok_or_else(|| "No image on the clipboard (Cmd+V pastes text)".to_string())?;
        self.add_image(data, "clipboard").map(|t| format!("{t} "))
    }

    /// ctrl+o: every run of commands opens up to each command and its whole output (again to fold them back).
    fn expand_last(&mut self, screen: &mut Screen) -> Option<String> {
        let on = {
            let r = self.core.r();
            let on = !r.is_expanded();
            r.set_expanded(on);
            on
        };
        if on && self.hidden_steps > 0 && !self.core.busy() {
            self.redraw_every = true;
            return Some("Showing every step and command · ctrl+o to fold the commands".into());
        }
        screen.log.set_size(screen.cols as usize, screen.log.ctx().height, true);
        Some(if on {
            "Showing every command and its output · ctrl+o to fold".into()
        } else {
            "Commands folded · ctrl+o to show them".into()
        })
    }

    fn take_back(&mut self) -> Option<String> {
        let mut q = lock(&self.core.shared.queued);
        let last = q.last()?.clone();
        let sent = lock(&self.core.shared.sent_as).get(&last).cloned().unwrap_or_else(|| last.clone());
        if !self.core.inbox.unqueue(&sent) {
            return None;
        }
        q.pop()
    }

    fn for_history(&self, text: &str) -> String {
        let mut text = self.expand_pastes(text);
        for (n, path) in &self.image_paths {
            text = text.replace(&format!("[Image #{n}]"), &shell_quote(path));
        }
        // a clipboard image, which nothing can bring back, is left out
        let mut out = String::new();
        let mut rest = text.as_str();
        while let Some(at) = rest.find("[Image #") {
            out.push_str(&rest[..at]);
            let after = &rest[at + 8..];
            let d = after.chars().take_while(char::is_ascii_digit).count();
            if d > 0 && after[d..].starts_with(']') {
                rest = &after[d + 1..];
                rest = rest.strip_prefix(' ').unwrap_or(rest);
            } else {
                out.push_str("[Image #");
                rest = after;
            }
        }
        out.push_str(rest);
        out
    }

    fn expand_pastes(&self, text: &str) -> String {
        let mut text = text.to_string();
        for (n, body) in &self.pastes {
            text = text.replace(&format!("[Pasted text #{n} +{} lines]", paste_lines(body)), body);
        }
        text
    }

    fn given_back(&mut self) -> Option<String> {
        let mut g = lock(&self.core.shared.given_back);
        if g.is_empty() { None } else { Some(g.drain(..).collect::<Vec<_>>().join("\n\n")) }
    }

    fn stage(&self, cols: usize, origin: (usize, usize), kind: &str) -> Option<Vec<Vec<meter::Cell>>> {
        let done = {
            let s = lock(&self.core.shared.slam);
            let (slam, _) = s.as_ref()?;
            if !slam.done() {
                let p = style::current();
                return Some(meter::stage(slam, cols, p, origin, kind));
            }
            true
        };
        if done {
            release(&self.core.shared, &self.core.renderer);
        }
        None
    }

    fn flash(&mut self) -> Option<(String, f64)> {
        lock(&self.core.shared.flash).take()
    }
}

pub fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}

/// The interactive session on the full screen.
pub struct Interactive {
    pub host: HostState,
    pub screen: Screen,
    pub prompt: InputArea,
    pub log: Arc<Log>,
    pub renderer: Arc<Mutex<Renderer>>,
    pub cwd: PathBuf,
    pub overrides: Obj,
    pub prefill: String,
    pub first: Option<String>,
    pub setup_due: bool,
    pub theme_setting: String,
    pub model_cache: HashMap<(String, String), Vec<String>>,
    pub worker: Option<std::thread::JoinHandle<()>>,
    /// Said under the welcome once it is drawn.
    pub notes: Vec<String>,
}

impl Interactive {
    /// The screen the session draws on, opened once: the questions asked before the session exists use it too.
    pub fn open_screen() -> Result<Screen, String> {
        let settings = emptyhand_session::load_settings();
        let theme_setting = settings
            .get("theme")
            .filter(|t| py::truthy(Some(t)))
            .map_or_else(|| "auto".into(), |t| py::str_of(Some(t)));
        Screen::open(Arc::new(Log::default()), &theme_setting, settings.get("mouse") != Some(&json!(false)))
            .map_err(|e| e.to_string())
    }

    pub fn new(
        screen: Screen,
        dir: &Path,
        cwd: &Path,
        first: Option<String>,
        overrides: Obj,
    ) -> Result<Interactive, String> {
        let settings = emptyhand_session::load_settings();
        let log = Arc::clone(&screen.log);
        let theme_setting = settings
            .get("theme")
            .filter(|t| py::truthy(Some(t)))
            .map_or_else(|| "auto".into(), |t| py::str_of(Some(t)));
        let thinking = py::str_or_empty(settings.get("show_thinking"));
        let renderer = Arc::new(Mutex::new(Renderer::new(
            Arc::clone(&log),
            if thinking.is_empty() { "titles" } else { &thinking },
            cwd,
        )));
        let core = Core::open(dir, cwd, Arc::clone(&log), Arc::clone(&renderer))?;
        let setup_due = emptyhand_session::credentials_problem(&core.view().0).is_some();
        let home = emptyhand_core::home::home();
        let _ = std::fs::create_dir_all(&home);
        let mut prompt = InputArea::new(
            History::open(&home.join("history"), cwd),
            FileIndex::new(cwd),
            commands(),
            BTreeSet::from(["/rename".to_string()]),
            settings.get("editor_mode").and_then(Value::as_str) == Some("vim"),
        );
        let kind = py::str_or_empty(settings.get("context_bar"));
        prompt.bar_kind = if meter::KINDS.contains(&kind.as_str()) { kind } else { "wide".into() };
        let (first, prefill) = if setup_due { (None, first.unwrap_or_default()) } else { (first, String::new()) };
        Ok(Interactive {
            host: HostState {
                core,
                images: BTreeMap::new(),
                image_paths: BTreeMap::new(),
                pastes: BTreeMap::new(),
                hidden_steps: 0,
                redraw_every: false,
            },
            screen,
            prompt,
            log,
            renderer,
            cwd: cwd.to_path_buf(),
            overrides,
            prefill,
            first,
            setup_due,
            theme_setting,
            model_cache: HashMap::new(),
            worker: None,
            notes: Vec::new(),
        })
    }

    pub fn core(&self) -> Arc<Core> {
        Arc::clone(&self.host.core)
    }

    pub fn r(&self) -> MutexGuard<'_, Renderer> {
        lock(&self.renderer)
    }

    pub fn say(&self, text: &str, style: &str) {
        self.r().say(text, style);
    }

    pub fn flash(&mut self, text: &str) {
        self.prompt.flash(text, 4.0);
    }

    /// Open another session in this screen (/new, /resume, /fork).
    pub fn open(&mut self, dir: &Path) -> Result<(), String> {
        let core = Core::open(dir, &self.cwd, Arc::clone(&self.log), Arc::clone(&self.renderer))?;
        self.host.core = core;
        Ok(())
    }

    /// The name and version, what this session is (model, sign-in) and the folder; a long folder keeps its end.
    pub fn print_banner(&self) {
        let (cfg, _) = self.host.core.view();
        let plan = plan_text(&cfg);
        let plan = plan.split(" · Manage").next().unwrap_or("").trim_start_matches("Using ").to_string();
        let provider = cfg
            .get("provider")
            .filter(|p| py::truthy(Some(p)))
            .map_or_else(|| "openai-responses".into(), |p| py::str_of(Some(p)));
        let model = py::str_of(cfg.get("model"));
        let effort = py::str_of(cfg.get("reasoning_effort"));
        let cwd = emptyhand_core::home::shown(&self.cwd);
        let version = emptyhand_core::VERSION.to_string();
        self.log.print(
            "",
            Arc::new(move |ctx: &crate::log::Ctx| {
                let room = ctx.width.saturating_sub(3);
                let parts = vec![model.clone(), effort.clone()];
                let mut extra: Vec<String> =
                    if provider != "openai-responses" { vec![provider.clone()] } else { Vec::new() };
                extra.push(plan.clone());
                while !extra.is_empty()
                    && width(&parts.iter().chain(extra.iter()).cloned().collect::<Vec<_>>().join(" · ")) > room
                {
                    extra.pop();
                }
                let about = parts.into_iter().chain(extra).collect::<Vec<_>>().join(" · ");
                let mut wher = cwd.clone();
                if width(&wher) > room {
                    let w = width(&wher);
                    wher = format!("…{}", text::cells(&wher, w - room + 1, w));
                }
                let mut head = Line::raw("  ");
                head.push(St::PLAIN.bold(), "Emptyhand");
                head.push(St::fg("dim"), format!("  v{version}"));
                vec![
                    Line::default(),
                    head,
                    Line::styled(St::fg("dim").italic(), "  A coding agent for any model."),
                    Line::default(),
                    Line::styled(St::fg("dim"), &format!("  {about}")),
                    Line::styled(St::fg("dim"), &format!("  {wher}")),
                ]
            }),
        );
        let mut r = self.r();
        r.printed = true;
        r.last_kind = Some("banner".into());
    }

    /// The conversation so far, drawn as it looked live: each turn closed by its receipt, or by how it ended. The last
    /// REPLAY_STEPS steps unless `every` (ctrl+o draws them all).
    pub fn replay(&mut self, resumed: bool, every: bool) {
        let core = self.core();
        let mut entries: Vec<Obj> = emptyhand_session::export::timeline(&core.dir)
            .into_iter()
            .filter(|e| !matches!(e.get("kind").and_then(Value::as_str), Some("step" | "shared" | "refusal")))
            .collect();
        let mut hidden = if every { 0 } else { entries.len().saturating_sub(REPLAY_STEPS) };
        let renderer = Arc::clone(&self.renderer);
        let mut r = lock(&renderer);
        if hidden > 0 {
            r.notice(&format!("… {hidden} earlier steps · ctrl+o shows them (/export the whole session)"), "dim");
            entries = entries.split_off(entries.len() - REPLAY_STEPS);
            while entries.first().is_some_and(|e| e.get("kind").and_then(Value::as_str) != Some("user")) {
                hidden += 1;
                entries.remove(0);
            }
        }
        self.host.hidden_steps = hidden;
        let (mut started, mut last): (Option<f64>, Option<f64>) = (None, None);
        let close = |r: &mut Renderer, started: Option<f64>, last: Option<f64>| {
            if r.in_turn {
                let took = match (started, last) {
                    (Some(s), Some(l)) if l >= s => format!("Worked for {}", text::duration(l - s)),
                    _ => "Done".into(),
                };
                r.close_turn(vec![(St::fg("ok"), "✓ ".into()), (St::fg("dim"), took)]);
            }
        };
        for e in &entries {
            if e.get("kind").and_then(Value::as_str) == Some("user") && !py::truthy(e.get("queued")) {
                close(&mut r, started, last);
                started = e.get("ts").and_then(py::float_of);
            }
            r.replay(&core.dir, e);
            last = e
                .get("ts")
                .and_then(py::float_of)
                .or_else(|| e.get("result").and_then(|x| x.get("ts")).and_then(py::float_of))
                .or(last);
        }
        r.end_group();
        close(&mut r, started, last);
        if !resumed {
            return;
        }
        let (cfg, meta) = core.view();
        let head = format!("{} · {}", py::str_of(cfg.get("model")), py::str_of(cfg.get("reasoning_effort")));
        let share = context_share(&cfg, &meta).map(|s| format!(" · {:.0}% context", s * 100.0)).unwrap_or_default();
        let cost = cost_text(&meta);
        r.notice(
            &format!(
                "Resumed · {} model calls so far · {head}{share}{}",
                py::str_of(meta.get("turn")),
                if cost.is_empty() || meta.get("cost_usd").and_then(py::float_of).unwrap_or(0.0) < 0.01 {
                    String::new()
                } else {
                    format!(" · {cost}")
                }
            ),
            "dim",
        );
    }

    /// Another session on the screen: the last one's conversation goes; this one's welcome and its conversation.
    pub fn start_over(&mut self) {
        {
            let mut r = self.r();
            r.close_line();
            r.end_group();
            r.in_turn = false;
            r.last_output = None;
            r.printed = false;
            r.last_kind = None;
        }
        self.log.clear();
        self.print_banner();
        if self.host.core.resumed && !self.host.core.agent().items.is_empty() {
            self.replay(true, false);
        }
    }

    /// After a rewind or ctrl+o on a long resumed session: the conversation as it now is.
    pub fn redraw_conversation(&mut self, every: bool) {
        {
            let mut r = self.r();
            r.printed = false;
            r.in_turn = false;
            r.group = None;
            r.last_kind = None;
        }
        self.log.clear();
        self.print_banner();
        if !self.host.core.agent().items.is_empty() {
            self.replay(false, every);
        }
    }

    pub fn goodbye(&self) -> String {
        let (_, meta) = self.host.core.view();
        let mut parts = vec!["Session saved".to_string()];
        if meta.get("input_tokens").and_then(py::int_of).unwrap_or(0) > 0 {
            parts.push(format!(
                "{} in · {} out",
                emptyhand_session::export::kfmt(meta.get("input_tokens").and_then(py::float_of).unwrap_or(0.0)),
                emptyhand_session::export::kfmt(meta.get("output_tokens").and_then(py::float_of).unwrap_or(0.0))
            ));
        }
        let cost = cost_text(&meta);
        if !cost.is_empty() {
            parts.push(cost);
        }
        let name = self.host.core.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        parts.push(format!("emptyhand -c resumes it here (or --resume {name})"));
        parts.join(" · ")
    }

    /// The menu: Emptyhand's commands, then those that are messages (yours, the project's when it is trusted, the
    /// skills by name, /init and /review).
    pub fn menu_commands(&self) -> Vec<(String, String)> {
        let mut out = commands();
        let names = command_names();
        for c in crate::usercommands::available(&self.cwd, self.host.core.trusted(), &names) {
            out.push((
                format!("/{}", c.name),
                if c.kind == "skill" { format!("{} (skill)", c.description) } else { c.description },
            ));
        }
        out
    }

    pub fn run(mut self) -> i32 {
        self.print_banner();
        if self.host.core.resumed && !self.host.core.agent().items.is_empty() {
            self.replay(true, false);
        }
        for note in std::mem::take(&mut self.notes) {
            self.say(&note, "dim");
        }
        loop {
            if self.setup_due {
                self.setup_due = false;
                self.login();
                continue;
            }
            if self.host.redraw_every {
                self.host.redraw_every = false;
                self.redraw_conversation(true);
            }
            let prefill = std::mem::take(&mut self.prefill);
            self.prompt.commands = self.menu_commands();
            let read = match self.first.take() {
                Some(f) => Read::Text(f),
                None => self.prompt.read(&mut self.screen, &mut self.host, &prefill),
            };
            match read {
                Read::Eof => break,
                Read::Rewind => self.rewind(),
                Read::History => self.search_history(),
                Read::Model => {
                    self.prefill = self.prompt.left.clone();
                    self.handle("/model");
                }
                Read::Text(t) => {
                    if self.host.redraw_every {
                        self.prefill = t;
                        continue;
                    }
                    if t.trim().is_empty() {
                        continue;
                    }
                    if self.handle(&t) == Some("quit") {
                        break;
                    }
                }
            }
        }
        if self.host.core.busy() {
            self.host.core.interrupt();
            if let Some(w) = self.worker.take() {
                let _ = w.join();
            }
        }
        self.host.core.wait_stage(true);
        let lines = self.log.lines();
        let from = lines.len().saturating_sub(SCROLLBACK_LINES);
        let goodbye = self.goodbye();
        self.screen.close(&lines[from..], &goodbye);
        0
    }

    /// What the model receives: pasted text expanded, `[Image #n]` and named image files attached. Returns (text,
    /// images, attachment labels to show, problems).
    fn compose(&self, text: &str) -> (String, Images, Vec<String>, Vec<String>) {
        let text = self.host.expand_pastes(text);
        let mut images = Vec::new();
        let mut labels = Vec::new();
        let mut seen = BTreeSet::new();
        let mut rest = text.as_str();
        while let Some(at) = rest.find("[Image #") {
            let after = &rest[at + 8..];
            let d = after.chars().take_while(char::is_ascii_digit).count();
            if d > 0 && after[d..].starts_with(']') {
                let n: usize = after[..d].parse().unwrap_or(0);
                if seen.insert(n)
                    && let Some((label, data)) = self.host.images.get(&n)
                {
                    labels.push(format!("[Image #{n}] {label} · {}", size_text(data.len())));
                    images.push((label.clone(), data.clone()));
                }
            }
            rest = after;
        }
        let limit =
            self.host.core.view().0.get("image_max_bytes").and_then(py::int_of).filter(|n| *n > 0).unwrap_or(4_000_000)
                as usize;
        let (found, problems) = crate::images::find_images(&text, &self.cwd, limit);
        for (path, data) in found {
            labels.push(format!("{} · {}", emptyhand_core::home::shown(&path), size_text(data.len())));
            images.push((path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), data));
        }
        (text, images, labels, problems)
    }

    /// A line from the input: a `!` command, a slash command, or a message.
    pub fn handle(&mut self, text: &str) -> Option<&'static str> {
        let mut stripped = text.trim().to_string();
        let literal = text.starts_with(char::is_whitespace);
        if !literal && stripped.starts_with('!') {
            self.shell(&stripped);
            return None;
        }
        let mut cmd = if stripped.is_empty() || literal {
            String::new()
        } else {
            stripped.split_whitespace().next().unwrap_or("").to_string()
        };
        if let Some((_, to)) = ALIASES.iter().find(|(a, _)| *a == cmd) {
            stripped = format!("{to}{}", &stripped[cmd.len()..]);
            cmd = to.to_string();
        }
        let names = command_names();
        if stripped.starts_with('/') && names.contains(&cmd.as_str()) {
            self.r().command(&stripped);
            if self.host.core.busy() && !BUSY_OK.contains(&cmd.as_str()) {
                // it cannot run mid-turn; back in the input, Enter runs it once the model is done
                self.prefill = stripped;
                self.r().info(
                    plain_body(
                        St::fg("dim"),
                        &format!("{cmd} runs once the model is done; it is back in the input (esc stops the model)"),
                    ),
                    "info",
                );
                return None;
            }
            return self.command(&stripped);
        }
        let is_name = |c: &str, first_digit_ok: bool| {
            c.len() > 1 && c.starts_with('/') && {
                let rest = &c[1..];
                rest.chars().next().is_some_and(|f| {
                    f.is_ascii_lowercase()
                        || (first_digit_ok && f.is_ascii_digit())
                        || (!first_digit_ok && (f.is_ascii_alphanumeric() || f == '_' || f == '-'))
                }) && rest.chars().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-')
            }
        };
        let mut model_text: Option<String> = None;
        if is_name(&cmd, true) {
            // a command of your own, a skill by name, /init or /review: its text is the message
            model_text = crate::usercommands::expand(&self.cwd, &stripped, self.host.core.trusted(), &names);
        }
        if model_text.is_none() && is_name(&cmd, false) {
            let known: Vec<String> = self.menu_commands().into_iter().map(|(n, _)| n).collect();
            let near = close_match(&cmd, &known);
            self.r().command(&stripped);
            let meant = near.map(|n| format!(" Did you mean {n}?")).unwrap_or_default();
            self.say(
                &format!("No command {cmd}.{meant} /help lists them; a space first sends it to the model."),
                "warn",
            );
            self.prefill = stripped;
            return None;
        }
        if !self.host.core.busy() && emptyhand_session::credentials_problem(&self.host.core.view().0).is_some() {
            self.prefill = text.to_string(); // the message waits in the input while the person signs in
            if self.login() {
                self.say("Your message is back in the input: Enter sends it.", "dim");
            }
            return None;
        }
        let (model_text, images, labels, problems) = self.compose(model_text.as_deref().unwrap_or(text));
        if self.host.core.busy() {
            if !images.is_empty() {
                self.r().notice("Images go with a new message once the model is done (esc stops it); your message is back in the input.", "warn");
                self.prefill = text.to_string();
                return None;
            }
            lock(&self.host.core.shared.queued).push(text.to_string());
            lock(&self.host.core.shared.sent_as).insert(text.to_string(), model_text.clone());
            self.host.core.inbox.queue_message(&model_text, Vec::new());
            return None;
        }
        self.r().user(&stripped, &labels);
        for note in problems {
            self.r().info(plain_body(St::fg("warn"), &note), "info");
        }
        self.worker = Some(self.host.core.start_turn(model_text, images));
        None
    }

    /// `!command` runs in your shell and the model gets the output with your next message; `!!command` only runs.
    fn shell(&mut self, text: &str) {
        let share = !text.starts_with("!!");
        let command = if share { text[1..].trim() } else { text[2..].trim() }.to_string();
        if command.is_empty() {
            return;
        }
        let limit = self
            .host
            .core
            .view()
            .0
            .get("tool_output_max_chars")
            .and_then(py::int_of)
            .filter(|n| *n > 0)
            .unwrap_or(40000);
        let out_file =
            std::env::temp_dir().join(format!("emptyhand-shell-{}-{}.txt", std::process::id(), now() as u64));
        let cancel = Cancel::default();
        let (c2, cwd, f2, cmd2) = (cancel.clone(), self.cwd.clone(), out_file.clone(), command.clone());
        let label = format!("Running {}", command.lines().next().unwrap_or("").chars().take(48).collect::<String>());
        let tail_file = out_file.clone();
        let tail = move || -> String {
            let raw =
                std::fs::read(&tail_file).ok().map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
            let raw = raw.split_once('\n').map(|(_, r)| r.to_string()).unwrap_or_default();
            raw.replace("\r\n", "\n")
                .split('\n')
                .map(|l| l.trim_end_matches('\r').rsplit('\r').next().unwrap_or("").to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let got = crate::ask::wait(
            &mut self.screen,
            &label,
            move || {
                let sh = emptyhand_core::bash::find_shell()?;
                let env: BTreeMap<String, String> = std::env::vars().collect();
                emptyhand_core::bash::run(&sh, &cmd2, &cwd, &env, &f2, std::time::Duration::from_secs(24 * 3600), &c2)
                    .ok()
            },
            Some(&tail),
        );
        let Some(ran) = got else {
            cancel.cancel();
            let _ = std::fs::remove_file(&out_file);
            self.r().notice(
                &format!("stopped: {}", command.lines().next().unwrap_or("").chars().take(60).collect::<String>()),
                "warn",
            );
            return;
        };
        let raw = std::fs::read(&out_file).ok().map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let _ = std::fs::remove_file(&out_file);
        let Some(ran) = ran else {
            self.say("No shell to run it in (bash or sh)", "err");
            return;
        };
        let output = raw.split_once('\n').map(|(_, r)| r.to_string()).unwrap_or_default();
        let output = emptyhand_core::agent::truncate_middle(&output, limit, None);
        let keep = (self.screen.rows as usize).saturating_sub(12).max(20);
        self.r().shell(&command, ran.code, &output, keep);
        if !share {
            return;
        }
        let shared = format!("I ran this command myself:\n$ {command}\n{}\n[exit {}]", output.trim_end(), ran.code);
        let busy = self.host.core.busy();
        if busy {
            self.host.core.inbox.queue_message(&shared, Vec::new());
        } else {
            self.host.core.agent().add_user_context(&shared);
        }
        let later = if busy { "at its next step" } else { "with your next message" };
        self.r().info(
            plain_body(St::fg("dim"), &format!("The model will see this output {later} (!! runs without sharing).")),
            "info",
        );
    }

    /// Ctrl-R: what was sent, newest first, filtered by typing; the pick goes in the input, else what was there.
    fn search_history(&mut self) {
        let left = self.prompt.left.clone();
        let mut sent: Vec<String> = Vec::new();
        for s in self.prompt.history.strings().iter().rev() {
            if !sent.contains(s) {
                sent.push(s.clone());
            }
        }
        if sent.is_empty() {
            self.prompt.flash("Nothing sent yet", 1.5);
            self.prefill = left;
            return;
        }
        let rows: Vec<(String, String)> = sent
            .iter()
            .map(|t| {
                (
                    t.lines().next().unwrap_or("").chars().take(200).collect(),
                    if t.contains('\n') { format!("+{} lines", t.lines().count() - 1) } else { String::new() },
                )
            })
            .collect();
        let pick = self.select(
            "Search what you sent",
            &rows,
            crate::ask::SelectOpts {
                subtitle: "Type to filter · Enter puts it in the input",
                filterable: true,
                ..Default::default()
            },
        );
        match pick.row() {
            Some(i) => {
                if !left.trim().is_empty() && left != sent[i] {
                    self.prompt.history.append(&left); // replaced, not lost: ↑ brings it back
                }
                self.prefill = sent[i].clone();
            }
            None => self.prefill = left,
        }
    }

    pub fn select(&mut self, title: &str, rows: &[(String, String)], o: crate::ask::SelectOpts) -> crate::ask::Pick {
        crate::ask::select(&mut self.screen, title, rows, o)
    }

    pub fn set_session_config(&self, key: &str, value: Value) {
        let path = self.host.core.dir.join("config.json");
        {
            let mut a = self.host.core.agent();
            a.cfg.insert(key.into(), value.clone());
        }
        let mut cfg: Obj = std::fs::read(&path).ok().and_then(|r| serde_json::from_slice(&r).ok()).unwrap_or_default();
        cfg.insert(key.into(), value);
        let _ = emptyhand_core::write_json(&path, &Value::Object(cfg));
        self.host.core.refresh_view();
    }

    pub fn set_config(&mut self, key: &str, value: Value) {
        self.set_session_config(key, value.clone());
        let _ = emptyhand_session::services::save_setting(key, value.clone());
        if self.overrides.contains_key(key) {
            self.overrides.insert(key.into(), value);
        }
    }
}

/// The closest of `names` to `word`, as difflib.get_close_matches(n=1, cutoff=0.6) finds it.
pub fn close_match(word: &str, names: &[String]) -> Option<String> {
    let mut best: Option<(f64, &String)> = None;
    for n in names {
        let r = ratio(word, n);
        if r >= 0.6 && best.is_none_or(|(b, _)| r > b) {
            best = Some((r, n));
        }
    }
    best.map(|(_, n)| n.clone())
}

/// difflib's SequenceMatcher.ratio over characters: twice the matched characters over the total.
pub fn ratio(a: &str, b: &str) -> f64 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    fn matched(a: &[char], b: &[char]) -> usize {
        if a.is_empty() || b.is_empty() {
            return 0;
        }
        let (mut best, mut bi, mut bj) = (0, 0, 0);
        for i in 0..a.len() {
            for j in 0..b.len() {
                let mut k = 0;
                while i + k < a.len() && j + k < b.len() && a[i + k] == b[j + k] {
                    k += 1;
                }
                if k > best {
                    (best, bi, bj) = (k, i, j);
                }
            }
        }
        if best == 0 {
            return 0;
        }
        best + matched(&a[..bi], &b[..bj]) + matched(&a[bi + best..], &b[bj + best..])
    }
    let total = a.len() + b.len();
    if total == 0 { 1.0 } else { 2.0 * matched(&a, &b) as f64 / total as f64 }
}

/// Spans for a body of text in a style (for `say` from other modules).
pub fn spans(st: St, text: &str) -> Spans {
    vec![(st, text.to_string())]
}
