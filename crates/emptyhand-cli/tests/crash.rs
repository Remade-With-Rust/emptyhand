//! Plan Phase 3 exit: a session survives a kill at any point and resumes.
//!
//! `EMPTYHAND_CRASH_AT=N` ends the process at its Nth persistence point (before and after every working-copy file
//! write, between a temporary file and its rename, with half a temporary file or half a journal line on disk, around
//! the record's commits). For every N the run reaches: start a real task with the real binary, let it die there, then
//! resume the session (`--resume ID -p`) and require that it finishes, that the file the task asked for exists, that
//! every request the model server saw was a valid conversation (each tool call answered: the fake refuses one that is
//! not), that the journal lost at most the one line a kill tore, and that the encrypted record agrees with the files.
//! A kill before the session exists is retried as a new run, which is what a person would do.

use std::path::{Path, PathBuf};
use std::process::Command;

use emptyhand_api::{Value, json};
use emptyhand_testkit::{Fake, temp_root};

/// The model: answer a person's message with one command, and the command's result with "Done.". A request whose tool
/// calls are not all answered gets the 400 a real API sends.
fn model() -> Fake {
    Fake::responding("openai-chat", |_, body| {
        let msgs = body.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut open: Vec<String> = Vec::new();
        for m in &msgs {
            for c in m.get("tool_calls").and_then(Value::as_array).cloned().unwrap_or_default() {
                open.push(c["id"].as_str().unwrap_or("").to_string());
            }
            if m["role"] == "tool" {
                let id = m["tool_call_id"].as_str().unwrap_or("");
                open.retain(|o| o != id);
            }
        }
        if !open.is_empty() {
            return json!({"http_error": 400, "body": {"error": {"message": format!("tool calls without results: {open:?}"),
                                                              "type": "invalid_request_error"}}});
        }
        // the person's last message: the harness's own notes (the status line after each turn) are user messages too
        let text = |m: &Value| match &m["content"] {
            Value::String(s) => s.clone(),
            Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect(),
            _ => String::new(),
        };
        let person = |m: &Value| m["role"] == "user" && !text(m).starts_with("[harness]");
        let last_user = msgs.iter().rposition(person).unwrap_or(0);
        if msgs[last_user..].iter().any(|m| m["role"] == "tool") {
            json!({"content": "Done."})
        } else {
            json!({"tool_calls": [{"name": "bash", "args": {"command": "printf hello > hello.txt", "description": "Write the file"}}]})
        }
    })
}

struct Run {
    code: i32,
    stderr: String,
}

fn emptyhand(home: &Path, work: &Path, args: &[&str], crash_at: Option<u64>) -> Run {
    let mut c = Command::new(env!("CARGO_BIN_EXE_emptyhand"));
    c.args(args).current_dir(work).env("EMPTYHAND_HOME", home).env_remove("EMPTYHAND_SESSION");
    match crash_at {
        Some(n) => c.env("EMPTYHAND_CRASH_AT", n.to_string()),
        None => c.env_remove("EMPTYHAND_CRASH_AT"),
    };
    let out = c.output().expect("run emptyhand");
    Run { code: out.status.code().unwrap_or(-1), stderr: String::from_utf8_lossy(&out.stderr).into_owned() }
}

fn the_session(home: &Path) -> Option<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(home.join("sessions"))
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .collect();
    v.sort();
    v.pop()
}

fn check_after(n: u64, home: &Path, work: &Path, d: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    if std::fs::read_to_string(work.join("hello.txt")).ok().as_deref() != Some("hello") {
        problems.push("hello.txt is not there".into());
    }
    let items = emptyhand_store::read_items(d);
    match &items {
        None => problems.push("transcript.json is unreadable".into()),
        Some(items) => {
            let mut open: Vec<String> = Vec::new();
            for m in items {
                for c in m.get("tool_calls").and_then(Value::as_array).cloned().unwrap_or_default() {
                    open.push(c["id"].as_str().unwrap_or("").to_string());
                }
                if m["role"] == "tool" {
                    open.retain(|o| o != m["tool_call_id"].as_str().unwrap_or(""));
                }
            }
            if !open.is_empty() {
                problems.push(format!("the transcript has unanswered tool calls {open:?}"));
            }
        }
    }
    let journal = std::fs::read_to_string(d.join("log").join("journal.jsonl")).unwrap_or_default();
    let bad = journal.lines().filter(|l| serde_json::from_str::<Value>(l).is_err()).count();
    if bad > 1 {
        problems.push(format!("{bad} journal lines do not parse"));
    }
    let key = emptyhand_store::key(home).expect("key");
    match emptyhand_store::SessionRecord::open(d, key) {
        Ok(rec) => {
            if items.as_ref().is_some_and(|i| rec.transcript().ok().as_ref() != Some(i)) {
                problems.push("the record's transcript differs from transcript.json".into());
            }
        }
        Err(e) => problems.push(format!("the record does not open: {e}")),
    }
    problems.into_iter().map(|p| format!("crash at {n}: {p}")).collect()
}

#[test]
fn a_session_survives_a_kill_at_any_point() {
    let fake = model();
    let mut failures = Vec::new();
    let mut points = 0;
    for n in 1..400u64 {
        let tmp = temp_root();
        let (home, work) = (tmp.join("home"), tmp.join("work"));
        std::fs::create_dir_all(&work).expect("work");
        let task = [
            "--provider",
            "openai-chat",
            "--api-base",
            &fake.url,
            "--model",
            "fake",
            "-p",
            "Create hello.txt containing hello.",
        ];
        let started = std::time::Instant::now();
        let first = emptyhand(&home, &work, &task, Some(n));
        if first.code != emptyhand_core::faults::CRASH_STATUS {
            // ran to the end without reaching point n: every point has been tried
            assert_eq!(first.code, 0, "the uncrashed run failed: {}", first.stderr);
            points = n - 1;
            let d = the_session(&home).expect("session");
            failures.extend(check_after(0, &home, &work, &d));
            let _ = std::fs::remove_dir_all(&tmp);
            break;
        }
        let resumed = match the_session(&home) {
            None => emptyhand(&home, &work, &task, None),
            Some(d) => {
                let sid = d.file_name().expect("name").to_string_lossy().into_owned();
                emptyhand(&home, &work, &["--resume", &sid, "-p", "Go on."], None)
            }
        };
        if resumed.code != 0 {
            failures.push(format!("crash at {n}: the resumed run exited {}: {}", resumed.code, resumed.stderr.trim()));
        } else if let Some(d) = the_session(&home) {
            failures.extend(check_after(n, &home, &work, &d));
        }
        println!(
            "point {n}: {}  ({:.1} s)",
            first.stderr.lines().find_map(|l| l.find("[crash point").map(|i| &l[i..])).unwrap_or("?"),
            started.elapsed().as_secs_f64()
        );
        if failures.is_empty() {
            let _ = std::fs::remove_dir_all(&tmp);
        }
    }
    println!("{points} crash points tried");
    assert!(points > 20, "only {points} crash points were reached: is EMPTYHAND_CRASH_AT wired?");
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}
