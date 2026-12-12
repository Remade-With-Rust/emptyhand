//! Gates P2 and P4: every scenario in spec/scenarios, run through Emptyhand against the scripted fake, must send the
//! same requests and end the same way (status, exit code, summary, journal, counters, transcript, files) as upstream
//! Freehand did when spec/fixtures was recorded (spec/record/record.py).
//!
//! `EH_SCENARIO=name` runs one; `EH_SHOW=1` prints Emptyhand's record.

use std::path::PathBuf;

use emptyhand_api::Value;

fn spec() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("spec")
}

#[test]
fn replay_matches_upstream() {
    let spec = spec();
    let only = std::env::var("EH_SCENARIO").ok();
    let mut names: Vec<String> = std::fs::read_dir(spec.join("fixtures"))
        .expect("fixtures")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().trim_end_matches(".json").to_string())
        .collect();
    names.sort();
    let mut failed = Vec::new();
    let mut ran = 0;
    for name in names.iter().filter(|n| only.as_deref().is_none_or(|o| o == n.as_str())) {
        ran += 1;
        let raw = std::fs::read_to_string(spec.join("fixtures").join(format!("{name}.json"))).expect("fixture");
        let want: Value = serde_json::from_str(&raw).expect("fixture json");
        let got = emptyhand_testkit::run_scenario(&spec, name);
        if std::env::var_os("EH_SHOW").is_some() {
            println!("{}", serde_json::to_string_pretty(&got).expect("json"));
        }
        match emptyhand_testkit::first_diff("", &want, &got) {
            None => println!("ok   {name}"),
            Some(d) => {
                println!("FAIL {name}: {d}");
                failed.push(name.clone());
            }
        }
    }
    assert!(ran > 0, "no scenario ran");
    assert!(failed.is_empty(), "{} of {ran} scenarios differ from upstream: {failed:?}", failed.len());
}
