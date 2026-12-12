//! Where a session's model lives: the built-in service presets (`emptyhand login <service>`), the places their
//! addresses leave open, a gateway that serves several APIs under one key, and the named connections the settings
//! keep. A port of the service parts of Freehand's `session.py` and of `connections.py` (v0.1.5).

use emptyhand_api::{ANTHROPIC, CHAT, Obj, RESPONSES, Value, json, py};
use emptyhand_core::write_json;

use crate::{PROVIDER_SETTINGS, read_settings, settings_path};

/// One built-in service: label, provider, and what it sets.
pub struct Service {
    pub name: &'static str,
    pub label: &'static str,
    pub provider: &'static str,
    pub api_key_env: Option<&'static str>,
    pub api_base: Option<&'static str>,
    pub model: Option<&'static str>,
    pub region: Option<&'static str>,
    pub auth: Option<&'static str>,
    pub deployment: bool,
}

const fn svc(
    name: &'static str,
    label: &'static str,
    provider: &'static str,
    api_key_env: Option<&'static str>,
    api_base: Option<&'static str>,
    model: Option<&'static str>,
) -> Service {
    Service { name, label, provider, api_key_env, api_base, model, region: None, auth: None, deployment: false }
}

/// Built-in service presets, in upstream's order.
pub const SERVICES: &[Service] = &[
    svc("openai", "OpenAI", RESPONSES, Some("OPENAI_API_KEY"), None, None),
    svc("anthropic", "Anthropic", ANTHROPIC, Some("ANTHROPIC_API_KEY"), None, None),
    svc(
        "openrouter",
        "OpenRouter",
        CHAT,
        Some("OPENROUTER_API_KEY"),
        Some("https://openrouter.ai/api/v1"),
        Some("anthropic/claude-opus-5.5"),
    ),
    svc(
        "gemini",
        "Google Gemini",
        CHAT,
        Some("GEMINI_API_KEY"),
        Some("https://generativelanguage.googleapis.com/v1beta/openai"),
        Some("gemini-4-neon"),
    ),
    svc(
        "deepseek",
        "DeepSeek",
        CHAT,
        Some("DEEPSEEK_API_KEY"),
        Some("https://api.deepseek.com/v1"),
        Some("deepseek-v4-pro"),
    ),
    svc(
        "kimi",
        "Moonshot Kimi",
        CHAT,
        Some("MOONSHOT_API_KEY"),
        Some("https://api.moonshot.ai/v1"),
        Some("kimi-k3.1-pro"),
    ),
    svc(
        "kimi-cn",
        "Moonshot Kimi (CN)",
        CHAT,
        Some("MOONSHOT_API_KEY"),
        Some("https://api.moonshot.cn/v1"),
        Some("kimi-k3.1-pro"),
    ),
    svc(
        "qwen",
        "Alibaba Qwen",
        CHAT,
        Some("DASHSCOPE_API_KEY"),
        Some("https://dashscope-intl.aliyuncs.com/compatible-mode/v1"),
        Some("qwen3.8-max"),
    ),
    svc(
        "qwen-cn",
        "Alibaba Qwen (CN)",
        CHAT,
        Some("DASHSCOPE_API_KEY"),
        Some("https://dashscope.aliyuncs.com/compatible-mode/v1"),
        Some("qwen3.8-max"),
    ),
    svc("zai", "Z.ai GLM", CHAT, Some("ZAI_API_KEY"), Some("https://api.z.ai/api/paas/v4"), Some("glm-5.3")),
    svc(
        "zhipu",
        "Zhipu GLM (CN)",
        CHAT,
        Some("ZHIPU_API_KEY"),
        Some("https://open.bigmodel.cn/api/paas/v4"),
        Some("glm-5.3"),
    ),
    svc("minimax", "MiniMax", CHAT, Some("MINIMAX_API_KEY"), Some("https://api.minimax.io/v1"), Some("MiniMax-M3")),
    svc(
        "minimax-cn",
        "MiniMax (CN)",
        CHAT,
        Some("MINIMAX_API_KEY"),
        Some("https://api.minimax.cn/v1"),
        Some("MiniMax-M3"),
    ),
    svc("xai", "xAI", CHAT, Some("XAI_API_KEY"), Some("https://api.x.ai/v1"), Some("grok-4.7")),
    svc(
        "groq",
        "Groq",
        CHAT,
        Some("GROQ_API_KEY"),
        Some("https://api.groq.com/openai/v1"),
        Some("openai/gpt-oss-120b"),
    ),
    svc(
        "mistral",
        "Mistral",
        CHAT,
        Some("MISTRAL_API_KEY"),
        Some("https://api.mistral.ai/v1"),
        Some("mistral-large-4"),
    ),
    // A Bedrock API key goes as the key or a bearer token; which models an account may call depends on its region.
    Service {
        region: Some("us-east-1"),
        ..svc(
            "bedrock",
            "Amazon Bedrock",
            ANTHROPIC,
            Some("AWS_BEARER_TOKEN_BEDROCK"),
            Some("https://bedrock-runtime.{region}.amazonaws.com/anthropic"),
            Some("global.anthropic.claude-opus-5-5"),
        )
    },
    Service {
        region: Some("us-east-1"),
        ..svc(
            "bedrock-openai",
            "Bedrock (OpenAI API)",
            CHAT,
            Some("AWS_BEARER_TOKEN_BEDROCK"),
            Some("https://bedrock-runtime.{region}.amazonaws.com/openai/v1"),
            Some("openai.gpt-oss-120b-1:0"),
        )
    },
    // Azure names a model by the person's deployment of it, so the model is asked for.
    Service {
        deployment: true,
        ..svc(
            "azure",
            "Azure OpenAI",
            RESPONSES,
            Some("AZURE_OPENAI_API_KEY"),
            Some("https://{resource}.openai.azure.com/openai/v1"),
            Some(crate::DEFAULT_MODEL),
        )
    },
    Service {
        deployment: true,
        ..svc(
            "azure-claude",
            "Azure Foundry Claude",
            ANTHROPIC,
            Some("ANTHROPIC_FOUNDRY_API_KEY"),
            Some("https://{resource}.services.ai.azure.com/anthropic"),
            Some("claude-opus-5-5"),
        )
    },
    // Vertex AI signs requests with the person's Google Cloud credentials (auth "google"), in their project.
    Service {
        auth: Some("google"),
        ..svc(
            "vertex",
            "Google Vertex AI",
            CHAT,
            None,
            Some("https://aiplatform.googleapis.com/v1/projects/{project}/locations/global/endpoints/openapi"),
            Some("google/gemini-4-neon"),
        )
    },
    Service {
        auth: Some("google"),
        ..svc(
            "vertex-claude",
            "Vertex AI Claude",
            ANTHROPIC,
            None,
            Some("https://aiplatform.googleapis.com/v1/projects/{project}/locations/global"),
            Some("claude-opus-5-5"),
        )
    },
];

