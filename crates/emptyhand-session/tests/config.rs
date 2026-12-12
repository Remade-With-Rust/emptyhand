//! The config fixture (spec/config/fixture.json, recorded by spec/record/record_config.py from upstream's session
//! module): every question asked of upstream is asked here, in a fresh scratch home, and the answers must be equal.

use std::path::{Path, PathBuf};

use emptyhand_api::{Obj, Value, json};
use emptyhand_core::home::shown;
use emptyhand_session::{models, services};

fn fixture() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/config/fixture.json");
    serde_json::from_slice(&std::fs::read(p).expect("fixture")).expect("json")
}

#[allow(unsafe_code)]
fn set_env(k: &str, v: Option<&str>) {
    // SAFETY: one test function, run sequentially; nothing else reads the environment meanwhile.
    unsafe {
        match v {
            Some(v) => std::env::set_var(k, v),
            None => std::env::remove_var(k),
        }
    }
}

fn scratch(settings: Option<&Value>, models_json: Option<&Value>) -> (PathBuf, PathBuf) {
    let root = emptyhand_testkit::temp_root();
    let (home, work) = (root.join("home"), root.join("work"));
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&work).expect("work");
    if let Some(s) = settings {
        std::fs::write(home.join("config.json"), serde_json::to_vec(s).expect("json")).expect("settings");
    }
    if let Some(m) = models_json {
        std::fs::write(home.join("models.json"), serde_json::to_vec(m).expect("json")).expect("models");
    }
    set_env("EMPTYHAND_HOME", Some(&shown(&home)));
    (home, work)
}

/// <HOME>/<WORK>, generated connection ids as <ID1>.. in order of appearance, times as <TIME>.
struct Names(Vec<String>);

impl Names {
    fn norm(&mut self, v: &Value, paths: &[(String, &str)]) -> Value {
        match v {
            Value::String(s) => {
                let mut s = s.clone();
                for (raw, name) in paths {
                    s = s.replace(raw.as_str(), name);
                }
                if s.len() == 12 && s.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)) {
                    let i = match self.0.iter().position(|x| *x == s) {
                        Some(i) => i,
                        None => {
                            self.0.push(s.clone());
                            self.0.len() - 1
                        }
                    };
                    return json!(format!("<ID{}>", i + 1));
                }
                json!(s)
            }
            Value::Array(a) => Value::Array(a.iter().map(|x| self.norm(x, paths)).collect()),
            Value::Object(o) => Value::Object(
                o.iter()
                    .map(|(k, x)| {
                        let k2 = self.norm(&json!(k), paths).as_str().unwrap_or("").to_string();
                        let x2 =
                            if k == "fetched" || k == "catalog_synced" { json!("<TIME>") } else { self.norm(x, paths) };
                        (k2, x2)
                    })
                    .collect(),
            ),
            other => other.clone(),
        }
    }
}

fn check(problems: &mut Vec<String>, what: &str, want: &Value, got: &Value) {
    if let Some(d) = emptyhand_testkit::first_diff(what, want, got) {
        problems.push(d);
    }
}

fn obj(v: &Value) -> Obj {
    v.as_object().cloned().unwrap_or_default()
}

fn rm(home: &Path) {
    let _ = std::fs::remove_dir_all(home.parent().expect("root"));
}

