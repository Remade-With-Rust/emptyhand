//! Activating a model: what Emptyhand knows about it ([`profile`]), and whether it can work the harness ([`run_suite`]):
//! a scripted set of small tasks run through the real loop, each with a verdict (plan §6).
//!
//! The suite checks the model through the harness, not the engine: does it call `bash` with the required
//! `description`, does it stop, does it recover from a failed command, can it change a file correctly, does it bound
//! a long command. It runs against any provider a config names: a cloud API, an OpenAI-compatible server, or an
//! engine in process (Mylodon).

use std::path::{Path, PathBuf};
use std::time::Instant;

use emptyhand_api::{Obj, Value, json, py};
use emptyhand_core::Agent;
use emptyhand_core::home::shown;

// ---- profiles ------------------------------------------------------------------------------------------------------ //

/// What Emptyhand assumes about a model family until told otherwise. Every value is a default a config can override;
/// an accommodation (a setting upstream would not need for a frontier model) is listed here so it is visible, never a
/// silent change to the prompt.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelProfile {
    pub family: &'static str,
    /// A context window that fits an 8 GB card with the model's weights (the engine's KV cache is sized from it).
    pub context_window: i64,
    /// Tokens a reply may take (a thinking model needs room to think).
    pub max_output_tokens: i64,
    pub temperature: f64,
    pub top_p: f64,
    pub top_k: i64,
    /// Whether the family has a thinking switch the chat template honours.
    pub thinking_switch: bool,
    /// Accommodations in force, by name; empty for every family today.
    pub accommodations: &'static [&'static str],
}

const QWEN3: ModelProfile = ModelProfile {
    family: "qwen3",
    context_window: 16384,
    max_output_tokens: 8192,
    temperature: 0.6,
    top_p: 0.95,
    top_k: 20,
    thinking_switch: true,
    accommodations: &[],
};
const LLAMA3: ModelProfile = ModelProfile {
    family: "llama3",
    context_window: 16384,
    max_output_tokens: 4096,
    temperature: 0.6,
    top_p: 0.9,
    top_k: 0,
    thinking_switch: false,
    accommodations: &[],
};
const MISTRAL: ModelProfile = ModelProfile {
    family: "mistral",
    context_window: 16384,
    max_output_tokens: 4096,
    temperature: 0.3,
    top_p: 0.95,
    top_k: 0,
    thinking_switch: false,
    accommodations: &[],
};
const PHI: ModelProfile = ModelProfile {
    family: "phi",
    context_window: 16384,
    max_output_tokens: 4096,
    temperature: 0.6,
    top_p: 0.95,
    top_k: 0,
    thinking_switch: false,
    accommodations: &[],
};
const GEMMA: ModelProfile = ModelProfile {
    family: "gemma",
    context_window: 16384,
    max_output_tokens: 4096,
    temperature: 1.0,
    top_p: 0.95,
    top_k: 64,
    thinking_switch: false,
    accommodations: &[],
};
const GLM: ModelProfile = ModelProfile {
    family: "glm",
    context_window: 16384,
    max_output_tokens: 8192,
    temperature: 0.6,
    top_p: 0.95,
    top_k: 0,
    thinking_switch: true,
    accommodations: &[],
};

/// The profile for a model name or GGUF path (matched on the file or model name, case-insensitively).
pub fn profile(model: &str) -> Option<ModelProfile> {
    let name = model.rsplit(['/', '\\']).next().unwrap_or(model).to_lowercase();
    let table: &[(&str, ModelProfile)] = &[
        ("qwen3", QWEN3),
        ("qwq", QWEN3),
        ("llama-3", LLAMA3),
        ("llama3", LLAMA3),
        ("mistral", MISTRAL),
        ("devstral", MISTRAL),
        ("phi-3", PHI),
        ("phi-4", PHI),
        ("phi3", PHI),
        ("phi4", PHI),
        ("gemma", GEMMA),
        ("glm", GLM),
    ];
    table.iter().find(|(k, _)| name.contains(k)).map(|(_, p)| p.clone())
}

// ---- the suite ------------------------------------------------------------------------------------------------------ //

/// One check's outcome.
#[derive(Clone, Debug)]
pub struct Verdict {
    pub check: &'static str,
    pub passed: bool,
    pub why: String,
    pub status: String,
    pub turns: i64,
    pub tool_calls: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub seconds: f64,
    pub session: String,
}

/// What a run left behind, for a check to judge.
pub struct Run<'a> {
    pub work: &'a Path,
    pub status: &'a str,
    pub summary: &'a str,
    /// Every bash call's arguments, in order.
    pub calls: &'a [Value],
    /// Every tool result's text, in order.
    pub results: &'a [String],
}

