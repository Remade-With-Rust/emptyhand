//! Emptyhand's shared seam: the types every model provider and the agent loop agree on.
//!
//! The transcript is kept in each provider's own wire format, as Freehand keeps it, so items are JSON values rather
//! than typed structs: what the model edits in `transcript.json` is exactly what is sent. [`Provider`] is the one
//! seam every model goes through (cloud APIs, OpenAI-compatible servers, and later Mylodon in process); [`Wire`] is
//! what a provider may call back into while a request runs.

pub mod cancel;
pub mod provider;
pub mod py;
pub mod pyjson;
pub mod rx;

pub use cancel::Cancel;
pub use provider::{
    ANTHROPIC, CHAT, COPILOT, Call, NetError, NetKind, Provider, RESPONSES, Request, SendError, SteerFn, Wire,
};
pub use serde_json::{Map, Value, json};

/// A JSON object, in insertion order (serde_json's `preserve_order`), as Python dicts are.
pub type Obj = Map<String, Value>;
