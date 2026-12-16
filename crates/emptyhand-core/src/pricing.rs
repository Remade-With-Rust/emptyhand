//! What a model costs, for the status line the model sees. Unknown models show no cost rather than a wrong one.

use emptyhand_api::{Obj, Value, py};

use crate::text;

pub const LONG_CONTEXT_ABOVE: i64 = 272_000;

/// The model's own name without a gateway or provider prefix: gw-gpt-6-astra -> gpt-6-astra,
/// deepseek/deepseek-reasoner -> deepseek-reasoner, my-gateway-claude-opus-5-5 -> claude-opus-5-5.
pub fn base_model(model: Option<&Value>) -> String {
    let name = py::str_or_empty(model);
    let name = name.split('@').next().unwrap_or("");
    let slug = name.rsplit('/').next().unwrap_or("").split(':').next().unwrap_or("").to_string();
    let low = slug.to_lowercase();
    let table = text::pricing();
    if table.contains_key(&low) {
        return low;
    }
    for fam in ["claude-", "gemini-", "deepseek-", "kimi-", "qwen", "glm-", "minimax-", "grok-"] {
        if let Some(i) = low.find(fam) {
            return low[i..].to_string();
        }
    }
    let mut best: Option<&String> = None;
    for k in table.keys() {
        if low.ends_with(&format!("-{k}")) && best.is_none_or(|b| k.len() > b.len()) {
            best = Some(k);
        }
    }
    best.cloned().unwrap_or(slug)
}

/// Per-token pricing from models.json (written by `emptyhand models --sync`), when not in the built-in table.
pub fn cached_pricing(model: Option<&Value>) -> Option<Obj> {
    let raw = std::fs::read_to_string(crate::home::home().join("models.json")).ok()?;
    let data: Value = serde_json::from_str(&raw).ok()?;
    let models = data.get("models")?.as_object()?;
    let bm = base_model(model);
    for key in [py::str_or_empty(model), bm.clone(), bm.to_lowercase()] {
        if let Some(p) = models.get(&key).and_then(|e| e.get("pricing")).and_then(Value::as_object) {
            return Some(p.clone());
        }
    }
    None
}

/// The rate table for a model: the config's own, the built-in one, or the synced catalog's.
pub fn pricing_for(cfg: &Obj) -> Option<Obj> {
    known_pricing(cfg).or_else(|| cached_pricing(cfg.get("model")))
}

/// `pricing_for` without the synced catalog, which is a file in Emptyhand's home.
pub fn known_pricing(cfg: &Obj) -> Option<Obj> {
    if let Some(Value::Object(p)) = cfg.get("pricing_per_token").filter(|p| py::truthy(Some(p))) {
        return Some(p.clone());
    }
    if let Some(Value::Object(p)) = text::pricing().get(&base_model(cfg.get("model"))) {
        return Some(p.clone());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use emptyhand_api::json;

    #[test]
    fn base_models() {
        assert_eq!(base_model(Some(&json!("gw-gpt-6-astra"))), "gpt-6-astra");
        assert_eq!(base_model(Some(&json!("deepseek/deepseek-reasoner"))), "deepseek-reasoner");
        assert_eq!(base_model(Some(&json!("my-gateway-claude-opus-5-5"))), "claude-opus-5-5");
        assert_eq!(base_model(Some(&json!("fake"))), "fake");
        assert_eq!(base_model(Some(&json!("GPT-6-SOL@team"))), "gpt-6-sol");
    }
}
