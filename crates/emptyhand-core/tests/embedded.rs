//! The agent as a library inside another program (`Agent::in_memory`): the host's own provider and tools, nothing on
//! disk, nothing from the environment, no shell, a tool that ends the run, and a cancel from another thread.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use emptyhand_api::{CHAT, Call, Obj, Provider, Request, SendError, Value, Wire, json};
use emptyhand_core::{Agent, Cancelled, FINISHED_BY_TOOL, ToolHost, ToolReply};
use emptyhand_providers::Chat;

enum Step {
    Say(&'static str),
    /// Tool calls: (name, arguments).
    Calls(Vec<(&'static str, Value)>),
    Http(u16, &'static str),
    /// The service's 429 for "busy", with no Retry-After.
    Busy(&'static str),
    /// Answer nothing until the run is cancelled.
    UntilCancelled,
}

/// A host's provider: the Chat Completions transcript from the built-in one, and its own way to the model.
struct Scripted {
    steps: Arc<Mutex<VecDeque<Step>>>,
    /// Every request's messages.
    sent: Arc<Mutex<Vec<Vec<Value>>>>,
    /// Set while an `UntilCancelled` call is running.
    waiting: Arc<AtomicBool>,
}

impl Provider for Scripted {
    fn name(&self) -> &'static str {
        "host"
    }
    fn format(&self) -> &'static str {
        CHAT
    }
    fn api_base(&self) -> &'static str {
        ""
    }
    fn api_key_env(&self) -> &'static str {
        "OPENAI_API_KEY"
    }
    fn image_part(&self) -> &'static str {
        Chat.image_part()
    }
    fn user(&self, parts: Vec<Value>) -> Value {
        Chat.user(parts)
    }
    fn note(&self, text: &str) -> Value {
        Chat.note(text)
    }
    fn tool_result(&self, id: &Value, output: &str) -> Value {
        Chat.tool_result(id, output)
    }
    fn digest(&self, resp: &Obj, keep: bool) -> (Vec<Value>, Vec<Call>, String) {
        Chat.digest(resp, keep)
    }
    fn open_calls(&self, items: &[Value]) -> Vec<Value> {
        Chat.open_calls(items)
    }
    fn pair_calls(&self, items: &mut Vec<Value>, text: &str) -> usize {
        Chat.pair_calls(items, text)
    }
    fn strip_images(&self, items: &mut [Value]) -> usize {
        Chat.strip_images(items)
    }
    fn strip_reasoning(&self, items: &mut Vec<Value>) -> usize {
        Chat.strip_reasoning(items)
    }
    fn send(&mut self, req: &Request<'_>, wire: &mut dyn Wire, token: Option<&str>, _: &str) -> Result<Obj, SendError> {
        assert_eq!(token, None, "an in-memory session reads no key");
        wire.sending(&json!({"messages": req.items}), "messages", None);
        let n = {
            let mut sent = self.sent.lock().expect("sent");
            sent.push(req.items.to_vec());
            sent.len()
        };
        let step = self.steps.lock().expect("steps").pop_front().expect("a scripted step for every model call");
        let message = match step {
            Step::Say(t) => json!({"role": "assistant", "content": t}),
            Step::Calls(calls) => {
                let calls: Vec<Value> = calls
                    .iter()
                    .enumerate()
                    .map(|(i, (name, args))| {
                        json!({"id": format!("c{n}-{i}"), "type": "function",
                               "function": {"name": name, "arguments": args.to_string()}})
                    })
                    .collect();
                json!({"role": "assistant", "content": "", "tool_calls": calls})
            }
            Step::Http(status, body) => {
                return Err(SendError::Http { status, body: body.into(), retry_after: Some(0.01) });
            }
            Step::Busy(body) => return Err(SendError::Http { status: 429, body: body.into(), retry_after: None }),
            Step::UntilCancelled => {
                self.waiting.store(true, Ordering::SeqCst);
                let started = Instant::now();
                while !wire.cancel().is_set() {
                    assert!(started.elapsed() < Duration::from_secs(30), "nobody cancelled this call");
                    std::thread::sleep(Duration::from_millis(2));
                }
                return Err(SendError::Cancelled);
            }
        };
        let resp = json!({"output": message, "status": "completed", "model": "house-model",
                          "usage": {"input_tokens": 10, "output_tokens": 5}});
        Ok(resp.as_object().cloned().expect("object"))
    }
}

