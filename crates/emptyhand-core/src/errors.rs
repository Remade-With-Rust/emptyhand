//! Failed model calls: classification for the retry policy, and the service's own message out of its error body.

use emptyhand_api::{NetError, NetKind, SendError, Value, py, re};

/// Error codes that retrying cannot fix.
pub const NON_RETRYABLE_CODES: &[&str] = &[
    "subscription_sharing_usage_limit_exceeded",
    "subscription_sharing_user_not_eligible",
    "subscription_sharing_unsupported_capability",
    "subscription_sharing_route_not_supported",
    "subscription_sharing_invalid_user",
    "chatpass_v2_scope_not_authorized",
    "chatpass_v2_invalid_authorization_context",
    "insufficient_quota",
    "quota_exceeded",
    "usage_limit_reached",
    "billing_hard_limit_reached",
    "invalid_api_key",
    "authentication_error",
    "permission_error",
    "invalid_request_error",
    "context_length_exceeded",
    "model_not_found",
    "content_policy_violation",
];
pub const USAGE_LIMIT_CODE: &str = "subscription_sharing_usage_limit_exceeded";
pub const USAGE_URL: &str = "https://chatgpt.com/settings/usage";

pub fn non_retryable(code: Option<&str>) -> bool {
    code.is_some_and(|c| NON_RETRYABLE_CODES.contains(&c))
}

/// The APIs' answers to a tool call without a result (Messages, Responses, Chat Completions).
pub fn unpaired(body: &str) -> bool {
    re!(r"`tool_use` ids were found without `tool_result` blocks|No tool output found for function call|must be followed by tool messages responding to each|number of function response parts|not the same number of function calls and responses", true).is_match(body)
}

/// `auth.error_code`: the code in an error body.
pub fn error_code(body: &str) -> Option<String> {
    let data: Value = serde_json::from_str(body).ok()?;
    let obj = data.as_object()?;
    match obj.get("error") {
        Some(Value::Object(err)) => {
            let c = err.get("code").filter(|c| py::truthy(Some(c))).or_else(|| err.get("type"));
            c.filter(|c| !c.is_null()).map(|c| py::str_of(Some(c)))
        }
        Some(Value::String(s)) => Some(s.clone()),
        _ => obj.get("code").filter(|c| !c.is_null()).map(|c| py::str_of(Some(c))),
    }
}

/// An API call that failed for good. `status` 0: no answer at all (the connection, not the service).
#[derive(Clone, Debug)]
pub struct ModelError {
    pub status: u16,
    pub body: String,
    pub code: Option<String>,
    pub retried_s: f64,
}

impl ModelError {
    pub fn new(status: u16, body: impl Into<String>) -> Self {
        let body = body.into();
        Self { status, code: error_code(&body), body, retried_s: 0.0 }
    }

    /// An HTTP 429 that says it is a rate limit, in its code or its type. A service can put its own code beside the
    /// type: `{"type": "rate_limit_error", "code": "model_rejected_request"}`.
    pub fn rate_limited(&self) -> bool {
        let named = |c: Option<&str>| matches!(c, Some("rate_limit_exceeded" | "rate_limit_error"));
        self.status == 429
            && (named(self.code.as_deref())
                || serde_json::from_str::<Value>(&self.body)
                    .is_ok_and(|v| named(v.pointer("/error/type").and_then(Value::as_str))))
    }

    pub fn rejects_transcript_edit(&self) -> bool {
        if self.status == 400 {
            return true;
        }
        if self.status == 422 {
            // Only content-schema diagnostics identify the edited history, not tool definitions or model settings.
            let message = error_detail(&self.body);
            return re!(r"\b(?:messages|input)(?:\[\d+\]|\.\d+)\.content\b", true).is_match(&message)
                && re!(r"\b(?:missing field|invalid type|unknown variant|unknown field)\b", true).is_match(&message);
        }
        // A gateway can accept the HTTP request and reject its tool history inside the stream.
        if self.status != 200 || !matches!(self.code.as_deref(), Some("validation_error" | "invalid_request_error")) {
            return false;
        }
        let message = error_detail(&self.body);
        message.to_lowercase().contains("no tool call found for function call output") || unpaired(&message)
    }
}

impl std::fmt::Display for ModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.status != 0 {
            write!(f, "HTTP {}: {}", self.status, py::take_chars(&self.body, 2000))
        } else {
            f.write_str(py::take_chars(&self.body, 2000))
        }
    }
}

/// Some gateways report image validation as an HTTP 200 stream with an unknown error code.
pub fn image_input_error(body: &str) -> bool {
    re!(r"input_image image_url normalization error|\binvalid_image(?:_[a-z]+)?\b|\binvalid image\b|\bimage data\b.*\b(?:invalid|valid image|decode)\b", true).is_match(body)
}

/// The context no longer fits (compaction's `overflow`).
pub fn overflow(status: u16, code: Option<&str>, body: &str) -> bool {
    if re!(r"rate limit|too many requests|throttl", true).is_match(body) {
        return false;
    }
    status == 413 || code == Some("context_length_exceeded")
        || re!(r"context[_ ](?:length|window).*(?:exceed|limit)|exceeds.*context (?:window|length)|maximum context|prompt (?:is )?too long|input token count.*exceeds|maximum prompt length|exceeded model token limit|context window exceeds|reduce the length of the messages|exceeds the available context size|exceeded the model's context size|the context is full|the context holds \d+", true).is_match(body)
}

pub fn overflow_err(e: &ModelError) -> bool {
    overflow(e.status, e.code.as_deref(), &e.body)
}

