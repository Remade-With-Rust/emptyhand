//! The person's lifecycle hooks, configured only in `$EMPTYHAND_HOME/config.json` (never from a repository). A port of
//! Freehand's `hooks.py` (v0.1.5).
//!
//! ```json
//! {"hooks": {
//!     "pre_bash":  [{"command": "~/.emptyhand/hooks/check.sh", "timeout_s": 10}],
//!     "post_bash": ["~/.emptyhand/hooks/log.sh"],
//!     "post_turn": ["~/.emptyhand/hooks/notify.sh"]
//! }}
//! ```
//!
//! Each hook receives a JSON event object on stdin. A non-zero exit from `pre_bash` blocks the command and returns its
//! stderr (or stdout) to the model as the refusal reason; other hooks are observational and never fail a turn. The hook
//! command itself is waited for; processes it starts in the background keep running after it exits. Commands run in
//! the shell the model's commands run in (Git for Windows' bash on Windows), so one hook script serves every system.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use emptyhand_api::{Obj, Value, json, py};

pub const EVENTS: &[&str] = &["on_session_start", "pre_bash", "post_bash", "post_turn"];
pub const DEFAULT_TIMEOUT_S: f64 = 15.0;
pub const MAX_TIMEOUT_S: f64 = 120.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub command: String,
    pub timeout_s: f64,
}

/// Hook specs for `event` from the user's config.json.
pub fn configured(event: &str) -> Vec<Spec> {
    specs(crate::load_settings().get("hooks"), event)
}

fn specs(raw: Option<&Value>, event: &str) -> Vec<Spec> {
    let Some(Value::Object(raw)) = raw else { return Vec::new() };
    let entries = match raw.get(event) {
        Some(v @ (Value::String(_) | Value::Object(_))) => vec![v.clone()],
        Some(Value::Array(a)) => a.clone(),
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for item in entries {
        match &item {
            Value::String(s) if !s.trim().is_empty() => {
                out.push(Spec { command: s.trim().into(), timeout_s: DEFAULT_TIMEOUT_S })
            }
            Value::Object(o) => {
                if let Some(Value::String(c)) = o.get("command")
                    && !c.trim().is_empty()
                {
                    let t = match o.get("timeout_s") {
                        None => DEFAULT_TIMEOUT_S,
                        Some(v) => py::float_of(v)
                            .filter(|f| !f.is_nan())
                            .map_or(DEFAULT_TIMEOUT_S, |t| t.clamp(1.0, MAX_TIMEOUT_S)),
                    };
                    out.push(Spec { command: c.trim().into(), timeout_s: t });
                }
            }
            _ => {}
        }
    }
    out
}

fn scratch() -> std::io::Result<std::fs::File> {
    let path = std::env::temp_dir().join(format!("emptyhand-hook-{}-{}", std::process::id(), fastrand_like()));
    let f = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path)?;
    // Unlinked at once where the system allows it; on Windows it goes when closed (see below).
    #[cfg(unix)]
    let _ = std::fs::remove_file(&path);
    #[cfg(not(unix))]
    TEMPS.with(|t| t.borrow_mut().push(path));
    Ok(f)
}

