//! The WebSocket mode against the scripted fake, before upstream's fixtures exist for it: each w_* scenario runs to
//! the end over the transport it should use, and a steer lands where it went in. (When spec/fixtures/w_*.json are
//! recorded, the replay test compares them with upstream exactly; this stays as the transport check.)

use std::path::PathBuf;

use emptyhand_api::Value;

fn spec() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("spec")
}

fn run(name: &str) -> Value {
    emptyhand_testkit::run_scenario(&spec(), name)
}

#[test]
fn websocket_scenarios() {
    let basic = run("w_basic");
    assert_eq!(basic["status"], "done", "{basic:#}");
    assert!(basic["paths"].as_array().unwrap().iter().all(|p| p == "ws:/responses"), "{:?}", basic["paths"]);

    let steer = run("w_steer");
    assert_eq!(steer["status"], "done", "{steer:#}");
    assert_eq!(steer["steers"].as_array().map(Vec::len), Some(1), "{steer:#}");
    let text = serde_json::to_string(&steer["transcript"]).unwrap();
    assert!(text.contains("Also say bye.") && text.contains("Bye."), "{text}");
    assert!(steer["journal"].as_array().unwrap().iter().filter(|k| *k == "user").count() >= 1);

    let at_call = run("w_steer_at_call");
    assert_eq!(at_call["status"], "done", "{at_call:#}");
    let text = serde_json::to_string(&at_call["transcript"]).unwrap();
    assert!(text.contains("Also say bye."), "the steer at a call waits for the next request: {text}");

    let refused = run("w_refused_403");
    assert_eq!(refused["status"], "done", "{refused:#}");
    assert!(refused["paths"].as_array().unwrap().iter().all(|p| p == "/responses"), "{:?}", refused["paths"]);

    let auto = run("w_auto_local");
    assert!(
        auto["paths"].as_array().unwrap().iter().all(|p| p == "/responses"),
        "auto stays on HTTP off api.openai.com"
    );
}
