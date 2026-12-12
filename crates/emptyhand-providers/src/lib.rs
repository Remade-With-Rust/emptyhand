//! Model providers: how the transcript is sent to an API and how the reply is added back to it.
//!
//! A port of Freehand's `runtime/providers.py` (v0.1.5). Each provider keeps the transcript in its own API's native
//! format. Phase 1 carries the OpenAI Responses API and OpenAI-compatible Chat Completions (with every vendor quirk
//! upstream handles), and Anthropic Messages (the SDK's wire, written out).

pub mod anthropic;
pub mod chat;
pub mod compat;
pub mod convert;
pub mod http;
pub mod responses;
pub mod sse;
mod util;
pub mod ws;

pub use anthropic::Anthropic;
pub use chat::Chat;
pub use responses::Responses;
pub use util::{api_key, deployment, image_mime, retry_after_header, set_saved_keys, take_system_note};

use emptyhand_api::{CHAT, Provider, RESPONSES};

/// The providers a session can name, in upstream's order.
pub const PROVIDERS: &[&str] = &[RESPONSES, emptyhand_api::ANTHROPIC, CHAT, emptyhand_api::COPILOT];

/// What each API's transcript format is called, for the note after a switch.
pub fn format_name(provider: &str) -> &str {
    match provider {
        RESPONSES => "OpenAI Responses",
        emptyhand_api::ANTHROPIC => "Anthropic Messages",
        CHAT => "Chat Completions",
        other => other,
    }
}

/// A provider that does not live in this crate: an in-process engine (Mylodon) registered by the binary that links it.
pub type Factory = fn() -> Box<dyn Provider>;

static REGISTERED: std::sync::Mutex<Vec<(&'static str, Factory)>> = std::sync::Mutex::new(Vec::new());

/// Make `name` a provider a config can name. A later registration of the same name replaces the earlier.
pub fn register(name: &'static str, make: Factory) {
    let mut r = REGISTERED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    r.retain(|(n, _)| *n != name);
    r.push((name, make));
}

/// The registered providers' names.
pub fn registered() -> Vec<&'static str> {
    REGISTERED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().map(|(n, _)| *n).collect()
}

/// The provider a config names (`None`: the Responses API).
pub fn get(name: Option<&str>) -> Result<Box<dyn Provider>, String> {
    let wanted = name.unwrap_or(RESPONSES);
    if let Some(make) = REGISTERED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|(n, _)| *n == wanted)
        .map(|(_, f)| *f)
    {
        return Ok(make());
    }
    match wanted {
        RESPONSES => Ok(Box::new(Responses)),
        CHAT => Ok(Box::new(Chat)),
        emptyhand_api::ANTHROPIC => Ok(Box::new(Anthropic)),
        emptyhand_api::COPILOT => Err("GitHub Copilot sign-in is not available in Emptyhand".into()),
        other => Err(format!("unknown provider {other:?}; choose one of {}", PROVIDERS.join(", "))),
    }
}