#[test]
fn config_answers_match_upstream() {
    let fx = fixture();
    let mut problems = Vec::new();
    for k in ["AWS_REGION", "AWS_DEFAULT_REGION", "GOOGLE_CLOUD_PROJECT", "CLOUDSDK_CORE_PROJECT", "GCLOUD_PROJECT"] {
        set_env(k, None);
    }
    for (name, want) in fx["new_config"].as_object().expect("new_config") {
        let case = config_case(name);
        let (home, work) = scratch(case.get("settings"), case.get("models"));
        let interactive = case.get("interactive").and_then(Value::as_bool).unwrap_or(false);
        let got = emptyhand_session::new_config(&work, interactive, &obj(case.get("overrides").unwrap_or(&json!({}))))
            .map(Value::Object)
            .unwrap_or_else(|e| json!({"error": e}));
        let got = Names(Vec::new()).norm(&got, &[(shown(&work), "<WORK>"), (shown(&home), "<HOME>")]);
        check(&mut problems, &format!("new_config/{name}"), want, &got);
        rm(&home);
    }
    for case in fx["service_settings"].as_array().expect("service_settings") {
        let (home, _) = scratch(Some(&json!({})), None);
        let env = obj(case.get("env").unwrap_or(&json!({})));
        for (k, v) in &env {
            set_env(k, v.as_str());
        }
        let service = case["service"].as_str().expect("service");
        let got = match services::service_settings(
            service,
            &obj(case.get("places").unwrap_or(&json!({}))),
            case.get("model").and_then(Value::as_str),
        ) {
            Ok(o) => {
                let offered: Obj = services::service_places(service).into_iter().map(|(k, v)| (k, json!(v))).collect();
                json!({"result": o, "offered": offered})
            }
            Err(e) => json!({"result": {"error": e}, "offered": null}),
        };
        for k in env.keys() {
            set_env(k, None);
        }
        check(
            &mut problems,
            &format!("service_settings/{service}"),
            &json!({"result": case["result"], "offered": case["offered"]}),
            &got,
        );
        rm(&home);
    }
    for case in fx["service_of"].as_array().expect("service_of") {
        let got =
            services::service_of(case["provider"].as_str().unwrap_or(""), case["api_base"].as_str().unwrap_or(""));
        check(&mut problems, &format!("service_of/{}", case["api_base"]), &case["result"], &json!(got));
    }
    for (name, steps) in fx["set_default_provider"].as_object().expect("defaults") {
        let seq = default_case(name);
        let (home, _) = scratch(Some(&seq["settings"]), None);
        let mut names = Names(Vec::new());
        for (i, (step, want)) in
            seq["steps"].as_array().expect("steps").iter().zip(steps.as_array().expect("steps")).enumerate()
        {
            let dropped = services::set_default_provider(step[0].as_str().unwrap_or(""), &obj(&step[1])).expect("set");
            let settings: Value =
                serde_json::from_slice(&std::fs::read(home.join("config.json")).expect("config")).expect("json");
            let got = json!({"dropped": dropped, "settings": names.norm(&settings, &[(shown(&home), "<HOME>")])});
            check(&mut problems, &format!("set_default_provider/{name}/{i}"), want, &got);
        }
        rm(&home);
    }
    for case in fx["model_efforts"].as_array().expect("efforts") {
        let (home, _) = scratch(Some(&json!({})), None);
        let got = models::model_efforts(&obj(&case["config"]), case["model"].as_str());
        check(&mut problems, &format!("model_efforts/{}", case["model"]), &case["result"], &json!(got));
        rm(&home);
    }
    for case in fx["fit_effort"].as_array().expect("fit") {
        let efforts: Vec<String> =
            case["efforts"].as_array().expect("list").iter().filter_map(|v| v.as_str().map(str::to_string)).collect();
        let got = models::fit_effort(&case["effort"], &efforts);
        check(&mut problems, &format!("fit_effort/{}", case["effort"]), &case["result"], &got);
    }
    let sync = &fx["sync_catalog"];
    let (home, _) = scratch(
        Some(&json!({})),
        Some(&json!({"models": {"keep-me": {"context_window": 5}}, "efforts": {"old": {"m": "low"}}})),
    );
    let catalog = sync["catalog"].clone();
    let n = models::sync_catalog(Some("https://catalog.example/api.json"), &|_| Ok(catalog.clone())).expect("sync");
    check(&mut problems, "sync_catalog/updated", &sync["updated"], &json!(n));
    let m: Value = serde_json::from_slice(&std::fs::read(home.join("models.json")).expect("models")).expect("json");
    check(&mut problems, "sync_catalog/models_json", &sync["models_json"], &Names(Vec::new()).norm(&m, &[]));
    let after = &fx["after_sync"];
    for (model, want) in after["context_window"].as_object().expect("windows") {
        check(
            &mut problems,
            &format!("after_sync/context_window/{model}"),
            want,
            &json!(models::context_window(model)),
        );
    }
    let efforts = [
        models::model_efforts(&obj(&json!({"api_base": "https://api.openai.com/v1"})), Some("gpt-test-1")),
        models::model_efforts(&obj(&json!({"api_base": "https://api.anthropic.com"})), Some("claude-test-9")),
        models::model_efforts(&obj(&json!({"api_base": "https://api.openai.com/v1"})), Some("plain-1")),
    ];
    check(&mut problems, "after_sync/efforts", &after["efforts"], &json!(efforts));
    rm(&home);
    assert!(problems.is_empty(), "{} answers differ from upstream:\n{}", problems.len(), problems.join("\n"));
}