#[cfg(not(unix))]
thread_local! {
    static TEMPS: std::cell::RefCell<Vec<std::path::PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn cleanup() {
    #[cfg(not(unix))]
    TEMPS.with(|t| {
        for p in t.borrow_mut().drain(..) {
            let _ = std::fs::remove_file(p);
        }
    });
}

/// A name part no other hook running now has (two sessions in one process can run hooks at the same instant).
fn fastrand_like() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// The refusal reason from a non-zero hook: stderr if it has anything, else stdout (at most 64 KiB each, 1000 chars).
fn reason(stderr: &mut std::fs::File, stdout: &mut std::fs::File) -> String {
    for f in [stderr, stdout] {
        let mut buf = Vec::new();
        if f.seek(SeekFrom::Start(0)).is_ok() {
            let _ = f.take(64 * 1024).read_to_end(&mut buf);
        }
        let text = String::from_utf8_lossy(&buf).trim().to_string();
        if !text.is_empty() {
            return py::take_chars(&text, 1000).to_string();
        }
    }
    String::new()
}

fn shell_command(command: &str) -> Command {
    match emptyhand_core::bash::find_shell() {
        Some(sh) => {
            let mut c = Command::new(sh);
            c.arg("-c").arg(command);
            c
        }
        None => {
            let mut c = Command::new(if cfg!(windows) { "cmd" } else { "/bin/sh" });
            c.arg(if cfg!(windows) { "/C" } else { "-c" }).arg(command);
            c
        }
    }
}

/// Run the hooks configured for `event`. With `blocking`, the first non-zero exit returns its reason.
pub fn run_event(event: &str, payload: &Obj, cwd: Option<&Path>, blocking: bool) -> Option<String> {
    run_specs(&configured(event), event, payload, cwd, blocking)
}

fn run_specs(specs: &[Spec], event: &str, payload: &Obj, cwd: Option<&Path>, blocking: bool) -> Option<String> {
    if specs.is_empty() {
        return None;
    }
    let mut body = Obj::new();
    body.insert("event".into(), json!(event));
    body.extend(payload.clone());
    let body = format!("{}\n", py::dumps(&Value::Object(body), false));
    let result = (|| {
        for spec in specs {
            // Files, not pipes: waiting for EOF on a pipe would wait for any background process the hook started.
            let run = (|| -> std::io::Result<(Option<i32>, std::fs::File, std::fs::File)> {
                let mut stdin = scratch()?;
                stdin.write_all(body.as_bytes())?;
                stdin.seek(SeekFrom::Start(0))?;
                let (stdout, stderr) = (scratch()?, scratch()?);
                let mut cmd = shell_command(&spec.command);
                cmd.stdin(Stdio::from(stdin))
                    .stdout(Stdio::from(stdout.try_clone()?))
                    .stderr(Stdio::from(stderr.try_clone()?));
                if let Some(d) = cwd.filter(|d| d.is_dir()) {
                    cmd.current_dir(d);
                }
                let mut child = cmd.spawn()?;
                let deadline = Instant::now() + Duration::from_secs_f64(spec.timeout_s);
                loop {
                    if let Some(st) = child.try_wait()? {
                        return Ok((Some(st.code().unwrap_or(-1)), stdout, stderr));
                    }
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Ok((None, stdout, stderr));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            })();
            match run {
                Ok((None, _, _)) => {
                    if blocking {
                        return Some(format!(
                            "hook timed out after {}s",
                            py::float_repr(spec.timeout_s).trim_end_matches(".0")
                        ));
                    }
                }
                Err(e) => {
                    if blocking {
                        return Some(format!("hook could not run ({e})"));
                    }
                }
                Ok((Some(code), mut stdout, mut stderr)) => {
                    if blocking && code != 0 {
                        let r = reason(&mut stderr, &mut stdout);
                        return Some(if r.is_empty() { format!("hook exited with status {code}") } else { r });
                    }
                }
            }
        }
        None
    })();
    cleanup();
    result
}

/// Wire the person's hooks onto `agent`, and run on_session_start.
pub fn attach(agent: &mut emptyhand_core::Agent, session_dir: &Path, cwd: &Path) {
    let sid = session_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let place = emptyhand_core::home::shown(cwd);
    let pre = configured("pre_bash");
    let post = configured("post_bash");
    if !pre.is_empty() {
        let (sid, place, cwd) = (sid.clone(), place.clone(), cwd.to_path_buf());
        agent.pre_bash_hook = Some(Box::new(move |command: &str| {
            let payload = json!({"session": sid, "cwd": place, "command": command});
            run_specs(&pre, "pre_bash", payload.as_object().expect("object"), Some(&cwd), true)
        }));
    }
    if !post.is_empty() {
        let (sid, place, cwd) = (sid.clone(), place.clone(), cwd.to_path_buf());
        agent.post_bash_hook = Some(Box::new(move |command: &str, exit_code: i32, duration_s: f64| {
            let payload = json!({"session": sid, "cwd": place, "command": command, "exit_code": exit_code,
                                 "duration_s": (duration_s * 1000.0).round() / 1000.0});
            run_specs(&post, "post_bash", payload.as_object().expect("object"), Some(&cwd), false);
        }));
    }
    let payload = json!({"session": sid, "cwd": place});
    run_event("on_session_start", payload.as_object().expect("object"), Some(cwd), false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_as_upstream_reads_them() {
        let raw = json!({"pre_bash": "check.sh", "post_bash": [" log.sh ", {"command": "x", "timeout_s": 500},
                         {"command": "y", "timeout_s": "bad"}, {"command": "  "}, 3], "post_turn": {"command": "n", "timeout_s": 0}});
        assert_eq!(specs(Some(&raw), "pre_bash"), vec![Spec { command: "check.sh".into(), timeout_s: 15.0 }]);
        assert_eq!(
            specs(Some(&raw), "post_bash"),
            vec![
                Spec { command: "log.sh".into(), timeout_s: 15.0 },
                Spec { command: "x".into(), timeout_s: 120.0 },
                Spec { command: "y".into(), timeout_s: 15.0 }
            ]
        );
        assert_eq!(specs(Some(&raw), "post_turn"), vec![Spec { command: "n".into(), timeout_s: 1.0 }]);
        assert!(specs(Some(&json!([1])), "pre_bash").is_empty());
    }

    #[test]
    fn a_failing_pre_bash_hook_blocks_with_its_reason() {
        let payload = json!({"session": "s", "command": "rm -rf /"});
        let p = payload.as_object().expect("object");
        let block = vec![Spec { command: "cat >/dev/null; echo 'no deleting' >&2; exit 3".into(), timeout_s: 10.0 }];
        assert_eq!(run_specs(&block, "pre_bash", p, None, true).as_deref(), Some("no deleting"));
        let quiet = vec![Spec { command: "exit 4".into(), timeout_s: 10.0 }];
        assert_eq!(run_specs(&quiet, "pre_bash", p, None, true).as_deref(), Some("hook exited with status 4"));
        let pass = vec![Spec { command: "grep -q '\"event\": \"pre_bash\"'".into(), timeout_s: 10.0 }];
        assert_eq!(run_specs(&pass, "pre_bash", p, None, true), None);
        let slow = vec![Spec { command: "sleep 5".into(), timeout_s: 1.0 }];
        assert_eq!(run_specs(&slow, "pre_bash", p, None, true).as_deref(), Some("hook timed out after 1s"));
        assert_eq!(run_specs(&quiet, "post_bash", p, None, false), None);
    }
}
