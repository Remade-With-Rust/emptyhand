//! What is known about models offline: context windows, output limits, input kinds and the reasoning efforts each
//! service takes, from upstream's bundled table (`model-metadata.json`, Freehand v0.1.5) and the person's
//! `$EMPTYHAND_HOME/models.json` (written by `emptyhand models --sync` from a catalog). A port of Freehand's
//! `modelmetadata.py` and the model parts of `session.py`.

use std::sync::OnceLock;

use emptyhand_api::{Obj, Value, json, py};
use emptyhand_core::home::home;
use emptyhand_core::{pricing, text, write_json};

pub const LIMITS: &[&str] = &["context_window", "max_output_tokens"];
/// The reasoning effort levels, in order; "none" turns thinking off where a model allows that.
pub const LEVELS: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];
/// What a model without published levels is offered.
pub const DEFAULT_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
pub const DEFAULT_CATALOG_URL: &str = "https://models.dev/api.json";
pub const MODELS_TTL_S: f64 = 24.0 * 3600.0;
/// A service decides which levels a model takes: by the host of its API address, or the catalog's provider name.
const HOST_PROVIDERS: &[(&str, &str)] = &[
    ("api.openai.com", "openai"),
    ("chatgpt.com", "openai"),
    ("api.anthropic.com", "anthropic"),
    ("generativelanguage.googleapis.com", "google"),
    ("api.x.ai", "xai"),
    ("api.groq.com", "groq"),
    ("api.mistral.ai", "mistral"),
    ("amazonaws.com", "amazon-bedrock"),
    ("openai.azure.com", "azure"),
    ("services.ai.azure.com", "azure-cognitive-services"),
    ("services.ai.azure.com", "azure"),
    ("aiplatform.googleapis.com", "google-vertex"),
    ("aiplatform.googleapis.com", "google-vertex-anthropic"),
];

fn obj(v: &Value) -> Option<&Obj> {
    v.as_object()
}

/// Python `type(v) is int`: an integer, not a bool or a float.
fn int(v: Option<&Value>) -> Option<i64> {
    v.and_then(|x| if x.is_i64() || x.is_u64() { x.as_i64() } else { None })
}

/// Only public, well-formed capability fields.
pub fn clean(value: Option<&Value>) -> Obj {
    let mut out = Obj::new();
    let Some(v) = value.and_then(obj) else { return out };
    for k in LIMITS {
        if let Some(n) = int(v.get(*k)).filter(|n| *n > 0 && *n <= 100_000_000) {
            out.insert((*k).into(), json!(n));
        }
    }
    if let Some(Value::Array(m)) = v.get("input_modalities")
        && !m.is_empty()
        && m.iter().all(|x| x.as_str().is_some_and(|s| !s.is_empty()))
    {
        let mut s: Vec<String> = m.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
        s.sort();
        s.dedup();
        out.insert("input_modalities".into(), json!(s));
    }
    if let Some(Value::Bool(b)) = v.get("reasoning") {
        out.insert("reasoning".into(), json!(b));
    }
    out
}

fn capabilities(info: &Obj) -> Obj {
    let limits = info.get("limit").and_then(obj).cloned().unwrap_or_default();
    let modalities = info.get("modalities").and_then(obj).cloned().unwrap_or_default();
    clean(Some(&json!({"context_window": limits.get("context"), "max_output_tokens": limits.get("output"),
                       "input_modalities": modalities.get("input"), "reasoning": info.get("reasoning")})))
}

