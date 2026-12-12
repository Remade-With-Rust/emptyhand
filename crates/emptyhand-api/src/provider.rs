//! The provider seam: how a transcript is sent to one model API and how its reply is added back.
//!
//! A port of Freehand's provider interface (`runtime/providers.py`): each provider keeps the transcript in its own
//! API's native format, so `transcript.json` is what is sent. A normalized response is an object with `output`
//! (provider-native), `usage` in the Responses shape, `status` (`completed` or `incomplete`), `incomplete_details`,
//! `model`, and optionally `refusal` and `stop_reason`.

use std::fmt;

use serde_json::Value;

use crate::{Cancel, Obj};

pub const RESPONSES: &str = "openai-responses";
pub const CHAT: &str = "openai-chat";
pub const ANTHROPIC: &str = "anthropic";
pub const COPILOT: &str = "copilot";

/// One tool call the model made, as the loop runs it.
#[derive(Clone, Debug)]
pub struct Call {
    pub call_id: Value,
    pub name: Value,
    pub arguments: String,
    /// Why the call cannot run as given, when the provider already knows (a malformed streamed input).
    pub invalid: Option<String>,
}

/// What a request is built from. Compaction sends a summary request through the same provider with its own items,
/// prompt and tools, so these are borrowed views rather than the agent itself.
pub struct Request<'a> {
    pub cfg: &'a Obj,
    pub prompt: &'a str,
    pub items: &'a [Value],
    pub tools: &'a [Value],
    pub session_id: &'a str,
    /// Message counts of the last requests (Claude's cache breakpoints go where they ended). The agent keeps one;
    /// compaction's summary request has its own. The provider updates it after a successful call.
    pub request_ends: &'a std::cell::RefCell<Vec<usize>>,
}

/// What a provider calls back into while a request runs.
pub trait Wire {
    /// The request exactly as it is about to go out; `key` names its item list, `cache_points` the items sent with a
    /// prompt-cache breakpoint on their last block.
    fn sending(&mut self, body: &Value, key: &str, cache_points: Option<&[usize]>);
    /// A streamed event. An error means the turn was cancelled.
    fn on_stream(&mut self, kind: &str, data: &Value) -> Result<(), SendError>;
    /// The response's headers arrived: a network error from here on is a cut stream, not a failed connection.
    fn started(&mut self);
    fn cancel(&self) -> &Cancel;
    fn user_agent(&self) -> &str;
    /// The service refused `stream_options` once: leave it out for the rest of the session.
    fn no_stream_options(&self) -> bool;
    fn set_no_stream_options(&mut self);
    /// Whether this call may go over a steerable transport (an interface someone types into, and the WebSocket mode
    /// not refused earlier in the session).
    fn steerable(&self) -> bool {
        false
    }
    /// While a steerable call runs: what sends a message the person types into it (None when it ends).
    fn set_steer(&mut self, _steer: Option<SteerFn>) {}
    /// The WebSocket mode failed: plain HTTP for the rest of the session.
    fn fallback_http(&mut self, _detail: &str) {}
    /// The transport the call went over ("websocket" or "http"), which the retry policy reads.
    fn set_transport(&mut self, _transport: &str) {}
}

/// Sends a message into a running response; false when it could not (it then waits for the next call).
pub type SteerFn = std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Why a model call failed. The agent loop decides on retries from these, as upstream's `call_model` does.
#[derive(Debug)]
pub enum SendError {
    /// The API answered with an error status.
    Http {
        status: u16,
        body: String,
        retry_after: Option<f64>,
    },
    /// The stream (or a 200 body) reported a failure.
    StreamFailure {
        code: Option<String>,
        body: String,
        retry_after: Option<f64>,
    },
    /// The stream ended before its final event.
    StreamInterrupted(String),
    /// No answer, or the connection broke.
    Net(NetError),
    /// A body that could not be parsed as JSON.
    BadJson(String),
    Cancelled,
}

