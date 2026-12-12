//! The three numbers of plan §5.8: list 1,000 sessions, resume a session with a 5 MB transcript, and a one-reply
//! headless run start to finish, each with and without the store (and the index in JSON and in oxicode).
//!
//! cargo run --release -p emptyhand-store --example measure -- [ROUNDS] [path/to/emptyhand(.exe)]
//!
//! Method: arms interleaved ABBA (the leading arm alternates by round), every arm the same work (the count is printed
//! and checked), a NULL arm (the same arm twice) per number for the floor, and the global minimum reported beside the
//! median. Clock: std::time::Instant (QueryPerformanceCounter on Windows, sub-microsecond).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use emptyhand_api::{Value, json};
use emptyhand_store::{Encoding, Entry, Index, SessionRecord, key, read_items};

fn ms(f: &mut dyn FnMut() -> usize) -> (f64, usize) {
    let t = Instant::now();
    let n = f();
    (t.elapsed().as_secs_f64() * 1e3, n)
}

struct Arm<'a> {
    name: &'a str,
    run: Box<dyn FnMut() -> usize + 'a>,
    times: Vec<f64>,
    count: Option<usize>,
}

fn median(v: &[f64]) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
    s[s.len() / 2]
}

fn min(v: &[f64]) -> f64 {
    v.iter().cloned().fold(f64::INFINITY, f64::min)
}

/// Run arms interleaved: round r runs them in order, then reversed, alternating the leader.
fn race(title: &str, arms: &mut [Arm], rounds: usize) {
    for r in 0..rounds {
        let order: Vec<usize> = if r % 2 == 0 { (0..arms.len()).collect() } else { (0..arms.len()).rev().collect() };
        for i in order {
            let a = &mut arms[i];
            let (t, n) = ms(&mut *a.run);
            if let Some(c) = a.count {
                assert_eq!(c, n, "{}: work count moved between rounds", a.name);
            }
            a.count = Some(n);
            a.times.push(t);
        }
    }
    println!("\n## {title}\n");
    println!("| arm | work | min ms | median ms |");
    println!("|---|---:|---:|---:|");
    for a in arms.iter() {
        println!("| {} | {} | {:.3} | {:.3} |", a.name, a.count.unwrap_or(0), min(&a.times), median(&a.times));
    }
}