/// `lookup` returns rows; `submit` takes the answer and ends the run.
struct Tools {
    ran: Arc<Mutex<Vec<String>>>,
}

impl ToolHost for Tools {
    fn specs(&self) -> Vec<Value> {
        ["lookup", "submit"]
            .iter()
            .map(|n| json!({"type": "function", "name": n, "description": n, "parameters": {"type": "object", "properties": {}}}))
            .collect()
    }
    fn call(&mut self, name: &str, args: &Value) -> Option<ToolReply> {
        self.ran.lock().expect("ran").push(name.into());
        match name {
            "lookup" => Some(format!("rows: {}", "customer row; ".repeat(400)).into()),
            "submit" => Some(ToolReply::Final(args["answer"].as_str().unwrap_or("").into())),
            _ => None,
        }
    }
}

struct Run {
    agent: Agent,
    sent: Arc<Mutex<Vec<Vec<Value>>>>,
    steps: Arc<Mutex<VecDeque<Step>>>,
    ran: Arc<Mutex<Vec<String>>>,
    waiting: Arc<AtomicBool>,
}

fn run_with(steps: Vec<Step>, cfg: Value) -> Run {
    let (sent, ran, waiting) = (Arc::default(), Arc::default(), Arc::<AtomicBool>::default());
    let steps = Arc::new(Mutex::new(VecDeque::from(steps)));
    let provider = Scripted { steps: Arc::clone(&steps), sent: Arc::clone(&sent), waiting: Arc::clone(&waiting) };
    let cfg = cfg.as_object().cloned().expect("cfg");
    let mut agent = Agent::in_memory(Box::new(provider), cfg, "Answer from the database.").expect("agent");
    agent.tool_host = Some(Box::new(Tools { ran: Arc::clone(&ran) }));
    Run { agent, sent, steps, ran, waiting }
}

fn model_calls(a: &Agent) -> i64 {
    a.meta["model_calls"].as_i64().unwrap_or(-1)
}

#[test]
fn a_final_tool_reply_ends_the_run_without_another_model_call() {
    let mut r = run_with(
        vec![Step::Calls(vec![
            ("lookup", json!({})),
            ("submit", json!({"answer": "42 customers"})),
            ("lookup", json!({})),
        ])],
        json!({"model": "house-model"}),
    );
    let (status, answer) = r.agent.submit("How many customers?", vec![]).expect("not cancelled");
    assert_eq!((status.as_str(), answer.as_str()), (FINISHED_BY_TOOL, "42 customers"));
    assert_eq!(
        (model_calls(&r.agent), r.sent.lock().expect("sent").len()),
        (1, 1),
        "no model call after the final tool"
    );
    assert_eq!(*r.ran.lock().expect("ran"), ["lookup", "submit"], "a call after the final one is not run");
    assert_eq!(r.agent.provider.open_calls(&r.agent.items), Vec::<Value>::new(), "every call has a result");
    let last = r.agent.items.last().expect("items");
    assert!(last["content"].as_str().is_some_and(|t| t.contains("submit ended the run")), "{last}");
    assert_eq!(r.agent.meta["status"], "idle");

    // The transcript stays valid: the same session takes the next question.
    r.steps.lock().expect("steps").push_back(Step::Say("Yes."));
    let (status, answer) = r.agent.submit("Are you sure?", vec![]).expect("not cancelled");
    assert_eq!((status.as_str(), answer.as_str()), ("replied", "Yes."));
}

#[test]
fn a_cancel_from_another_thread_ends_the_turn_at_once() {
    let mut r = run_with(vec![Step::UntilCancelled, Step::Say("Back.")], json!({"model": "house-model"}));
    let cancel = r.agent.cancel_handle();
    let waiting = Arc::clone(&r.waiting);
    let t = std::thread::spawn(move || {
        // Only once the call is in progress: an earlier cancel would end the turn before the model is called.
        while !waiting.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        cancel.cancel();
        Instant::now()
    });
    assert!(matches!(r.agent.submit("A long question", vec![]), Err(Cancelled)));
    let cancelled_at = t.join().expect("thread");
    assert!(cancelled_at.elapsed() < Duration::from_secs(2), "{:?}", cancelled_at.elapsed());
    r.agent.interrupted(); // as an interface does: closes open calls and clears the cancel
    assert_eq!(r.agent.submit("Go on", vec![]).expect("not cancelled").1, "Back.");
}

