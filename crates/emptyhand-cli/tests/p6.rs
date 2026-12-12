//! Gate P6: a Freehand session directory imports, continues and exports.
//!
//! spec/sessions/fixtures holds real Freehand sessions, made and continued through upstream's own headless command
//! line (spec/record/record_sessions.py). For each: lay out the session as Freehand left it (`before`) and the work
//! folder as it was, `emptyhand sessions import` it, then send the same messages with `emptyhand --resume ID -p MSG
//! --json` against the same script. Emptyhand must send the requests Freehand sent, print the same events, end with the
//! same transcript, counters, journal and files, and say the same things about the session (its info, first words,
//! timeline and Markdown export). Then `sessions export --freehand` writes it back out, and the export must be the
//! session again, paths moved to the new place.
//!
//! `EH_SESSION=name` runs one; `EH_SHOW=1` prints what differs in full.

use std::path::{Path, PathBuf};
use std::process::Command;

use emptyhand_api::{Obj, Value, json};
use emptyhand_core::home::shown;
use emptyhand_testkit::{Fake, first_diff, normalise, subst, temp_root};

const META_KEYS: &[&str] = &[
    "turn",
    "status",
    "finish_summary",
    "model_calls",
    "input_tokens",
    "cached_tokens",
    "cache_write_tokens",
    "output_tokens",
    "reasoning_tokens",
    "cost_usd",
    "last_context_tokens",
    "tool_calls",
    "bash_calls",
    "transcript_edits",
    "cost_known",
];
const INFO_KEYS: &[&str] = &["id", "cwd", "project", "interactive", "title", "turns", "has_messages"];
const SID: &str = "20261209-120000-p6abcd";
const SESSION_PATH_CHARS: usize = 160;

fn spec() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("spec")
}

fn materialise(files: &Obj, root: &Path, repl: &[(String, String)]) {
    use base64::Engine;
    for (rel, content) in files {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
        let bytes = match content {
            Value::String(_) => subst(content, repl).as_str().unwrap_or("").as_bytes().to_vec(),
            other => base64::engine::general_purpose::STANDARD
                .decode(other["base64"].as_str().unwrap_or(""))
                .expect("base64"),
        };
        std::fs::write(p, bytes).expect("write");
    }
}

/// Timings and stamps differ run to run: dropped everywhere before comparing.
fn untimed(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.iter().filter(|(k, _)| *k != "ts" && *k != "duration_s").map(|(k, x)| (k.clone(), untimed(x))).collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(untimed).collect()),
        other => other.clone(),
    }
}

fn read_json(p: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(p).unwrap_or_default()).unwrap_or(Value::Null)
}

fn journal_kinds(d: &Path) -> Value {
    json!(
        std::fs::read_to_string(d.join("log").join("journal.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .map(|e| e["kind"].clone())
            .collect::<Vec<_>>()
    )
}

fn files_of(dir: &Path) -> Obj {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Value)>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.filter_map(|e| e.ok()) {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let rel = p.strip_prefix(root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
                out.push((rel, json!(String::from_utf8_lossy(&std::fs::read(&p).unwrap_or_default()))));
            }
        }
    }
    let mut v = Vec::new();
    walk(dir, dir, &mut v);
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v.into_iter().collect()
}

fn the_end(d: &Path, work: &Path) -> Value {
    let meta = read_json(&d.join(".state").join("meta.json"));
    json!({
        "transcript": read_json(&d.join("transcript.json"))["items"],
        "meta": META_KEYS.iter().map(|k| (k.to_string(), meta.get(*k).cloned().unwrap_or(Value::Null))).collect::<Obj>(),
        "journal": journal_kinds(d),
        "work": files_of(work),
    })
}