const GW: &str = r#"{"api_base": "http://127.0.0.1:4000/v1", "api_key_env": "GW_KEY", "accounts": {"gw-": "team-a"}}"#;

fn gw() -> Value {
    serde_json::from_str(GW).expect("gw")
}

/// The inputs of record_config.py's CONFIG_CASES.
fn config_case(name: &str) -> Value {
    let mut gw_a = gw();
    gw_a["anthropic_api_base"] = json!("http://127.0.0.1:4001");
    match name {
        "empty" => json!({}),
        "interactive" => json!({"interactive": true}),
        "anthropic_default" => json!({"settings": {"provider": "anthropic"}}),
        "chat_settings" => {
            json!({"settings": {"provider": "openai-chat", "api_base": "http://127.0.0.1:8080/v1", "model": "qwen3",
                                               "context_window": 32768, "bash_timeout_s": 90}})
        }
        "chat_settings_override_responses" => json!({"settings": {"provider": "openai-chat", "api_base": "http://x/v1",
            "model": "qwen3", "bash_timeout_s": 90}, "overrides": {"provider": "openai-responses"}}),
        "gateway_claude" => json!({"settings": {"gateway": gw(), "model": "claude-opus-5-5"}}),
        "gateway_gpt" => json!({"settings": {"gateway": gw()}, "overrides": {"model": "gw-gpt-6-astra"}}),
        "gateway_gemini" => json!({"settings": {"gateway": gw()}, "overrides": {"model": "gemini-4-neon"}}),
        "gateway_with_anthropic_base" => json!({"settings": {"gateway": gw_a, "model": "claude-sonnet-5-5"}}),
        "gateway_provider_override" => json!({"settings": {"gateway": gw()}, "overrides": {"provider": "openai-chat",
                                                                                          "api_base": "http://y/v1"}}),
        "model_options" => json!({"settings": {"model": "gpt-6-astra", "reasoning_effort": "high",
            "model_options": {"gpt-6-astra": {"reasoning_effort": "low", "max_output_tokens": 9000}}}}),
        "model_options_other" => json!({"settings": {"model_options": {"gpt-6-astra": {"reasoning_effort": "low"}}},
                                        "overrides": {"model": "gpt-6-luna"}}),
        "effort_fit" => {
            json!({"settings": {"provider": "anthropic", "model": "claude-haiku-4-5", "reasoning_effort": "xhigh"}})
        }
        "effort_override" => json!({"overrides": {"reasoning_effort": "none", "model": "gpt-6-astra"}}),
        "models_cache_window" => {
            json!({"settings": {"provider": "openai-chat", "api_base": "http://z/v1", "model": "custom-1"},
                                        "models": {"models": {"custom-1": {"context_window": 77777}}}})
        }
        "unknown_model" => json!({"overrides": {"model": "my-own-model"}}),
        "active_connection" => json!({"settings": {"active_connection": "abc", "connections": {"abc": {"name": "x",
                                      "config": {"provider": "openai-responses"}}}}}),
        other => panic!("record_config.py has a case this test does not know: {other}"),
    }
}

fn default_case(name: &str) -> Value {
    match name {
        "fresh_anthropic" => json!({"settings": {}, "steps": [["anthropic", {}]]}),
        "chat_then_back" => json!({"settings": {"model": "gpt-6-astra", "bash_timeout_s": 30},
            "steps": [["openai-chat", {"api_base": "https://openrouter.ai/api/v1", "api_key_env": "OPENROUTER_API_KEY",
                                       "model": "anthropic/claude-opus-5.5"}], ["openai-responses", {}]]}),
        "same_twice" => json!({"settings": {"provider": "anthropic"}, "steps": [["anthropic", {}], ["anthropic", {}]]}),
        other => panic!("record_config.py has a sequence this test does not know: {other}"),
    }
}
