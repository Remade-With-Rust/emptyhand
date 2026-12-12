//! The trajectory export end to end: a real run against the scripted fake (a tool call, its result, a reply), its
//! call trace, and the training rows made from it, for each transcript format.

#![allow(unsafe_code, reason = "EMPTYHAND_HOME is set for the run under test")]

use std::path::Path;

use emptyhand_api::{Value, json};
use emptyhand_core::home::shown;
use emptyhand_testkit::{Fake, temp_root};

fn run(provider: &str, script: Vec<Value>) -> (std::path::PathBuf, Fake) {
    let tmp = temp_root();
    let (h, work, home) = (tmp.join("session"), tmp.join("work"), tmp.join("home"));
    for d in [&h, &work, &home] {
        std::fs::create_dir_all(d).expect("dir");
    }
    let fake = Fake::start(provider, script, vec![]);
    std::fs::write(h.join("prompt.md"), emptyhand_core::text::PROMPT).expect("prompt");
    std::fs::write(h.join("task.md"), "Say hi with bash.\n").expect("task");
    // the Messages fake wants a key, as the recorded Anthropic scenarios give it one
    let (model, key_env) =
        if provider == "anthropic" { ("claude-opus-5-5", json!("EH_FAKE_KEY")) } else { ("fake", Value::Null) };
    let cfg = json!({"api_base": fake.url, "model": model, "workdir": shown(&work), "bash_timeout_s": 20, "api_key_env": key_env,
                     "pricing_per_token": {"input": 1e-5, "cached_input": 1e-6, "output": 5e-5}, "provider": provider});
    std::fs::write(h.join("config.json"), serde_json::to_vec(&cfg).expect("json")).expect("config");
    // SAFETY: each test sets the same value before its run; nothing reads it concurrently in a way that matters.
    unsafe {
        std::env::set_var("EMPTYHAND_HOME", shown(&home));
        std::env::set_var("EH_FAKE_KEY", "sk-fake");
    }
    let mut agent = emptyhand_core::Agent::new(&h);
    agent.io.log_to_stderr = false;
    let lock = agent.lock().expect("lock");
    let rc = agent.run();
    let meta = std::fs::read_to_string(h.join(".state").join("meta.json")).unwrap_or_default();
    assert_eq!(rc, 0, "{provider}: the run finishes: {meta}");
    drop(lock);
    (h, fake)
}

fn check(h: &Path, provider: &str) {
    let rows = emptyhand_session::trajectory::rows(h);
    assert_eq!(rows.len(), 1, "{provider}: one stretch of conversation, one row: {rows:#?}");
    let row = &rows[0];
    let msgs = row["messages"].as_array().expect("messages");
    let roles: Vec<&str> = msgs.iter().map(|m| m["role"].as_str().unwrap_or("?")).collect();
    assert_eq!(roles.first(), Some(&"system"), "{provider}: the system prompt first: {roles:?}");
    assert!(msgs[0]["content"].as_str().is_some_and(|s| s.len() > 100), "{provider}: the real prompt");
    let call = msgs
        .iter()
        .find(|m| m["role"] == "assistant" && m.get("tool_calls").is_some())
        .expect("an assistant turn with a tool call");
    assert_eq!(call["tool_calls"][0]["function"]["name"], "bash", "{provider}");
    let result = msgs.iter().find(|m| m["role"] == "tool").expect("the tool's result");
    assert!(result["content"].to_string().contains("hi"), "{provider}: the command's output: {result}");
    let last = msgs.last().expect("last");
    assert_eq!(last["role"], "assistant", "{provider}: the reply ends the row");
    assert!(last["content"].to_string().contains("Done"), "{provider}: {last}");
    let tools = row["tools"].as_array().expect("tools");
    assert!(tools.iter().any(|t| t["function"]["name"] == "bash"), "{provider}: tools in chat shape");
    assert!(!row.to_string().contains("cache_control"), "{provider}: no wire-only markers");
    assert_eq!(row["meta"]["provider"], provider);
}

#[test]
fn a_session_becomes_training_rows_in_every_format() {
    let args = json!({"command": "echo hi", "description": "say hi"});
    let cases = [
        (
            "openai-responses",
            vec![json!([{"call": {"name": "bash", "args": args}}]), json!([{"say": "Done: said hi."}])],
        ),
        (
            "openai-chat",
            vec![json!({"tool_calls": [{"name": "bash", "args": args}]}), json!({"content": "Done: said hi."})],
        ),
        ("anthropic", vec![json!([{"call": {"name": "bash", "args": args}}]), json!([{"text": "Done: said hi."}])]),
    ];
    for (provider, script) in cases {
        let (h, _fake) = run(provider, script);
        check(&h, provider);
    }
}