/// The message inside a service's error body: `{"error": {"message"}}`, a list of those, `{"message"}` or
/// `{"detail"}`; an HTML page by its title; anything else as it came, cut short.
pub fn error_detail(body: &str) -> String {
    let text = body.trim();
    let mut data: Option<Value> = serde_json::from_str(text).ok();
    if let Some(Value::Array(a)) = &data {
        data = a.first().cloned();
    }
    if let Some(Value::Object(d)) = &data {
        let inner = d.get("error").cloned().unwrap_or_else(|| Value::Object(d.clone()));
        match &inner {
            Value::String(s) => return innermost(s),
            Value::Object(o) => {
                for key in ["message", "detail", "error_description"] {
                    if let Some(Value::String(s)) = o.get(key)
                        && !s.trim().is_empty()
                    {
                        return innermost(s);
                    }
                }
            }
            _ => {}
        }
        if let Some(Value::String(s)) = d.get("detail") {
            return innermost(s);
        }
    }
    if let Some(caps) = re!(r"<title>(.*?)</title>", true, true).captures(text)
        && let Some(Some(r)) = caps.get(1)
    {
        return py::take_chars(text[r.clone()].trim(), 200).to_string();
    }
    let stripped = re!(r"<[^>]+>").replace_all(text, |_| " ".into());
    let collapsed = re!(r"\s+").replace_all(&stripped, |_| " ".into());
    let out = py::take_chars(collapsed.trim(), 400).to_string();
    if out.is_empty() { "no details".into() } else { out }
}

/// A gateway puts the service's whole error body inside its own message; the service's message says what is wrong.
fn innermost(message: &str) -> String {
    if let Some(start) = message.find('{') {
        let mut de = serde_json::Deserializer::from_str(&message[start..]).into_iter::<Value>();
        if let Some(Ok(inner)) = de.next()
            && (inner.is_object() || inner.is_array())
        {
            let deeper = error_detail(&py::dumps(&inner, true));
            if deeper != "no details" && !deeper.starts_with('{') {
                return deeper;
            }
        }
    }
    py::take_chars(re!(r"\s+").replace_all(message, |_| " ".into()).trim(), 400).to_string()
}

/// What went wrong with a connection, in words.
pub fn connection_problem(e: &SendError) -> String {
    match e {
        SendError::StreamInterrupted(_) => "the connection was cut before the reply was finished".into(),
        SendError::Net(n) => net_problem(n),
        other => other.to_string(),
    }
}

pub fn net_problem(n: &NetError) -> String {
    match n.kind {
        NetKind::Timeout => "the service did not answer in time".into(),
        NetKind::Refused => "the connection was refused (is the service running at that address?)".into(),
        NetKind::Dns => "the service's address could not be found (DNS); check the network or api_base".into(),
        NetKind::Reset => {
            if n.message.is_empty() {
                "the connection failed".into()
            } else {
                format!("the connection failed ({})", n.message)
            }
        }
        _ => format!("could not reach the service: {}", n.message),
    }
}

/// A connection refused by an address on this machine: nothing listens there.
pub fn refused_here(n: &NetError, api_base: Option<&Value>) -> bool {
    let msg = n.message.to_lowercase();
    let refused = n.kind == NetKind::Refused
        || msg.contains("connection refused")
        || msg.contains("errno 61")
        || msg.contains("errno 111");
    let host = emptyhand_providers::http::Url::parse(&py::str_or_empty(api_base))
        .map(|u| u.host.to_lowercase())
        .unwrap_or_default();
    refused && (matches!(host.as_str(), "localhost" | "::1" | "0.0.0.0") || host.starts_with("127."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn details() {
        assert_eq!(
            error_detail(r#"{"error": {"message": "Incorrect API key provided."}}"#),
            "Incorrect API key provided."
        );
        assert_eq!(error_detail(r#"[{"error": {"message": "quota"}}]"#), "quota");
        assert_eq!(error_detail("<html><title>502 Bad Gateway</title></html>"), "502 Bad Gateway");
        assert_eq!(
            error_detail(
                r#"{"error": {"message": "litellm.APIError: {\"error\": {\"message\": \"monthly quota\"}} failed"}}"#
            ),
            "monthly quota"
        );
        assert_eq!(error_detail(""), "no details");
        assert_eq!(
            error_code(r#"{"error": {"message": "x", "type": "invalid_request_error"}}"#).as_deref(),
            Some("invalid_request_error")
        );
    }

    #[test]
    fn rate_limits() {
        let own_code = r#"{"error":{"message":"Please retry shortly.","type":"rate_limit_error","code":"model_rejected_request"}}"#;
        assert!(ModelError::new(429, own_code).rate_limited());
        assert!(ModelError::new(429, r#"{"error":{"type":"requests","code":"rate_limit_exceeded"}}"#).rate_limited());
        assert!(ModelError::new(429, r#"{"type":"error","error":{"type":"rate_limit_error"}}"#).rate_limited());
        assert!(!ModelError::new(400, own_code).rate_limited());
        assert!(!ModelError::new(429, r#"{"error":{"type":"billing","code":"no_credit"}}"#).rate_limited());
        assert!(!ModelError::new(429, "slow down").rate_limited());
    }

    #[test]
    fn overflows() {
        assert!(overflow(400, None, "Your input exceeds the context window of this model."));
        assert!(!overflow(429, None, "rate limit: context length exceeded"));
        assert!(overflow(413, None, ""));
        // A local GGUF server's wording: a 400 with no error code.
        assert!(overflow(
            400,
            None,
            r#"{"error":{"message":"the context is full: the conversation is 6009 tokens and the context holds 4096; drop earlier turns","type":"invalid_request_error"}}"#
        ));
    }
}
