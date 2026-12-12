//! Gate P5: snapshot restore equals upstream on generated trees. spec/snapshots/fixture.json holds generated sessions
//! (spec/record/record_snapshots.py) run through upstream's Snapshots: every answer and the files after every step.
//! The same operations run here through ours.

use std::path::{Path, PathBuf};

use emptyhand_api::{Obj, Value, json};
use emptyhand_core::home::shown;
use emptyhand_session::snapshots::{SnapshotError, Snapshots};

#[allow(unsafe_code)]
fn set_home(p: &Path) {
    // SAFETY: one test function, run sequentially.
    unsafe { std::env::set_var("EMPTYHAND_HOME", shown(p)) }
}

struct Names(Vec<String>);

impl Names {
    fn norm(&mut self, v: &Value) -> Value {
        match v {
            Value::String(s) if s.len() == 40 && s.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)) => {
                let i = match self.0.iter().position(|x| x == s) {
                    Some(i) => i,
                    None => {
                        self.0.push(s.clone());
                        self.0.len() - 1
                    }
                };
                json!(format!("C{}", i + 1))
            }
            Value::Array(a) => Value::Array(a.iter().map(|x| self.norm(x)).collect()),
            Value::Object(o) => Value::Object(
                o.iter()
                    .filter(|(k, _)| *k != "time" && *k != "end_time")
                    .map(|(k, x)| (k.clone(), self.norm(x)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
}

fn files(work: &Path) -> Obj {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Value)>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().filter_map(|e| e.ok()) {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let rel = p.strip_prefix(root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
                out.push((rel, json!(std::fs::read_to_string(&p).unwrap_or_default())));
            }
        }
    }
    let mut v = Vec::new();
    walk(work, work, &mut v);
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v.into_iter().collect()
}

fn pairs(v: Vec<(String, String)>) -> Value {
    let mut v = v;
    v.sort();
    json!(v.into_iter().map(|(a, b)| json!([a, b])).collect::<Vec<_>>())
}

fn err(e: SnapshotError) -> Value {
    match e {
        SnapshotError::Conflict(p) => json!({"conflict": p}),
        other => json!({"error": other.to_string()}),
    }
}

fn run(case: &Value) -> Vec<Value> {
    let root = emptyhand_testkit::temp_root();
    let (home, work) = (root.join("home"), root.join("work"));
    let session = home.join("sessions").join("s1");
    std::fs::create_dir_all(&session).expect("session");
    std::fs::create_dir_all(&work).expect("work");
    set_home(&home);
    for (f, t) in case["initial"].as_object().expect("initial") {
        let p = work.join(f);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
        std::fs::write(p, t.as_str().unwrap_or("")).expect("write");
    }
    let snaps = Snapshots::new(&session, &work);
    let mut names = Names(Vec::new());
    let mut checkpoints: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for op in case["ops"].as_array().expect("ops") {
        let kind = op["op"].as_str().unwrap_or("");
        let back = |op: &Value, cps: &[String]| cps[cps.len() - op["back"].as_u64().unwrap_or(1) as usize].clone();
        let answer: Value = match kind {
            "write" => {
                let p = work.join(op["path"].as_str().unwrap_or(""));
                std::fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
                std::fs::write(p, op["text"].as_str().unwrap_or("")).expect("write");
                Value::Null
            }
            "delete" => {
                std::fs::remove_file(work.join(op["path"].as_str().unwrap_or(""))).expect("delete");
                Value::Null
            }
            "rename" => {
                let to = work.join(op["to"].as_str().unwrap_or(""));
                std::fs::create_dir_all(to.parent().expect("parent")).expect("dirs");
                std::fs::rename(work.join(op["path"].as_str().unwrap_or("")), to).expect("rename");
                Value::Null
            }
            "checkpoint" => {
                let c = snaps.checkpoint(op["label"].as_str().unwrap_or(""));
                checkpoints.push(c.clone().unwrap_or_default());
                json!(c)
            }
            "finish" => {
                let c = checkpoints.last().cloned().unwrap_or_default();
                let end = snaps.diff(&c, None, 0, "", &[]).expect("diff")["to"].as_str().unwrap_or("").to_string();
                snaps.finish(&c, &end);
                json!(end)
            }
            "changes_since" => snaps.changes_since(&back(op, &checkpoints)).map(pairs).unwrap_or_else(err),
            "diff" => snaps
                .diff(&back(op, &checkpoints), None, 400_000, "", &[])
                .map(|d| json!({"files": d["files"], "patch": d["patch"], "cut": d["cut"]}))
                .unwrap_or_else(err),
            "undo" => match snaps.undo(false, op["force"].as_bool().unwrap_or(false)) {
                Ok(None) => Value::Null,
                Ok(Some((cp, changes))) => json!({"checkpoint": cp, "changes": pairs(changes)}),
                Err(e) => err(e),
            },
            "restore_to" => snaps
                .restore_to(&back(op, &checkpoints), false, op["force"].as_bool().unwrap_or(false))
                .map(pairs)
                .unwrap_or_else(err),
            "preview_restore_to" => {
                snaps.preview_restore_to(&back(op, &checkpoints)).map(Value::Array).unwrap_or_else(err)
            }
            other => panic!("unknown op {other}"),
        };
        let entries = Value::Array(snaps.entries());
        out.push(
            json!({"op": kind, "answer": names.norm(&answer), "files": files(&work), "entries": names.norm(&entries)}),
        );
    }
    drop(snaps);
    let _ = std::fs::remove_dir_all(&root);
    out
}

#[test]
fn snapshots_match_upstream() {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/snapshots/fixture.json");
    let fx: Value = serde_json::from_slice(&std::fs::read(p).expect("fixture")).expect("json");
    let mut failed = Vec::new();
    let cases = fx["cases"].as_array().expect("cases");
    for case in cases {
        let got = run(case);
        let want = case["steps"].as_array().expect("steps");
        for (i, (w, g)) in want.iter().zip(&got).enumerate() {
            if let Some(d) = emptyhand_testkit::first_diff(
                &format!("{}/step{i}({})", case["name"].as_str().unwrap_or(""), w["op"]),
                w,
                g,
            ) {
                failed.push(d);
                break;
            }
        }
    }
    assert!(
        failed.is_empty(),
        "{} of {} generated sessions differ from upstream:\n{}",
        failed.len(),
        cases.len(),
        failed.join("\n")
    );
}