/// Exact IDs, plus bare aliases where they cannot shadow an exact ID; the smallest limit any host reports.
pub fn build(catalog: &Obj) -> std::collections::BTreeMap<String, Obj> {
    let mut groups: Vec<(String, Vec<Obj>)> = Vec::new();
    let push =
        |groups: &mut Vec<(String, Vec<Obj>)>, name: &str, e: Obj| match groups.iter_mut().find(|(n, _)| n == name) {
            Some((_, v)) => v.push(e),
            None => groups.push((name.to_string(), vec![e])),
        };
    for provider in catalog.values() {
        let Some(models) = provider.get("models").and_then(obj) else { continue };
        for (name, info) in models {
            if let (false, Some(info)) = (name.is_empty(), info.as_object()) {
                let e = capabilities(info);
                if !e.is_empty() {
                    push(&mut groups, name, e);
                }
            }
        }
    }
    let mut aliases: Vec<(String, Vec<Obj>)> = Vec::new();
    for (name, entries) in &groups {
        let bare = name.rsplit('/').next().unwrap_or("");
        if !bare.is_empty() && !groups.iter().any(|(n, _)| n == bare) {
            for e in entries {
                push(&mut aliases, bare, e.clone());
            }
        }
    }
    let mut result = std::collections::BTreeMap::new();
    for (name, entries) in groups.into_iter().chain(aliases) {
        let mut merged = Obj::new();
        for k in LIMITS {
            if let Some(m) = entries.iter().filter_map(|e| e.get(*k).and_then(Value::as_i64)).min() {
                merged.insert((*k).into(), json!(m));
            }
        }
        let inputs: Vec<Vec<String>> = entries
            .iter()
            .filter_map(|e| e.get("input_modalities").and_then(Value::as_array))
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .collect();
        if let Some(first) = inputs.first() {
            let mut common: Vec<String> =
                first.iter().filter(|m| inputs.iter().all(|i| i.contains(m))).cloned().collect();
            common.sort();
            common.dedup();
            merged.insert("input_modalities".into(), json!(common));
        }
        let reasoning: Vec<bool> = entries.iter().filter_map(|e| e.get("reasoning").and_then(Value::as_bool)).collect();
        if !reasoning.is_empty() {
            merged.insert("reasoning".into(), json!(reasoning.iter().all(|b| *b)));
        }
        result.insert(name, clean(Some(&Value::Object(merged))));
    }
    result
}

/// A model's levels as one string ("low high max"); "" when its reasoning cannot be set, None when unknown.
pub fn effort_levels(options: Option<&Value>) -> Option<String> {
    let Some(Value::Array(options)) = options else { return None };
    if options.is_empty() {
        return Some(String::new());
    }
    let mut levels: Vec<String> = Vec::new();
    let (mut toggle, mut known) = (false, false);
    for o in options {
        match o.get("type").and_then(Value::as_str) {
            Some("effort") if o.get("values").is_some_and(Value::is_array) => {
                known = true;
                for v in o["values"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    if LEVELS.contains(&v) && !levels.iter().any(|l| l == v) {
                        levels.push(v.into());
                    }
                }
            }
            Some("toggle") => {
                known = true;
                toggle = true;
            }
            _ => {}
        }
    }
    if !known {
        return None;
    }
    if toggle {
        if !levels.iter().any(|l| l == "none") {
            levels.push("none".into());
        }
        if levels.len() == 1 {
            levels.push("high".into());
        }
    }
    Some(LEVELS.iter().filter(|l| levels.iter().any(|x| x == *l)).copied().collect::<Vec<_>>().join(" "))
}

pub type Efforts = std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>;

pub fn clean_efforts(value: Option<&Value>) -> Efforts {
    let mut out = Efforts::new();
    let Some(v) = value.and_then(obj) else { return out };
    for (service, models) in v {
        let Some(models) = models.as_object() else { continue };
        let kept = models
            .iter()
            .filter_map(|(name, levels)| {
                let l = levels.as_str()?;
                l.split_whitespace().all(|x| LEVELS.contains(&x)).then(|| (name.clone(), l.to_string()))
            })
            .collect();
        out.insert(service.clone(), kept);
    }
    out
}

fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, r)| r)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        authority
            .rsplit_once(':')
            .map_or(authority, |(h, p)| if p.chars().all(|c| c.is_ascii_digit()) { h } else { authority })
    };
    (!host.is_empty()).then(|| host.to_lowercase())
}