/// A rate limit in its type, under a code of the service's own.
const BUSY: &str = r#"{"error":{"message":"The model is receiving too many requests. Please retry shortly.","type":"rate_limit_error","code":"model_rejected_request"}}"#;

/// The waits the observer is told of.
fn waits(a: &mut Agent) -> Arc<Mutex<Vec<f64>>> {
    let waits: Arc<Mutex<Vec<f64>>> = Arc::default();
    let seen = Arc::clone(&waits);
    a.io.observer = Some(Box::new(move |kind, e| {
        if kind == "retry" {
            seen.lock().expect("waits").push(e["wait_s"].as_f64().unwrap_or(-1.0));
        }
    }));
    waits
}

#[test]
fn a_busy_service_is_waited_for() {
    let mut r = run_with(vec![Step::Busy(BUSY), Step::Say("42.")], json!({"model": "house-model"}));
    let waits = waits(&mut r.agent);
    assert_eq!(r.agent.submit("How many?", vec![]).expect("not cancelled"), ("replied".into(), "42.".into()));
    let waits = waits.lock().expect("waits").clone();
    assert!(waits.len() == 1 && (3.5..4.5).contains(&waits[0]), "{waits:?}");
}

/// A host that retries in its own provider sets 0, and gets every refusal back at once, with the service's message.
#[test]
fn zero_retries_means_one_request() {
    let cfg = json!({"model": "house-model", "stream_max_retries": 0, "request_max_retries": 0});
    for body in
        [BUSY, r#"{"error":{"message":"The model is receiving too many requests.","code":"rate_limit_exceeded"}}"#]
    {
        let mut r = run_with(vec![Step::Busy(body)], cfg.clone());
        let waits = waits(&mut r.agent);
        let (status, text) = r.agent.submit("How many?", vec![]).expect("not cancelled");
        assert_ne!(status, "replied");
        assert!(text.contains("The model is receiving too many requests."), "{text}");
        assert_eq!((r.sent.lock().expect("sent").len(), waits.lock().expect("waits").len()), (1, 0));
    }
}

#[test]
fn when_retries_run_out_the_services_own_message_is_shown() {
    let cfg = json!({"model": "house-model", "stream_max_retries": 1});
    let mut r = run_with(vec![Step::Busy(BUSY), Step::Busy(BUSY)], cfg);
    let (_, text) = r.agent.submit("How many?", vec![]).expect("not cancelled");
    assert!(
        text.contains("The model is receiving too many requests.") && text.contains("still after retrying"),
        "{text}"
    );
    assert_eq!(r.sent.lock().expect("sent").len(), 2);
}

#[test]
fn an_account_out_of_credit_is_not_retried() {
    let body = r#"{"error":{"message":"No credit left.","type":"rate_limit_error","code":"insufficient_quota"}}"#;
    let mut r = run_with(vec![Step::Busy(body)], json!({"model": "house-model"}));
    let (_, text) = r.agent.submit("How many?", vec![]).expect("not cancelled");
    assert!(text.contains("No credit left."), "{text}");
    assert_eq!(r.sent.lock().expect("sent").len(), 1);
}

#[test]
fn a_cancel_ends_the_wait_for_a_busy_service() {
    let mut r = run_with(vec![Step::Busy(BUSY)], json!({"model": "house-model"}));
    let cancel = r.agent.cancel_handle();
    let at: Arc<Mutex<Option<Instant>>> = Arc::default();
    let set = Arc::clone(&at);
    r.agent.io.observer = Some(Box::new(move |kind, _| {
        if kind == "retry" {
            *set.lock().expect("at") = Some(Instant::now());
            cancel.cancel();
        }
    }));
    assert!(matches!(r.agent.submit("How many?", vec![]), Err(Cancelled)));
    let waited = at.lock().expect("at").expect("a retry").elapsed();
    assert!(waited < Duration::from_secs(2), "{waited:?}");
}

#[test]
fn the_file_methods_do_nothing_or_say_so() {
    let mut r = run_with(vec![], json!({"model": "house-model"}));
    assert_eq!(r.agent.start(), Ok(false));
    assert_eq!(r.agent.prompt, "Answer from the database.", "start keeps the host's prompt");
    assert_eq!(r.agent.provider.name(), "host", "start keeps the host's provider");
    assert!(r.agent.lock().is_err());
    assert!(r.agent.switch_api("m", CHAT, &Obj::new()).is_err());
    let bad = json!({"compaction": {"enabled": "yes"}}).as_object().cloned().expect("object");
    assert!(Agent::in_memory(Box::new(Chat), bad, "").is_err(), "a bad config is refused");
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).expect("dir").flatten() {
        out.push(e.path());
        if e.path().is_dir() {
            out.extend(files_under(&e.path()));
        }
    }
    out.sort();
    out
}