fn scratch(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("eh-measure-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("dir");
    p
}

fn write(p: &Path, v: &Value) {
    std::fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
    std::fs::write(p, serde_json::to_vec_pretty(v).expect("json")).expect("write");
}

/// A session as Emptyhand leaves one after a few turns.
fn make_session(dir: &Path, i: usize, items: usize, out_bytes: usize) {
    write(
        &dir.join("session.json"),
        &json!({"id": dir.file_name().map(|n| n.to_string_lossy().into_owned()),
        "cwd": format!("C:/work/project-{}", i % 37), "project": format!("C:/work/project-{}", i % 37),
        "created": "2026-12-09T12:00:00-0700", "interactive": false}),
    );
    write(&dir.join("config.json"), &json!({"provider": "openai-chat", "model": "qwen3-4b", "workdir": "C:/work"}));
    write(
        &dir.join(".state").join("meta.json"),
        &json!({"turn": 3 + i % 9, "status": "done", "model_calls": 4,
        "input_tokens": 12000 + i, "cached_tokens": 9000, "output_tokens": 800, "cost_usd": 0.0, "t0": 1.0e9}),
    );
    let mut v = vec![json!({"role": "user", "content": format!("Fix the failing test in module {i}")})];
    let blob = "x".repeat(out_bytes);
    for k in 0..items {
        v.push(json!({"role": "assistant", "content": null, "tool_calls": [{"id": format!("c{k}"), "type": "function",
            "function": {"name": "bash", "arguments": format!("{{\"command\": \"cargo test -p m{k}\"}}")}}]}));
        v.push(json!({"role": "tool", "tool_call_id": format!("c{k}"), "content": format!("{blob}\n[exit 0, 0.4s]")}));
    }
    write(&dir.join("transcript.json"), &json!({"items": v}));
    std::fs::create_dir_all(dir.join("log")).expect("log");
    std::fs::write(
        dir.join("log").join("journal.jsonl"),
        "{\"ts\": 1.0, \"turn\": 1, \"kind\": \"user\", \"text\": \"x\"}\n",
    )
    .expect("journal");
}

#[allow(unsafe_code)]
fn set_env(k: &str, v: &Path) {
    // SAFETY: single-threaded here; nothing else reads the environment meanwhile.
    unsafe { std::env::set_var(k, v) }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let rounds: usize = args.get(1).and_then(|r| r.parse().ok()).unwrap_or(20);
    let bin = args.get(2).cloned();
    println!(
        "Method: in-process arms interleaved ABBA (leader alternates per round), {rounds} rounds, \
              wall clock Instant (QPC), global min and median per arm, null arm = the same arm twice; \
              work counts asserted equal across rounds."
    );

    // ---- 1. list 1,000 sessions ----
    let home = scratch("list");
    set_env("EMPTYHAND_HOME", &home);
    let sessions = home.join("sessions");
    let mut entries = Vec::new();
    for i in 0..1000 {
        let d = sessions.join(format!("20261209-{:06}-{:06x}", i, i * 7919));
        make_session(&d, i, 3, 200);
        entries.push(Entry::of(&d, &d.file_name().expect("name").to_string_lossy()));
    }
    let k = key(&home).expect("key");
    let json_idx = Index::new(&home, k.clone(), Encoding::Json);
    let oxi_idx = Index::new(&home, k.clone(), Encoding::Oxicode);
    json_idx.put_all(&entries).expect("json index");
    oxi_idx.put_all(&entries).expect("oxicode index");
    let size = |e: Encoding| entries.iter().map(|x| e.encode(x).expect("encode").len()).sum::<usize>();
    println!(
        "\nIndex entry bytes for 1,000 sessions: JSON {}, oxicode {}",
        size(Encoding::Json),
        size(Encoding::Oxicode)
    );
    let mut arms = vec![
        Arm {
            name: "files: open every session (upstream's way)",
            run: Box::new(|| emptyhand_session::all_sessions().len()),
            times: vec![],
            count: None,
        },
        Arm {
            name: "index, JSON entries",
            run: Box::new(|| json_idx.list().expect("list").len()),
            times: vec![],
            count: None,
        },
        Arm {
            name: "index checked against the files (what `sessions` runs)",
            run: Box::new(|| emptyhand_store::list(&home).expect("list").len()),
            times: vec![],
            count: None,
        },
        Arm {
            name: "index, oxicode entries",
            run: Box::new(|| oxi_idx.list().expect("list").len()),
            times: vec![],
            count: None,
        },
        Arm {
            name: "index, oxicode entries (null arm)",
            run: Box::new(|| oxi_idx.list().expect("list").len()),
            times: vec![],
            count: None,
        },
    ];
    race("List 1,000 sessions", &mut arms, rounds);
    drop(arms);

    // ---- 2. resume a 5 MB transcript ----
    let home2 = scratch("resume");
    let d = home2.join("sessions").join("20261209-big");
    make_session(&d, 1, 500, 10_000);
    let bytes = std::fs::metadata(d.join("transcript.json")).expect("size").len();
    let k2 = key(&home2).expect("key");
    {
        let mut rec = SessionRecord::open(&d, k2.clone()).expect("record");
        rec.sync_from_files(&d).expect("sync");
    }
    println!("\nTranscript: {bytes} bytes, {} items", read_items(&d).expect("items").len());
    let mut arms = vec![
        Arm {
            name: "files: parse transcript.json",
            run: Box::new(|| read_items(&d).expect("items").len()),
            times: vec![],
            count: None,
        },
        Arm {
            name: "record: open + read every item",
            run: Box::new(|| SessionRecord::open(&d, k2.clone()).expect("open").transcript().expect("items").len()),
            times: vec![],
            count: None,
        },
        Arm {
            name: "files (null arm)",
            run: Box::new(|| read_items(&d).expect("items").len()),
            times: vec![],
            count: None,
        },
    ];
    race("Resume a 5 MB transcript", &mut arms, rounds);
    drop(arms);

    // ---- 3. one-reply headless run, process start to exit ----
    let Some(bin) = bin else {
        println!("\n(no binary given: skipping the start-to-finish number)");
        return;
    };
    let home3 = scratch("cold");
    let work = home3.join("work");
    std::fs::create_dir_all(&work).expect("work");
    // one reply per request, for every request the rounds will make
    let script: Vec<Value> = (0..rounds * 4 + 8).map(|_| json!({"content": "Done."})).collect();
    let fake = emptyhand_testkit::Fake::start("openai-chat", script, vec![]);
    let run = |store: bool| -> usize {
        let mut c = Command::new(&bin);
        c.args(["--provider", "openai-chat", "--api-base", &fake.url, "--model", "fake", "-p", "Say done."])
            .current_dir(&work)
            .env("EMPTYHAND_HOME", home3.join("home"));
        if !store {
            c.env("EMPTYHAND_NO_STORE", "1");
        }
        let out = c.output().expect("run");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        usize::from(String::from_utf8_lossy(&out.stdout).contains("Done."))
    };
    let mut arms = vec![
        Arm { name: "files only (EMPTYHAND_NO_STORE=1)", run: Box::new(|| run(false)), times: vec![], count: None },
        Arm { name: "with the store", run: Box::new(|| run(true)), times: vec![], count: None },
        Arm { name: "with the store (null arm)", run: Box::new(|| run(true)), times: vec![], count: None },
    ];
    race("One-reply headless run, process start to exit", &mut arms, rounds);
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&home2);
    let _ = std::fs::remove_dir_all(&home3);
}