/// {service: {model: levels}}, the service being an API host or, without an address, the provider's name.
pub fn build_efforts(catalog: &Obj) -> Efforts {
    let mut result = Efforts::new();
    let mut names: Vec<&String> = catalog.keys().collect();
    names.sort();
    for name in names {
        let provider = &catalog[name];
        let Some(models) = provider.get("models").and_then(obj) else { continue };
        let host = provider.get("api").and_then(Value::as_str).and_then(host_of);
        let service = result.entry(host.unwrap_or_else(|| name.clone())).or_default();
        for (model, info) in models {
            let levels = info.as_object().and_then(|i| effort_levels(i.get("reasoning_options")));
            if let Some(levels) = levels {
                let levels = match service.get(model) {
                    Some(prev) => prev
                        .split_whitespace()
                        .filter(|v| levels.split_whitespace().any(|x| x == *v))
                        .collect::<Vec<_>>()
                        .join(" "),
                    None => levels,
                };
                service.insert(model.clone(), levels);
            }
        }
    }
    result.retain(|_, m| !m.is_empty());
    result
}

/// The levels the service at `api_base` publishes for `model`: [] when they cannot be set, None when unknown.
pub fn efforts(tables: &[&Efforts], api_base: Option<&Value>, model: &str) -> Option<Vec<String>> {
    let host = host_of(&py::str_or_empty(api_base)).unwrap_or_default();
    if host.is_empty() || model.is_empty() {
        return None;
    }
    let mut services: Vec<String> = HOST_PROVIDERS
        .iter()
        .filter(|(suffix, _)| host == *suffix || host.ends_with(&format!(".{suffix}")))
        .map(|(_, n)| (*n).to_string())
        .collect();
    services.push(host.clone());
    let plain = model.split('@').next().unwrap_or("");
    let mut names: Vec<String> = Vec::new();
    for n in [
        model.to_string(),
        plain.to_string(),
        plain.rsplit('/').next().unwrap_or("").to_string(),
        format!("{plain}@default"),
    ] {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    for table in tables {
        for service in &services {
            if let Some(found) = table.get(service) {
                for n in &names {
                    if let Some(l) = found.get(n) {
                        return Some(l.split_whitespace().map(str::to_string).collect());
                    }
                }
            }
        }
    }
    None
}

const BUNDLED: &str = include_str!("model-metadata.json");

fn bundled_raw() -> &'static Obj {
    static RAW: OnceLock<Obj> = OnceLock::new();
    RAW.get_or_init(|| {
        serde_json::from_str::<Value>(BUNDLED).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default()
    })
}

pub fn bundled_efforts() -> &'static Efforts {
    static E: OnceLock<Efforts> = OnceLock::new();
    E.get_or_init(|| clean_efforts(bundled_raw().get("efforts")))
}

pub fn lookup(model: &str) -> Obj {
    clean(bundled_raw().get("models").and_then(|m| m.get(model)))
}

// ---- the person's models.json ------------------------------------------------------------------------------------ //

pub fn models_path() -> std::path::PathBuf {
    home().join("models.json")
}