pub fn service(name: &str) -> Option<&'static Service> {
    SERVICES.iter().find(|s| s.name == name)
}

/// What a preset's address leaves open, and how one is described. The patterns keep a value from moving the address
/// to another host.
pub const PLACES: &[&str] = &["region", "resource", "project"];

fn place_ok(place: &str, v: &str) -> bool {
    let lower_alnum = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    match place {
        // [a-z]{2}(?:-[a-z]+)+-\d{1,2}
        "region" => {
            let parts: Vec<&str> = v.split('-').collect();
            parts.len() >= 3
                && parts[0].len() == 2
                && parts[0].chars().all(|c| c.is_ascii_lowercase())
                && parts[1..parts.len() - 1].iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_lowercase()))
                && {
                    let d = parts[parts.len() - 1];
                    (1..=2).contains(&d.len()) && d.chars().all(|c| c.is_ascii_digit())
                }
        }
        // [a-z0-9](?:[a-z0-9-]{0,62}[a-z0-9])?
        "resource" => {
            let b: Vec<char> = v.chars().collect();
            !b.is_empty()
                && b.len() <= 64
                && lower_alnum(b[0])
                && lower_alnum(b[b.len() - 1])
                && b.iter().all(|c| lower_alnum(*c) || *c == '-')
        }
        // [a-z][a-z0-9-]{4,28}[a-z0-9]
        "project" => {
            let b: Vec<char> = v.chars().collect();
            (6..=30).contains(&b.len())
                && b[0].is_ascii_lowercase()
                && lower_alnum(b[b.len() - 1])
                && b.iter().all(|c| lower_alnum(*c) || *c == '-')
        }
        _ => false,
    }
}

fn place_what(place: &str) -> &'static str {
    match place {
        "region" => "a region name like us-east-1",
        "resource" => "a resource name like my-resource",
        _ => "a Google Cloud project ID like my-project",
    }
}