impl SendError {
    /// A stream failure, taking `retry_after_ms` from the error body when the service gave one.
    pub fn stream_failure(code: Option<String>, body: String) -> Self {
        let retry_after = serde_json::from_str::<Value>(&body).ok().and_then(|d| {
            let err = d.get("error").filter(|e| crate::py::truthy(Some(e))).unwrap_or(&d).clone();
            err.get("retry_after_ms").and_then(crate::py::float_of).map(|ms| (ms / 1000.0).max(0.0))
        });
        SendError::StreamFailure { code, body, retry_after }
    }
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SendError::Http { status, .. } => write!(f, "HTTP {status}"),
            SendError::StreamFailure { code, body, .. } => {
                write!(f, "{}: {}", code.as_deref().unwrap_or("error"), crate::py::take_chars(body, 2000))
            }
            SendError::StreamInterrupted(m) => f.write_str(m),
            SendError::Net(e) => write!(f, "{e}"),
            SendError::BadJson(m) => write!(f, "{m}"),
            SendError::Cancelled => f.write_str("cancelled"),
        }
    }
}

/// What kind of network failure, as far as the retry policy needs to know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetKind {
    /// Nothing listens there.
    Refused,
    /// Reset, aborted or broken pipe.
    Reset,
    /// The name did not resolve.
    Dns,
    /// No data within the idle timeout.
    Timeout,
    /// No route: the network is down or unreachable.
    Unreachable,
    /// The server's certificate was not accepted.
    CertVerify,
    /// Another TLS failure.
    Tls,
    /// The reply was not HTTP.
    Protocol,
    Other,
}

#[derive(Clone, Debug)]
pub struct NetError {
    pub kind: NetKind,
    pub message: String,
}

impl NetError {
    pub fn new(kind: NetKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into() }
    }

    /// Upstream `connection_failure`: a lost network that may come back without a new user turn.
    pub fn connection_failure(&self) -> bool {
        matches!(self.kind, NetKind::Refused | NetKind::Reset | NetKind::Dns | NetKind::Unreachable)
    }
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// One model API. Object-safe, so a session holds a `Box<dyn Provider>` chosen by its config.
pub trait Provider: Send {
    fn name(&self) -> &'static str;
    /// The API format the transcript is kept in (`RESPONSES`, `CHAT`, `ANTHROPIC`): its own name for the built-in
    /// providers; an in-process engine that keeps a Chat Completions transcript says `CHAT`.
    fn format(&self) -> &'static str {
        self.name()
    }
    /// The default base URL ("" when there is none: set api_base for the service you use).
    fn api_base(&self) -> &'static str;
    fn api_key_env(&self) -> &'static str;
    /// What an image is called in this API's transcript format (fills `{image_part}` in the prompt).
    fn image_part(&self) -> &'static str;
    /// A user message from Responses-style parts (`input_text` / `input_image`).
    fn user(&self, parts: Vec<Value>) -> Value;
    /// A harness note or status line.
    fn note(&self, text: &str) -> Value;
    /// Append a note where the API allows one (`model` decides it on Claude).
    fn add_note(&self, items: &mut Vec<Value>, text: &str, _model: &str) {
        items.push(self.note(text));
    }
    fn tool_result(&self, call_id: &Value, output: &str) -> Value;
    /// (items to append, tool calls, reply text) from a normalized response.
    fn digest(&self, resp: &Obj, keep_reasoning: bool) -> (Vec<Value>, Vec<Call>, String);
    /// Call ids that have no result yet.
    fn open_calls(&self, items: &[Value]) -> Vec<Value>;
    /// Give every call without a result an error result in place; returns how many.
    fn pair_calls(&self, items: &mut Vec<Value>, text: &str) -> usize;
    fn strip_images(&self, items: &mut [Value]) -> usize;
    fn strip_reasoning(&self, items: &mut Vec<Value>) -> usize;
    /// One model call: the normalized response, or why it failed.
    fn send(
        &mut self,
        req: &Request<'_>,
        wire: &mut dyn Wire,
        token: Option<&str>,
        kind: &str,
    ) -> Result<Obj, SendError>;
}