fn run(name: &str, fx: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    let base: Value = serde_json::from_str(
        &std::fs::read_to_string(spec().join("scenarios").join(format!("{}.json", fx["base"].as_str().expect("base"))))
            .expect("base scenario"),
    )
    .expect("json");
    let sc: Value = serde_json::from_str(
        &std::fs::read_to_string(spec().join("sessions").join("scenarios").join(format!("{name}.json")))
            .expect("session scenario"),
    )
    .expect("json");
    let tmp = temp_root();
    // As recorded: the session directory's path is SESSION_PATH_CHARS long, since the prompt names the transcript's
    // path and the context estimates count it.
    let pad = SESSION_PATH_CHARS
        .checked_sub(format!("{}/home/sessions/{SID}", shown(&tmp)).chars().count())
        .expect("the scratch directory's path is too long to lay the session out at the recorded length");
    let (fh, home, work) = (tmp.join("freehand-home"), tmp.join(format!("home{}", "_".repeat(pad))), tmp.join("work"));
    let src = fh.join("sessions").join(SID);
    let d = home.join("sessions").join(SID);
    assert_eq!(shown(&d).chars().count(), SESSION_PATH_CHARS);
    for p in [&src, &home, &work] {
        std::fs::create_dir_all(p).expect("dirs");
    }
    let back = |dir: &Path| {
        vec![
            ("<SESSION>".to_string(), shown(dir)),
            ("<WORK>".to_string(), shown(&work)),
            ("<HOME>".to_string(), shown(&fh)),
            ("<TMP>".to_string(), shown(&tmp)),
            ("<SID>".to_string(), SID.to_string()),
        ]
    };
    materialise(fx["before"].as_object().expect("before"), &src, &back(&src));
    materialise(fx["work_before"].as_object().expect("work_before"), &work, &back(&src));

    let mut script: Vec<Value> = base["script"].as_array().cloned().unwrap_or_default();
    for step in sc["then"].as_array().expect("then") {
        script.extend(step["script"].as_array().cloned().unwrap_or_default());
    }
    let first = fx["first_requests"].as_u64().expect("first_requests") as usize;
    let repl = vec![("<SESSION>".to_string(), shown(&d)), ("<WORK>".to_string(), shown(&work))];
    let fake = Fake::start_at(fx["provider"].as_str().expect("provider"), script, repl, first);
    // Upstream sent the next message straight after the first run: "N min elapsed" in the status note (and the
    // context estimate that counts it) is as it was then when the session's clock starts now.
    let meta_path = src.join(".state").join("meta.json");
    let mut meta = read_json(&meta_path);
    meta["t0"] =
        json!(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_secs_f64());
    std::fs::write(&meta_path, serde_json::to_string(&meta).expect("json")).expect("meta");
    let cfg_path = src.join("config.json");
    let mut cfg = read_json(&cfg_path);
    cfg["api_base"] = json!(fake.url);
    std::fs::write(&cfg_path, serde_json::to_string_pretty(&cfg).expect("json")).expect("config");

    let bin = env!("CARGO_BIN_EXE_emptyhand");
    let command = |args: &[&str]| {
        let mut c = Command::new(bin);
        c.args(args)
            .current_dir(&work)
            .env("EMPTYHAND_HOME", &home)
            .env("EH_FAKE_KEY", "sk-fake")
            // the user upstream recorded as: it is in the tool specs, which the compaction baseline is keyed on
            .env("LOGNAME", "root")
            .env_remove("EMPTYHAND_SESSION");
        for (k, v) in base.get("env").and_then(Value::as_object).cloned().unwrap_or_default() {
            c.env(k, v.as_str().unwrap_or(""));
        }
        c.output().expect("run emptyhand")
    };
    let ours_paths = |dir: &Path| {
        let mut p = Vec::new();
        for (path, name) in
            [(dir, "<SESSION>"), (work.as_path(), "<WORK>"), (home.as_path(), "<HOME>"), (tmp.as_path(), "<TMP>")]
        {
            p.push((shown(path), name.to_string()));
            p.push((path.to_string_lossy().into_owned(), name.to_string()));
        }
        p.push((SID.to_string(), "<SID>".to_string()));
        // The history keeps the path the model typed before the import: the Freehand directory is <SESSION> too
        // (first, before <TMP> takes its start).
        p.insert(0, (shown(&src), "<SESSION>".to_string()));
        p
    };
    let paths = ours_paths(&d);
    let check = |problems: &mut Vec<String>, what: &str, want: &Value, got: &Value| {
        if let Some(diff) = first_diff(what, &untimed(want), &untimed(got)) {
            if std::env::var_os("EH_SHOW").is_some() {
                println!(
                    "--- {what} want:\n{}\n--- got:\n{}",
                    serde_json::to_string_pretty(want).unwrap_or_default(),
                    serde_json::to_string_pretty(got).unwrap_or_default()
                );
            }
            problems.push(diff);
        }
    };

    // import
    let out = command(&["sessions", "import", &shown(&src)]);
    if !out.status.success() || !d.join("session.json").exists() {
        problems.push(format!("import failed: {}", String::from_utf8_lossy(&out.stderr)));
        return problems;
    }

    // continue, message by message
    let seen_before = |fake: &Fake| fake.seen.lock().expect("seen").requests.len();
    for (i, step) in sc["then"].as_array().expect("then").iter().enumerate() {
        let k = seen_before(&fake);
        let out = command(&["--resume", SID, "-p", step["message"].as_str().expect("message"), "--json"]);
        let want = &fx["steps"][i];
        check(&mut problems, &format!("steps[{i}].exit"), &want["exit"], &json!(out.status.code().unwrap_or(-1)));
        let requests: Vec<Value> = fake.seen.lock().expect("seen").requests[k..].to_vec();
        check(&mut problems, &format!("steps[{i}].requests"), &want["requests"], &normalise(&json!(requests), &paths));
        let mut events: Vec<Value> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        let mut want_events = want["events"].as_array().cloned().unwrap_or_default();
        for e in events.iter_mut().chain(want_events.iter_mut()) {
            if e["type"] == "session" {
                e["version"] = Value::Null;
            }
        }
        check(&mut problems, &format!("steps[{i}].events"), &json!(want_events), &normalise(&json!(events), &paths));
        if !out.status.success() && want["exit"] == json!(0) {
            problems.push(format!("steps[{i}] stderr: {}", String::from_utf8_lossy(&out.stderr)));
        }
    }

    // what is said about it
    let info = emptyhand_session_info(&home, &d);
    check(
        &mut problems,
        "info",
        &fx["info"],
        &normalise(
            &json!(
                INFO_KEYS
                    .iter()
                    .map(|k| (k.to_string(), info.get(*k).cloned().unwrap_or(Value::Null)))
                    .collect::<Obj>()
            ),
            &paths,
        ),
    );
    check(
        &mut problems,
        "first_user_text",
        &fx["first_user_text"],
        &normalise(&json!(emptyhand_session::first_user_text(&d)), &paths),
    );
    let timeline: Vec<Value> = emptyhand_session::export::timeline(&d).into_iter().map(Value::Object).collect();
    check(&mut problems, "timeline", &fx["timeline"], &normalise(&json!(timeline), &paths));
    let want_md = fx["markdown"].as_str().unwrap_or("").replacen("Freehand session `", "Emptyhand session `", 1);
    check(
        &mut problems,
        "markdown",
        &json!(want_md),
        &normalise(&json!(emptyhand_session::export::export_markdown(&d, 60)), &paths),
    );

    // how it ends
    let after = fx["after"].as_object().expect("after");
    let want_end = {
        let meta: Value =
            serde_json::from_str(after[".state/meta.json"].as_str().unwrap_or("null")).unwrap_or(Value::Null);
        let transcript: Value =
            serde_json::from_str(after["transcript.json"].as_str().unwrap_or("null")).unwrap_or(Value::Null);
        let journal: Vec<Value> = after["log/journal.jsonl"]
            .as_str()
            .unwrap_or("")
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .map(|e| e["kind"].clone())
            .collect();
        json!({"transcript": transcript["items"],
               "meta": META_KEYS.iter().map(|k| (k.to_string(), meta.get(*k).cloned().unwrap_or(Value::Null))).collect::<Obj>(),
               "journal": journal, "work": fx["work_after"]})
    };
    check(&mut problems, "end", &normalise(&want_end, &[]), &normalise(&the_end(&d, &work), &paths));

    // export back out as a Freehand session: the same session, its paths at the new place
    let dest = tmp.join("exported").join(SID);
    std::fs::create_dir_all(dest.parent().expect("parent")).expect("dirs");
    let out = command(&["sessions", "export", SID, "--freehand", &shown(&dest)]);
    if !out.status.success() {
        problems.push(format!("export failed: {}", String::from_utf8_lossy(&out.stderr)));
    } else {
        let here = normalise(&the_end(&d, &work), &paths);
        let there = normalise(&the_end(&dest, &work), &ours_paths(&dest));
        check(&mut problems, "exported", &here, &there);
        let moved = std::fs::read_to_string(dest.join("log").join("journal.jsonl")).unwrap_or_default();
        if moved.contains(&shown(&d)) {
            problems.push("the exported journal still names the Emptyhand session directory".into());
        }
        let timeline_there: Vec<Value> =
            emptyhand_session::export::timeline(&dest).into_iter().map(Value::Object).collect();
        check(
            &mut problems,
            "exported timeline",
            &fx["timeline"],
            &normalise(&json!(timeline_there), &ours_paths(&dest)),
        );
    }
    if problems.is_empty() {
        let _ = std::fs::remove_dir_all(&tmp);
    }
    problems
}

/// `session::info` reads `$EMPTYHAND_HOME` only through the session directory it is given.
fn emptyhand_session_info(_home: &Path, d: &Path) -> Obj {
    emptyhand_session::info(d).unwrap_or_default()
}

#[test]
fn freehand_sessions_import_continue_and_export() {
    let dir = spec().join("sessions").join("fixtures");
    let only = std::env::var("EH_SESSION").ok();
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("fixtures")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().trim_end_matches(".json").to_string())
        .collect();
    names.sort();
    let mut failed = Vec::new();
    let mut ran = 0;
    for name in names.iter().filter(|n| only.as_deref().is_none_or(|o| o == n.as_str())) {
        ran += 1;
        let fx: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(format!("{name}.json"))).expect("fixture"))
                .expect("json");
        let problems = run(name, &fx);
        if problems.is_empty() {
            println!("ok   {name}");
        } else {
            println!("FAIL {name}:\n  {}", problems.join("\n  "));
            failed.push(name.clone());
        }
    }
    assert!(ran > 0, "no session fixture ran");
    assert!(
        failed.is_empty(),
        "{} of {ran} Freehand sessions did not import, continue and export as upstream: {failed:?}",
        failed.len()
    );
}