/// The session below, in a process whose working, home and temporary directories are all in one empty place, with an
/// Emptyhand home, a key and the crash switch planted: nothing may be written there, and nothing planted may be used.
#[test]
fn an_in_memory_session_touches_no_file_and_no_environment_variable() {
    let root = std::env::temp_dir().join(format!("eh-embedded-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("home")).expect("dir");
    let priced = json!({"models": {"house-model": {"pricing": {"input": 1.0, "cached_input": 1.0, "output": 1.0}}}});
    std::fs::write(root.join("home/models.json"), priced.to_string()).expect("catalog");
    let before = files_under(&root);
    let mut c = Command::new(std::env::current_exe().expect("exe"));
    c.args(["--exact", "child_session", "--ignored", "--nocapture"]).current_dir(&root);
    for k in ["EMPTYHAND_HOME", "HOME", "USERPROFILE", "TMPDIR", "TEMP", "TMP"] {
        c.env(k, root.join("home"));
    }
    c.env("OPENAI_API_KEY", "sk-planted").env("EMPTYHAND_CRASH_AT", "1");
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("child");
    let started = Instant::now();
    while child.try_wait().expect("child").is_none() {
        if started.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
            break; // its output below says how far it got
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let o = child.wait_with_output().expect("child");
    let out = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert!(o.status.success() && out.contains("1 passed"), "{out}");
    assert_eq!(files_under(&root), before, "the session wrote a file");
    let _ = std::fs::remove_dir_all(&root);
}

/// A server error, a tool, an overflow with its compaction, a refused shell command, then the answer.
#[test]
#[ignore = "run by an_in_memory_session_touches_no_file_and_no_environment_variable"]
fn child_session() {
    let full = r#"{"error": {"code": "context_length_exceeded", "message": "too long"}}"#;
    let mut r = run_with(
        vec![
            Step::Http(500, "busy"),
            Step::Calls(vec![("lookup", json!({}))]),
            Step::Calls(vec![("lookup", json!({}))]),
            Step::Http(400, full),
            Step::Say("The person asked how many customers there are; two lookups ran."),
            Step::Calls(vec![("bash", json!({"command": "echo hi", "description": "try a shell"}))]),
            Step::Say("Done."),
        ],
        json!({"model": "house-model", "tools_only": false, "compaction": {"keep_recent_tokens": 1}}),
    );
    let events: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = Arc::clone(&events);
    r.agent.io.observer = Some(Box::new(move |kind, _| seen.lock().expect("events").push(kind.into())));
    let (status, answer) = r.agent.submit("How many customers?", vec![]).expect("not cancelled");
    assert_eq!((status.as_str(), answer.as_str()), ("replied", "Done."));
    let events = events.lock().expect("events").clone(); // not the guard: `finish` below tells the observer more
    for kind in ["retry", "compaction", "tool_start", "tool_end", "log"] {
        assert!(events.iter().any(|e| e == kind), "the observer saw no {kind}: {events:?}");
    }
    assert!(r.steps.lock().expect("steps").is_empty(), "every step was used");
    let text = serde_json::to_string(&r.agent.items).expect("json");
    assert!(text.contains("this session has no shell"), "bash is refused even with tools_only false: {text}");
    // The host is asked about every name, `bash` too; it has no such tool, and the agent runs nothing itself.
    assert_eq!(*r.ran.lock().expect("ran"), ["lookup", "lookup", "bash"]);
    assert_eq!(r.agent.meta["cost_known"], false, "the planted price catalogue was read");
    r.agent.finish("done", "Done.");
    #[cfg(not(feature = "faults"))]
    emptyhand_core::faults::point("a host must survive EMPTYHAND_CRASH_AT");
}