pub fn models_cache() -> Obj {
    std::fs::read(models_path())
        .ok()
        .and_then(|r| serde_json::from_slice::<Value>(&r).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

pub fn models_stale() -> bool {
    emptyhand_core::agent::now() - models_cache().get("fetched").and_then(py::float_of).unwrap_or(0.0) > MODELS_TTL_S
}

/// Context windows upstream knows (session.py CONTEXT_WINDOWS); models.json is preferred.
const CONTEXT_WINDOWS: &[(&str, i64)] = &[
    ("gpt-6.2-astra", 1050000),
    ("gpt-6.2-sol", 1050000),
    ("gpt-6.1-terra", 1050000),
    ("gpt-6.1-sol", 500000),
    ("gpt-6-astra", 272000),
    ("gpt-6-sol", 272000),
    ("gpt-6-luna", 272000),
    ("gpt-5.6-sol", 272000),
    ("gpt-5.6-terra", 272000),
    ("gpt-5.6-luna", 272000),
    ("claude-fable-5-2", 1000000),
    ("claude-fable-5-1", 1000000),
    ("claude-fable-5", 1000000),
    ("claude-opus-5-5", 1000000),
    ("claude-opus-5", 1000000),
    ("claude-opus-4-8", 1000000),
    ("claude-opus-4-7", 1000000),
    ("claude-opus-4-6", 1000000),
    ("claude-sonnet-4-6", 1000000),
    ("claude-sonnet-5-5", 1000000),
    ("claude-sonnet-5", 1000000),
    ("claude-haiku-5-5", 1000000),
    ("claude-haiku-4-5", 200000),
    ("claude-sonnet-4-5", 200000),
    ("claude-opus-4-5", 200000),
    ("gemini-4-neon", 1048576),
    ("gemini-4-hydrogen", 1048576),
    ("gemini-4-carbon", 1048576),
    ("gemini-4-argon", 1048576),
    ("gemini-3.8-flash", 1048576),
    ("gemini-3.1-pro-preview", 1048576),
    ("gemini-2.5-pro", 1048576),
    ("gemini-2.5-flash", 1048576),
    ("deepseek-v4-pro", 1048576),
    ("deepseek-v4.1-flash", 1048576),
    ("deepseek-v4-flash", 1048576),
    ("deepseek-chat", 128000),
    ("deepseek-reasoner", 128000),
    ("kimi-k3.1-pro", 1048576),
    ("kimi-k3", 1048576),
    ("kimi-k2.7-code", 262144),
    ("kimi-k2.6", 262144),
    ("qwen4-max", 1000000),
    ("qwen3.8-max", 1000000),
    ("qwen3.8-flash", 1000000),
    ("glm-5.3", 1048576),
    ("glm-5.3-flash", 1048576),
    ("glm-5", 200000),
    ("glm-4.7", 200000),
    ("MiniMax-M3", 1000000),
    ("MiniMax-M3.1-Flash", 1048576),
    ("minimax-m3", 1000000),
    ("minimax-m3.1-flash", 1048576),
    ("mistral-large-4", 1048576),
    ("mistral-large-4-0", 1048576),
    ("devstral-2512", 262144),
    ("gpt-oss-120b", 131072),
    ("grok-4.7", 500000),
    ("grok-4.6", 500000),
    ("grok-4.5", 500000),
    ("grok-4", 256000),
];

fn table_window(model: &str) -> Option<i64> {
    CONTEXT_WINDOWS.iter().find(|(m, _)| *m == model).map(|(_, w)| *w)
}

/// A model's context window: models.json, upstream's table, then the bundled metadata.
pub fn context_window(model: &str) -> Option<i64> {
    let cache = models_cache();
    let known = cache.get("models").and_then(obj).cloned().unwrap_or_default();
    context_window_in(model, &known)
}

pub fn context_window_in(model: &str, known: &Obj) -> Option<i64> {
    let bm = pricing::base_model(Some(&json!(model)));
    clean(known.get(model))
        .get("context_window")
        .and_then(Value::as_i64)
        .or_else(|| table_window(model))
        .or_else(|| table_window(&bm))
        .or_else(|| table_window(&bm.to_lowercase()))
        .or_else(|| lookup(model).get("context_window").and_then(Value::as_i64))
        .or_else(|| lookup(&bm).get("context_window").and_then(Value::as_i64))
}

pub fn model_metadata(model: &str) -> Obj {
    let cache = models_cache();
    let known = cache.get("models").and_then(obj).cloned().unwrap_or_default();
    let mut m = lookup(model);
    if m.is_empty() {
        m = lookup(&pricing::base_model(Some(&json!(model))));
    }
    m.extend(clean(known.get(model)));
    if let Some(w) = context_window_in(model, &known) {
        m.insert("context_window".into(), json!(w));
    }
    clean(Some(&Value::Object(m)))
}

/// The reasoning efforts to offer for `model` at the config's service: what it publishes, [] when effort cannot be
/// set, and every level but "none" when nothing is known (a gateway, say).
pub fn model_efforts(config: &Obj, model: Option<&str>) -> Vec<String> {
    let name = model.map_or_else(|| py::str_or_empty(config.get("model")), str::to_string);
    let cached = clean_efforts(models_cache().get("efforts"));
    efforts(&[&cached, bundled_efforts()], config.get("api_base"), &name)
        .unwrap_or_else(|| DEFAULT_EFFORTS.iter().map(|s| (*s).to_string()).collect())
}

/// The offered level nearest to `effort`, a higher one on a tie; thinking is never turned off in its place.
pub fn fit_effort(effort: &Value, efforts: &[String]) -> Value {
    let e = effort.as_str().unwrap_or("");
    if efforts.is_empty() || efforts.iter().any(|x| x == e) {
        return effort.clone();
    }
    let default = py::str_or_empty(text::default_config().get("reasoning_effort"));
    let at =
        LEVELS.iter().position(|l| *l == e).or_else(|| LEVELS.iter().position(|l| *l == default)).unwrap_or(3) as i64;
    let choices: Vec<&String> = {
        let c: Vec<&String> = efforts.iter().filter(|x| *x != "none").collect();
        if c.is_empty() { efforts.iter().collect() } else { c }
    };
    let idx = |x: &String| LEVELS.iter().position(|l| *l == x).map_or(-1, |i| i as i64);
    let best = choices.iter().min_by_key(|x| ((idx(x) - at).abs(), -idx(x))).copied();
    best.map_or_else(|| effort.clone(), |b| json!(b))
}

/// Sync context windows, output limits, capabilities and per-token prices from a JSON catalog (default models.dev)
/// into models.json. Returns how many model entries were updated; 0 when sync is off (an empty `model_catalog_url`).
pub fn sync_catalog(url: Option<&str>, fetch: &dyn Fn(&str) -> Result<Value, String>) -> Result<usize, String> {
    let settings = crate::load_settings();
    let target = match url {
        Some(u) => u.to_string(),
        None => match settings.get("model_catalog_url") {
            Some(v) => py::str_or_empty(Some(v)),
            None => DEFAULT_CATALOG_URL.to_string(),
        },
    };
    if target.is_empty() {
        return Ok(0);
    }
    let Value::Object(raw) = fetch(&target)? else { return Ok(0) };
    let mut updates: Obj = build(&raw).into_iter().map(|(k, v)| (k, Value::Object(v))).collect();
    let efforts_built = build_efforts(&raw);
    for prov in raw.values() {
        let Some(models) = prov.get("models").and_then(obj) else { continue };
        for (slug, info) in models {
            let Some(info) = info.as_object() else { continue };
            let mut entry = Obj::new();
            if py::truthy(info.get("name")) {
                entry.insert("display_name".into(), json!(py::str_of(info.get("name"))));
            }
            if let Some(cost) = info.get("cost").and_then(obj) {
                let num = |k: &str| cost.get(k).filter(|v| v.is_number()).and_then(Value::as_f64);
                if let (Some(i), Some(o)) = (num("input"), num("output")) {
                    let inp = i / 1e6;
                    let out = o / 1e6;
                    let cr = num("cache_read").unwrap_or(0.0) / 1e6;
                    let cw = num("cache_write").map_or(inp, |w| w / 1e6);
                    entry.insert(
                        "pricing".into(),
                        json!({"input": inp, "cached_input": cr, "cache_write": cw, "output": out}),
                    );
                }
            }
            if !entry.is_empty() {
                let bare = slug.rsplit('/').next().unwrap_or(slug).to_string();
                let mut keys = vec![slug.clone()];
                if bare != *slug {
                    keys.push(bare);
                }
                for k in keys {
                    if let Value::Object(o) = updates.entry(k).or_insert_with(|| json!({})) {
                        o.extend(entry.clone());
                    }
                }
            }
        }
    }
    if updates.is_empty() {
        return Ok(0);
    }
    let _lock = crate::services::settings_lock();
    let cache = models_cache();
    let mut known = cache.get("models").and_then(obj).cloned().unwrap_or_default();
    for (slug, entry) in &updates {
        let mut prev = known.get(slug).and_then(obj).cloned().unwrap_or_default();
        prev.extend(entry.as_object().cloned().unwrap_or_default());
        known.insert(slug.clone(), Value::Object(prev));
    }
    let now = emptyhand_core::agent::now();
    let efforts_out = if efforts_built.is_empty() {
        cache.get("efforts").cloned().unwrap_or(json!({}))
    } else {
        json!(efforts_built)
    };
    write_json(
        &models_path(),
        &json!({"fetched": now, "catalog_synced": now, "models": known, "efforts": efforts_out}),
    )
    .map_err(|e| e.to_string())?;
    Ok(updates.len())
}