fn places_in(base: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = base;
    while let Some(i) = rest.find('{') {
        let after = &rest[i + 1..];
        let Some(j) = after.find('}') else { break };
        let name = &after[..j];
        if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            out.push(name.to_string());
        }
        rest = &after[j + 1..];
    }
    out
}

/// What `service`'s address leaves open, each with the value offered first: a region or project from the setting
/// the vendor's own tools read, else the preset's; nothing for a resource, whose name only the person knows.
pub fn service_places(name: &str) -> Vec<(String, String)> {
    let Some(s) = service(name) else { return Vec::new() };
    places_in(s.api_base.unwrap_or(""))
        .into_iter()
        .map(|place| {
            let names: &[&str] = match place.as_str() {
                "region" => &["AWS_REGION", "AWS_DEFAULT_REGION"],
                "project" => &["GOOGLE_CLOUD_PROJECT", "CLOUDSDK_CORE_PROJECT", "GCLOUD_PROJECT"],
                _ => &[],
            };
            let found = names
                .iter()
                .filter_map(|n| std::env::var(n).ok())
                .map(|v| v.trim().to_string())
                .find(|v| place_ok(&place, v));
            let preset = if place == "region" { s.region.unwrap_or("") } else { "" };
            let value = found.unwrap_or_else(|| preset.to_string());
            (place, value)
        })
        .collect()
}

/// What is wrong with `value` for an address's `place`, in words for the person; None when nothing is.
pub fn place_problem(place: &str, value: &str) -> Option<String> {
    if value.is_empty() {
        return Some(format!("Enter {}.", place_what(place)));
    }
    (!place_ok(place, value)).then(|| format!("{} is not {}.", py_repr(value), place_what(place)))
}

fn py_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::from(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

/// What a key service sets besides its provider: its address (places filled in), the variable its key is under, its
/// model (`model`, an Azure deployment's name, else the preset's) and its auth. Nothing for the two whose provider is
/// the service. Err when a place is missing or malformed.
pub fn service_settings(name: &str, places: &Obj, model: Option<&str>) -> Result<Obj, String> {
    let Some(s) = service(name) else { return Ok(Obj::new()) };
    let Some(template) = s.api_base else { return Ok(Obj::new()) };
    let mut base = template.to_string();
    for (place, offered) in service_places(name) {
        let given = places.get(&place).filter(|v| py::truthy(Some(v))).map(|v| py::str_of(Some(v))).unwrap_or(offered);
        let value = given.trim().to_string();
        if let Some(p) = place_problem(&place, &value) {
            return Err(p);
        }
        base = base.replace(&format!("{{{place}}}"), &value);
    }
    let mut out = Obj::new();
    out.insert("api_base".into(), json!(base));
    if let Some(e) = s.api_key_env {
        out.insert("api_key_env".into(), json!(e));
    }
    if let Some(m) = s.model {
        out.insert("model".into(), json!(m));
    }
    if let Some(a) = s.auth {
        out.insert("auth".into(), json!(a));
    }
    if let Some(m) = model.filter(|m| !m.is_empty()) {
        out.insert("model".into(), json!(m));
    }
    Ok(out)
}

fn provider_base(provider: &str) -> String {
    emptyhand_providers::get(Some(provider)).map(|p| p.api_base().to_string()).unwrap_or_default()
}

fn provider_env(provider: &str) -> String {
    emptyhand_providers::get(Some(provider)).map(|p| p.api_key_env().to_string()).unwrap_or_default()
}

/// The preset an address belongs to, in whichever region it names; None for an address of the person's own.
pub fn service_of(provider: &str, api_base: &str) -> Option<&'static str> {
    let base = api_base.trim_end_matches('/');
    for s in SERVICES {
        if s.provider != provider {
            continue;
        }
        let own = s.api_base.map_or_else(|| provider_base(s.provider), str::to_string);
        let own = own.trim_end_matches('/');
        if matches_template(own, base) {
            return Some(s.name);
        }
    }
    None
}

/// Whether `base` is `template` with each {place} filled by a value its pattern allows.
fn matches_template(template: &str, base: &str) -> bool {
    match template.find('{') {
        None => template == base,
        Some(i) => {
            let Some(j) = template[i..].find('}') else { return template == base };
            let place = &template[i + 1..i + j];
            let (prefix, suffix) = (&template[..i], &template[i + j + 1..]);
            let Some(rest) = base.strip_prefix(prefix) else { return false };
            // try every split of the remainder: the value is the shortest that leaves the rest matching
            (1..=rest.len())
                .filter(|k| rest.is_char_boundary(*k))
                .any(|k| place_ok(place, &rest[..k]) && matches_template(suffix, &rest[k..]))
        }
    }
}