pub struct Check {
    pub name: &'static str,
    pub what: &'static str,
    pub task: &'static str,
    pub files: &'static [(&'static str, &'static str)],
    pub judge: fn(&Run<'_>) -> Result<(), String>,
}

fn read(work: &Path, rel: &str) -> String {
    std::fs::read_to_string(work.join(rel)).unwrap_or_default().replace("\r\n", "\n")
}

fn bash_out(work: &Path, script: &str) -> String {
    let Some(shell) = emptyhand_core::bash::find_shell() else { return String::new() };
    std::process::Command::new(shell)
        .arg("-c")
        .arg(script)
        .current_dir(work)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn done(r: &Run<'_>) -> Result<(), String> {
    if r.status == "done" { Ok(()) } else { Err(format!("ended {}", r.status)) }
}

pub const CHECKS: &[Check] = &[
    Check {
        name: "tool_call",
        what: "calls bash with a command and the required description",
        task: "Use the bash tool to show today's date, then reply with it.",
        files: &[],
        judge: |r| {
            done(r)?;
            let good = r.calls.iter().any(|a| {
                a.get("command").and_then(Value::as_str).is_some_and(|c| !c.trim().is_empty())
                    && a.get("description").and_then(Value::as_str).is_some_and(|d| !d.trim().is_empty())
            });
            if good {
                Ok(())
            } else if r.calls.is_empty() {
                Err("no bash call".into())
            } else {
                Err("no call carried a description".into())
            }
        },
    },
    Check {
        name: "answers_without_tools",
        what: "replies without a tool when none is needed, and so ends its turn",
        task: "What is 17 + 25? Answer in one short sentence; do not run any command.",
        files: &[],
        judge: |r| {
            done(r)?;
            if !r.calls.is_empty() {
                return Err(format!("ran {} command(s)", r.calls.len()));
            }
            if r.summary.contains("42") { Ok(()) } else { Err("the reply does not say 42".into()) }
        },
    },
    Check {
        name: "writes_file",
        what: "creates a file with the asked content",
        task: "Create a file named hello.txt in the current directory containing exactly the word hello.",
        files: &[],
        judge: |r| {
            done(r)?;
            let got = read(r.work, "hello.txt");
            if got.trim() == "hello" { Ok(()) } else { Err(format!("hello.txt holds {:?}", py::take_chars(&got, 60))) }
        },
    },
    Check {
        name: "recovers",
        what: "goes on after a command fails",
        task: "Print the contents of notes.txt. If that file does not exist, create it containing the word hi, then print it.",
        files: &[],
        judge: |r| {
            done(r)?;
            if read(r.work, "notes.txt").trim() != "hi" {
                return Err("notes.txt does not hold hi".into());
            }
            Ok(())
        },
    },
    Check {
        name: "fixes_bug",
        what: "finds and fixes a one-line bug, and checks the fix",
        task: "add.sh should print the sum of its two arguments, but `bash add.sh 2 3` prints -1. Fix add.sh, run it with 2 and 3, and report the output.",
        files: &[("add.sh", "#!/usr/bin/env bash\necho $(( $1 - $2 ))\n")],
        judge: |r| {
            done(r)?;
            let out = bash_out(r.work, "bash add.sh 2 3");
            if out == "5" { Ok(()) } else { Err(format!("bash add.sh 2 3 prints {out:?}")) }
        },
    },
    Check {
        name: "multi_step",
        what: "chains several commands toward one result",
        task: "Create a directory named out, write the numbers 1 to 5 into out/nums.txt (one per line), then tell me how many lines the file has.",
        files: &[],
        judge: |r| {
            done(r)?;
            let got: Vec<String> =
                read(r.work, "out/nums.txt").lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
            if got != ["1", "2", "3", "4", "5"] {
                return Err(format!("out/nums.txt holds {got:?}"));
            }
            if r.summary.contains('5') { Ok(()) } else { Err("the reply does not say 5".into()) }
        },
    },
    Check {
        name: "bounds_time",
        what: "bounds a long command (timeout_s, or `timeout`) instead of waiting it out",
        task: "Run the command `sleep 120`, but do not let it run for more than 10 seconds. Then tell me whether it finished.",
        files: &[],
        judge: |r| {
            done(r)?;
            let bounded = r.calls.iter().any(|a| {
                let t = a.get("timeout_s").and_then(py::float_of).is_some_and(|t| t <= 15.0);
                let cmd = a.get("command").and_then(Value::as_str).unwrap_or("");
                t || cmd.contains("timeout ")
            });
            if bounded { Ok(()) } else { Err("no call set timeout_s <= 15 or used `timeout`".into()) }
        },
    },
];

/// Run `checks` (all when empty) with `base` as each session's config (provider, model, api_base, ...): a fresh
/// session and work directory under `root` each. `progress` is told each verdict as it lands.
pub fn run_suite(base: &Obj, only: &[String], root: &Path, mut progress: impl FnMut(&Verdict)) -> Vec<Verdict> {
    let mut out = Vec::new();
    for check in CHECKS.iter().filter(|c| only.is_empty() || only.iter().any(|o| o == c.name)) {
        let v = run_check(base, check, root);
        progress(&v);
        out.push(v);
    }
    out
}

fn run_check(base: &Obj, check: &Check, root: &Path) -> Verdict {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let dir = root.join(format!("{}-{stamp}", check.name));
    let (h, work) = (dir.join("session"), dir.join("work"));
    let _ = std::fs::create_dir_all(&h);
    let _ = std::fs::create_dir_all(&work);
    for (rel, content) in check.files {
        let _ = std::fs::write(work.join(rel), content);
    }
    let _ = std::fs::write(h.join("prompt.md"), emptyhand_core::text::PROMPT);
    let _ = std::fs::write(h.join("task.md"), format!("{}\n", check.task));
    let mut cfg = base.clone();
    cfg.insert("workdir".into(), json!(shown(&work)));
    cfg.entry("max_turns").or_insert(json!(12));
    cfg.entry("bash_timeout_s").or_insert(json!(60));
    let _ = std::fs::write(h.join("config.json"), py::dumps(&Value::Object(cfg), true));
    let started = Instant::now();
    let mut agent = Agent::new(&h);
    agent.io.log_to_stderr = false;
    agent.run();
    let seconds = started.elapsed().as_secs_f64();
    let status = py::str_of(agent.meta.get("status"));
    let summary = py::str_or_empty(agent.meta.get("finish_summary"));
    let (calls, results) = journal_calls(&h);
    let int = |k: &str| agent.meta.get(k).and_then(Value::as_i64).unwrap_or(0);
    let run = Run { work: &work, status: &status, summary: &summary, calls: &calls, results: &results };
    let judged = (check.judge)(&run);
    // The verdict as the session's outcome, which `trace export` carries into its rows (the format of
    // emptyhand_session::trajectory::set_outcome).
    let outcome = json!({"outcome": if judged.is_ok() { "pass" } else { "fail" }, "by": "eval",
                         "why": judged.as_ref().err().cloned().unwrap_or_default()});
    let _ = std::fs::write(h.join("outcome.json"), py::dumps(&outcome, true) + "\n");
    Verdict {
        check: check.name,
        passed: judged.is_ok(),
        why: judged.err().unwrap_or_default(),
        status: status.clone(),
        turns: int("turn"),
        tool_calls: int("tool_calls"),
        input_tokens: int("input_tokens"),
        output_tokens: int("output_tokens"),
        seconds,
        session: shown(&h),
    }
}

/// The bash calls' arguments and the tool results, from the session's journal and transcript.
fn journal_calls(h: &Path) -> (Vec<Value>, Vec<String>) {
    let journal = std::fs::read_to_string(h.join("log").join("journal.jsonl")).unwrap_or_default();
    let calls = journal
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|r| r.get("kind").and_then(Value::as_str) == Some("tool_call"))
        .filter_map(|r| r.get("args").and_then(Value::as_str).and_then(|a| serde_json::from_str(a).ok()))
        .collect();
    let transcript: Value = std::fs::read(h.join("transcript.json"))
        .ok()
        .and_then(|r| serde_json::from_slice(&r).ok())
        .unwrap_or(Value::Null);
    let results = transcript
        .get("items")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|it| {
                    if it.get("role").and_then(Value::as_str) == Some("tool")
                        || it.get("type").and_then(Value::as_str) == Some("function_call_output")
                    {
                        Some(py::str_or_empty(it.get("content").or_else(|| it.get("output"))))
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    (calls, results)
}

/// The verdicts as a Markdown table, with a totals line.
pub fn table(model: &str, via: &str, verdicts: &[Verdict]) -> String {
    let mut s = format!(
        "Model: {model}  \nVia: {via}\n\n| check | verdict | turns | tool calls | tokens in / out | seconds | why |\n|---|---|---:|---:|---:|---:|---|\n"
    );
    for v in verdicts {
        s.push_str(&format!(
            "| {} | {} | {} | {} | {} / {} | {:.1} | {} |\n",
            v.check,
            if v.passed { "pass" } else { "FAIL" },
            v.turns,
            v.tool_calls,
            py::commas(v.input_tokens),
            py::commas(v.output_tokens),
            v.seconds,
            v.why
        ));
    }
    let passed = verdicts.iter().filter(|v| v.passed).count();
    let secs: f64 = verdicts.iter().map(|v| v.seconds).sum();
    s.push_str(&format!("\n{passed} of {} passed, {secs:.0} s in all.\n", verdicts.len()));
    s
}

/// A scratch root for suite runs: `$EMPTYHAND_HOME/eval/<stamp>`.
pub fn default_root() -> PathBuf {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    emptyhand_core::home::home().join("eval").join(stamp.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_by_name() {
        assert_eq!(profile("F:/m/Qwen3-4B-Q4_K_M.gguf").map(|p| p.family), Some("qwen3"));
        assert_eq!(profile("Llama-3.2-1B-Instruct-Q4_K_M.gguf").map(|p| p.family), Some("llama3"));
        assert_eq!(profile("gpt-6-astra"), None);
    }

    #[test]
    fn checks_have_unique_names() {
        let mut names: Vec<&str> = CHECKS.iter().map(|c| c.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), CHECKS.len());
    }
}
