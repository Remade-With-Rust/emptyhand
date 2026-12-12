//! The words an interface says about a session: which service it talks to, how it signs, what it has cost, which
//! models a picker offers. The non-drawing part of Freehand's `ui.py` (v0.1.5), shared by the terminal interface and
//! the web server.

use std::collections::HashMap;
use std::sync::Mutex;

use emptyhand_api::{Obj, Value, json, py};
use sha2::Digest;

/// Offered for a model whose levels are not known.
pub const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// The share of the context window the last request used, or None before the first one.
pub fn context_share(cfg: &Obj, meta: &Obj) -> Option<f64> {
    let window = cfg.get("context_window").and_then(py::float_of).filter(|w| *w > 0.0)?;
    let used = meta.get("last_context_tokens").and_then(py::float_of).unwrap_or(0.0);
    (used > 0.0).then(|| (used / window).min(1.0))
}

/// What the session has cost, "" while nothing is known.
pub fn cost_text(meta: &Obj, long: bool) -> String {
    if meta.get("cost_known") == Some(&json!(false)) || meta.get("input_tokens").and_then(py::int_of).unwrap_or(0) == 0
    {
        return String::new();
    }
    let cost = meta.get("cost_usd").and_then(py::float_of).unwrap_or(0.0);
    if meta.get("auth").and_then(Value::as_str) == Some("chatgpt") {
        return format!("≈${cost:.2}{}", if long { " at API prices" } else { "" });
    }
    format!("${cost:.2}")
}

/// The host of an API base, as `urlparse(...).netloc` gives it ("the server" when there is none).
pub fn host_of(api_base: Option<&Value>) -> String {
    let base = api_base.map(|b| py::str_of(Some(b))).unwrap_or_default();
    let Some((_, rest)) = base.split_once("://") else { return "the server".into() };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() { "the server".into() } else { host.to_string() }
}

/// The key a session signs with, as /status names credentials: "NAME in the environment" or "NAME saved".
pub fn key_text(env: &str) -> String {
    if env.is_empty() {
        return String::new();
    }
    if std::env::var_os(env).is_some_and(|v| !v.is_empty()) {
        return format!("{env} in the environment");
    }
    if emptyhand_store::keys::get(&emptyhand_core::home::home(), env).is_some() {
        format!("{env} saved")
    } else {
        String::new()
    }
}

/// How this session signs its requests, in the words /status uses for the credentials.
pub fn plan_text(cfg: &Obj) -> String {
    let provider = provider_of(cfg);
    let env = py::str_or_empty(cfg.get("api_key_env"));
    let base = py::str_or_empty(cfg.get("api_base")).trim_end_matches('/').to_string();
    let own = own_base(&provider);
    let via = if !base.is_empty() && !own.is_empty() && base != own {
        format!(" via {}", host_of(cfg.get("api_base")))
    } else {
        String::new()
    };
    let key = key_text(&env);
    match provider.as_str() {
        "anthropic" => {
            if key.is_empty() {
                "Anthropic API · no key: emptyhand login anthropic".into()
            } else {
                format!("Anthropic API{via} · {key}")
            }
        }
        "openai-chat" => format!(
            "{} · {}",
            if base.is_empty() { "set api_base".into() } else { base },
            if key.is_empty() { "no API key".into() } else { key }
        ),
        "mylodon" => "in process".into(),
        _ if !key.is_empty() => format!("Using {key}{via}"),
        _ => "Not signed in: /login, or set OPENAI_API_KEY".into(),
    }
}

pub fn provider_of(cfg: &Obj) -> String {
    cfg.get("provider")
        .filter(|p| py::truthy(Some(p)))
        .map_or_else(|| emptyhand_api::RESPONSES.to_string(), |p| py::str_of(Some(p)))
}

fn own_base(provider: &str) -> String {
    emptyhand_providers::get(Some(provider))
        .ok()
        .map(|p| p.api_base().trim_end_matches('/').to_string())
        .unwrap_or_default()
}

/// The service a session's requests go to, in a few words for the sidebar: whose plan or key is being used.
pub fn service_text(cfg: &Obj) -> String {
    let provider = provider_of(cfg);
    let base = py::str_or_empty(cfg.get("api_base")).trim_end_matches('/').to_string();
    let own = own_base(&provider);
    if provider == "mylodon" {
        return "Mylodon, in process".into();
    }
    if !base.is_empty() && !own.is_empty() && base != own {
        // a server of the person's own is one service whichever API it is spoken to in
        return host_of(cfg.get("api_base"));
    }
    match provider.as_str() {
        "anthropic" => "Anthropic API".into(),
        "openai-chat" => {
            for s in emptyhand_session::services::SERVICES {
                if s.provider == provider && s.api_base.unwrap_or("").trim_end_matches('/') == base {
                    return format!("{} API", s.label);
                }
            }
            if base.is_empty() { "No service set".into() } else { host_of(cfg.get("api_base")) }
        }
        _ => "OpenAI API".into(),
    }
}