// ---- gateway ---------------------------------------------------------------------------------------------------- //

/// The "gateway" setting: one service that serves GPT through the Responses API and Claude through the Messages API
/// with one key (LiteLLM, say). With it, a model's name picks the API.
pub fn gateway() -> Option<Obj> {
    crate::load_settings().get("gateway").and_then(Value::as_object).filter(|g| py::truthy(g.get("api_base"))).cloned()
}

/// Provider settings for `model` through the gateway: Claude (a name containing "claude-") the Messages API at the
/// base without /v1, or at `anthropic_api_base`; Gemini Chat Completions at the base; the rest the Responses API.
pub fn gateway_route(model: &str, gw: &Obj) -> Obj {
    let base = py::str_of(gw.get("api_base")).trim_end_matches('/').to_string();
    let mut route = Obj::new();
    route.insert("api_key_env".into(), gw.get("api_key_env").cloned().unwrap_or(Value::Null));
    route.insert("auth".into(), json!("api_key"));
    route.insert("accounts".into(), gw.get("accounts").cloned().unwrap_or(Value::Null));
    let mut out = Obj::new();
    if model.contains("claude-") {
        out.insert("provider".into(), json!(ANTHROPIC));
        out.extend(route);
        let b = if py::truthy(gw.get("anthropic_api_base")) {
            gw["anthropic_api_base"].clone()
        } else {
            json!(base.strip_suffix("/v1").unwrap_or(&base))
        };
        out.insert("api_base".into(), b);
    } else if model.contains("gemini-") {
        out.insert("provider".into(), json!(CHAT));
        out.insert("api_base".into(), json!(base));
        out.extend(route);
    } else {
        out.insert("provider".into(), json!(RESPONSES));
        out.insert("api_base".into(), json!(base));
        out.extend(route);
    }
    out
}

// ---- settings and connections ----------------------------------------------------------------------------------- //

/// config.json / models.json read-modify-write, serialized across processes.
pub fn settings_lock() -> Option<std::fs::File> {
    let h = emptyhand_core::home::home();
    std::fs::create_dir_all(&h).ok()?;
    let f = std::fs::OpenOptions::new().create(true).append(true).read(true).open(h.join("config.lock")).ok()?;
    f.lock().ok()?;
    Some(f)
}

pub fn write_settings(data: &Obj) -> Result<(), String> {
    write_json(&settings_path(), &Value::Object(data.clone())).map(|_| ()).map_err(|e| e.to_string())
}

pub const CONNECTION_SETTINGS_EXTRA: &[&str] = &["provider", "gateway", "reasoning_effort"];

fn connection_settings() -> Vec<&'static str> {
    CONNECTION_SETTINGS_EXTRA.iter().chain(PROVIDER_SETTINGS.iter()).copied().collect()
}

/// Keep the active profile in step with the flat settings.
pub fn sync_connection(data: &mut Obj) {
    let Some(cid) = data.get("active_connection").and_then(Value::as_str).map(str::to_string) else { return };
    let config: Obj =
        connection_settings().into_iter().filter_map(|k| data.get(k).map(|v| (k.to_string(), v.clone()))).collect();
    if let Some(Value::Object(profiles)) = data.get_mut("connections")
        && let Some(Value::Object(p)) = profiles.get_mut(&cid)
    {
        p.insert("config".into(), Value::Object(config));
    }
}

/// Set one key of the settings.
pub fn save_setting(key: &str, value: Value) -> Result<(), String> {
    let _lock = settings_lock();
    let mut data = read_settings()?;
    data.insert(key.into(), value);
    sync_connection(&mut data);
    write_settings(&data)
}

fn config_of(settings: &Obj) -> Obj {
    connection_settings().into_iter().filter_map(|k| settings.get(k).map(|v| (k.to_string(), v.clone()))).collect()
}