/// What identifies a model list: the provider, its address, the key's name and how it signs.
pub fn models_key(cfg: &Obj) -> Vec<String> {
    if let Some(gw) = cfg.get("gateway").and_then(Value::as_object) {
        return vec![
            "gateway".into(),
            py::str_or_empty(gw.get("api_base")),
            py::str_or_empty(gw.get("api_key_env")),
            py::dumps(&sorted(&Value::Object(gw.clone())), true),
        ];
    }
    vec![
        provider_of(cfg),
        py::str_or_empty(cfg.get("api_base")),
        py::str_or_empty(cfg.get("api_key_env")),
        cfg.get("auth").filter(|a| py::truthy(Some(a))).map_or_else(|| "auto".into(), |a| py::str_of(Some(a))),
    ]
}

/// An opaque picker identity: connection edits invalidate lists without exposing connection details.
pub fn models_scope(cfg: &Obj) -> String {
    let connection = cfg
        .get("connection_id")
        .filter(|c| py::truthy(Some(c)))
        .map_or_else(|| "current".into(), |c| py::str_of(Some(c)));
    let identity = json!([connection, models_key(cfg)]);
    let text = py::dumps(&identity, true);
    sha2::Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// How a level is called: "none" is thinking off, and a model that only turns thinking on or off has on/off.
pub fn effort_label(effort: &str, offered: &[String]) -> String {
    if effort == "none" {
        return "off".into();
    }
    if offered == ["none", "high"] && effort == "high" { "on".into() } else { effort.to_string() }
}

pub fn efforts_text(offered: &[String]) -> String {
    let names: Vec<String> = offered.iter().map(|e| effort_label(e, offered)).collect();
    match names.len() {
        0 => String::new(),
        1 => names[0].clone(),
        n => format!("{} or {}", names[..n - 1].join(", "), names[n - 1]),
    }
}

/// The text of a message the person sent (any provider's format); "" for other items.
pub fn user_item_text(item: &Value) -> String {
    if item.get("role").and_then(Value::as_str) != Some("user") {
        return String::new();
    }
    match item.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|b| b.is_object())
            .map(|b| py::str_or_empty(b.get("text")))
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

type Seen = HashMap<Vec<String>, (f64, Vec<String>)>;

fn seen() -> &'static Mutex<Seen> {
    static SEEN: std::sync::OnceLock<Mutex<Seen>> = std::sync::OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The models a session with this config can switch to, fetched now (and kept for `models_now`).
pub fn list_models(cfg: &Obj) -> Result<Vec<String>, String> {
    let provider = provider_of(cfg);
    let got: Vec<String> = if let Some(gw) = cfg.get("gateway").and_then(Value::as_object) {
        let key = emptyhand_providers::api_key(gw.get("api_key_env").and_then(Value::as_str));
        probe(&py::str_or_empty(gw.get("api_base")), key.as_deref())?
    } else if provider == "mylodon" {
        Vec::new()
    } else {
        let key = if cfg.get("auth").and_then(Value::as_str) == Some("none") {
            None
        } else {
            emptyhand_providers::api_key(cfg.get("api_key_env").and_then(Value::as_str))
        };
        let base = {
            let b = py::str_or_empty(cfg.get("api_base"));
            if b.is_empty() { own_base(&provider) } else { b }
        };
        if provider == "anthropic" && key.is_none() {
            return Err(format!(
                "No Anthropic API key: `emptyhand login anthropic` saves one (or set ${}).",
                py::str_or_empty(cfg.get("api_key_env"))
            ));
        }
        let can_list = key.is_some()
            || provider == "openai-chat"
            || cfg.get("auth").and_then(Value::as_str) == Some("none")
            || base.trim_end_matches('/') != own_base(&provider);
        if can_list { probe(&base, key.as_deref())? } else { Vec::new() }
    };
    seen()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(models_key(cfg), (emptyhand_core::agent::now(), got.clone()));
    Ok(got)
}

fn probe(base: &str, key: Option<&str>) -> Result<Vec<String>, String> {
    emptyhand_providers::compat::probe(base, key, std::time::Duration::from_secs(10))
        .map(|s| s.models.into_iter().map(|m| m.id).collect())
        .ok_or_else(|| format!("{} did not list its models.", host_of(Some(&json!(base)))))
}

/// A value with every object's keys in order, as `json.dumps(..., sort_keys=True)` writes it.
fn sorted(v: &Value) -> Value {
    match v {
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            Value::Object(keys.into_iter().map(|k| (k.clone(), sorted(&o[k]))).collect())
        }
        Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// The list at once when it was fetched before, else fetched now.
pub fn models_now(cfg: &Obj) -> Result<Vec<String>, String> {
    let hit = seen().lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&models_key(cfg)).cloned();
    match hit {
        Some((_, models)) => Ok(models),
        None => list_models(cfg),
    }
}

/// A model list for the browser, with the reasoning efforts each listed model takes at this service.
pub fn models_reply(cfg: &Obj) -> Result<Value, String> {
    let models = models_now(cfg)?;
    let mut efforts = Obj::new();
    for name in &models {
        efforts.insert(name.clone(), json!(emptyhand_session::models::model_efforts(cfg, Some(name))));
    }
    Ok(json!({"models": models, "current": cfg.get("model"), "models_scope": models_scope(cfg), "efforts": efforts}))
}