/// (provider, address, key variable, auth, gateway): what makes two connections the same one.
pub fn identity(config: &Obj) -> (String, String, String, String, Value) {
    let name = config
        .get("provider")
        .filter(|v| py::truthy(Some(v)))
        .map_or_else(|| RESPONSES.to_string(), |v| py::str_of(Some(v)));
    let own = provider_base(&name);
    let base = config
        .get("api_base")
        .filter(|v| py::truthy(Some(v)))
        .map_or_else(|| own.clone(), |v| py::str_of(Some(v)))
        .trim_end_matches('/')
        .to_string();
    let mut mode =
        config.get("auth").filter(|v| py::truthy(Some(v))).map_or_else(|| "auto".to_string(), |v| py::str_of(Some(v)));
    if mode == "auto" && (name != RESPONSES || base != own.trim_end_matches('/')) {
        mode = "api_key".into();
    }
    let env = config
        .get("api_key_env")
        .filter(|v| py::truthy(Some(v)))
        .map_or_else(|| provider_env(&name), |v| py::str_of(Some(v)));
    (name, base, env, mode, config.get("gateway").cloned().unwrap_or(Value::Null))
}

fn label(config: &Obj) -> String {
    if config.get("provider").and_then(Value::as_str) == Some(emptyhand_api::COPILOT) {
        return "GitHub Copilot".into();
    }
    if py::truthy(config.get("gateway")) {
        return "Gateway".into();
    }
    let (name, base, env, _, _) = identity(config);
    if let Some(found) = service_of(&name, &base)
        && let Some(s) = service(found)
    {
        let mut preset = Obj::new();
        preset.insert("provider".into(), json!(s.provider));
        if let Some(b) = s.api_base {
            preset.insert("api_base".into(), json!(b));
        }
        if let Some(e) = s.api_key_env {
            preset.insert("api_key_env".into(), json!(e));
        }
        if let Some(a) = s.auth {
            preset.insert("auth".into(), json!(a));
        }
        if env == identity(&preset).2 {
            return s.label.into();
        }
    }
    "Current connection".into()
}

fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..12].to_string()
}

fn materialize(settings: &Obj) -> Obj {
    let mut data = settings.clone();
    if !data.get("connections").is_some_and(Value::is_object) {
        data.insert("connections".into(), json!({}));
    }
    let cid = data.get("active_connection").and_then(Value::as_str).map(str::to_string);
    let has = |d: &Obj, id: &str| d["connections"].as_object().is_some_and(|p| p.contains_key(id));
    if cid.as_deref().is_none_or(|c| !has(&data, c)) {
        let cid = if has(&data, "current") { new_id() } else { "current".to_string() };
        let config = config_of(&data);
        let entry = json!({"name": label(&config), "config": config});
        if let Some(Value::Object(p)) = data.get_mut("connections") {
            p.insert(cid.clone(), entry);
        }
        data.insert("active_connection".into(), json!(cid));
    }
    sync_connection(&mut data);
    data
}

fn activate(data: &mut Obj, cid: &str) {
    if data.get("active_connection").and_then(Value::as_str) != Some(cid) {
        sync_connection(data);
    }
    for k in connection_settings() {
        data.shift_remove(k);
    }
    let config = data["connections"][cid]["config"].as_object().cloned().unwrap_or_default();
    data.extend(config);
    data.entry("provider").or_insert(json!(RESPONSES));
    data.insert("active_connection".into(), json!(cid));
}

/// Make `name` the provider of new sessions, with preset keys (`api_base`, `api_key_env`, `model`, `auth`). Earlier
/// connections are kept as profiles; returns the provider settings the switch removed, for the notice.
pub fn set_default_provider(name: &str, extra: &Obj) -> Result<Vec<String>, String> {
    let _lock = settings_lock();
    let mut data = materialize(&read_settings()?);
    let mut config = Obj::new();
    config.insert("provider".into(), json!(name));
    for (k, v) in extra {
        if !v.is_null() {
            config.insert(k.clone(), v.clone());
        }
    }
    let changed = identity(&config) != identity(&config_of(&data));
    let dropped: Vec<String> = if changed {
        PROVIDER_SETTINGS
            .iter()
            .filter(|k| data.contains_key(**k) && !extra.contains_key(**k))
            .map(|k| (*k).to_string())
            .collect()
    } else {
        Vec::new()
    };
    let found = data["connections"].as_object().and_then(|p| {
        p.iter()
            .find(|(_, v)| v.get("config").and_then(Value::as_object).is_some_and(|c| identity(c) == identity(&config)))
            .map(|(k, _)| k.clone())
    });
    let cid = match found {
        Some(c) => c,
        None => {
            let cid = new_id();
            let entry = json!({"name": label(&config), "config": config});
            if let Some(Value::Object(p)) = data.get_mut("connections") {
                p.insert(cid.clone(), entry);
            }
            cid
        }
    };
    activate(&mut data, &cid);
    write_settings(&data)?;
    Ok(dropped)
}
