//! A tools-only session's tools: every tool of the session's MCP servers, offered to the model as its own function
//! (`<server>__<tool>`, with the server's input schema), and nothing else. There is no shell in such a session, so a
//! server started read-only stays read-only whatever the model asks for.
//!
//! The tools are listed once, when the session starts. Each server's connection is opened on its first call and kept
//! for the session, so a server that opens a database does so once; a connection that fails is opened afresh on the
//! next call.

use std::collections::BTreeMap;

use emptyhand_api::{Obj, Value, json, py};
use emptyhand_core::ToolHost;

use crate::mcp;

/// The longest tool name the model providers accept.
const NAME_MAX: usize = 64;

/// What the model calls a server's tool: `<server>__<tool>`, in the characters every provider accepts.
pub fn tool_name(server: &str, tool: &str) -> String {
    let raw = format!("{server}__{tool}");
    let clean: String =
        raw.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    clean.chars().take(NAME_MAX).collect()
}

/// A server's input schema as a function's parameters: always an object schema, without the keys some providers
/// refuse (`$schema`).
fn parameters(schema: Option<&Value>) -> Value {
    let mut p = schema.and_then(Value::as_object).cloned().unwrap_or_default();
    p.remove("$schema");
    if !p.contains_key("type") {
        p.insert("type".into(), json!("object"));
    }
    if !p.contains_key("properties") {
        p.insert("properties".into(), json!({}));
    }
    Value::Object(p)
}

pub struct McpTools {
    /// Model-facing name -> (server, the server's own tool name).
    names: BTreeMap<String, (String, String)>,
    specs: Vec<Value>,
    servers: Obj,
    open: BTreeMap<String, mcp::Connection>,
    timeout: f64,
}

impl McpTools {
    /// List the tools of `servers` (as `mcp::servers` gives them). Returns the host and a line for each server that
    /// could not be listed, for the session's log; such a server offers no tools.
    pub fn list(servers: &Obj, timeout: f64) -> (Self, Vec<String>) {
        let mut host = Self {
            names: BTreeMap::new(),
            specs: Vec::new(),
            servers: servers.clone(),
            open: BTreeMap::new(),
            timeout,
        };
        let mut problems = Vec::new();
        for (server, spec) in servers {
            let listed = mcp::open_client(server, spec, timeout).and_then(|mut c| {
                let tools = c.tools()?;
                Ok((c, tools))
            });
            let (conn, tools) = match listed {
                Ok(x) => x,
                Err(e) => {
                    problems.push(format!("{server}: {e}"));
                    continue;
                }
            };
            host.open.insert(server.clone(), conn);
            for t in tools {
                let tool = py::str_of(t.get("name"));
                if tool.is_empty() {
                    continue;
                }
                let name = tool_name(server, &tool);
                if host.names.contains_key(&name) {
                    problems.push(format!("{server}: two tools are both called {name}; the second is not offered"));
                    continue;
                }
                host.specs.push(json!({
                    "type": "function",
                    "name": name,
                    "description": py::str_or_empty(t.get("description")).trim(),
                    "parameters": parameters(t.get("inputSchema")),
                }));
                host.names.insert(name, (server.clone(), tool));
            }
        }
        (host, problems)
    }

    pub fn is_empty(&self) -> bool {
        self.specs.is_empty()
    }
}

impl ToolHost for McpTools {
    fn specs(&self) -> Vec<Value> {
        self.specs.clone()
    }

    fn call(&mut self, name: &str, args: &Value) -> Option<String> {
        let (server, tool) = self.names.get(name).cloned()?;
        let args = if args.is_object() { args.clone() } else { Value::Object(Obj::new()) };
        if !self.open.contains_key(&server) {
            let spec = self.servers.get(&server).cloned().unwrap_or(Value::Null);
            match mcp::open_client(&server, &spec, self.timeout) {
                Ok(c) => {
                    self.open.insert(server.clone(), c);
                }
                Err(e) => return Some(format!("{name}: {server} could not be reached: {e}")),
            }
        }
        let conn = self.open.get_mut(&server)?;
        Some(match conn.call(&tool, &args) {
            Ok(r) => {
                let text = mcp::result_text(&r, None);
                if py::truthy(r.get("isError")) { format!("{name} failed: {text}") } else { text }
            }
            Err(e) => {
                // A broken connection is opened afresh on the next call.
                self.open.remove(&server);
                format!("{name} failed: {e}")
            }
        })
    }
}

/// Whether the session in `dir` is tools-only (its config.json says `"tools_only": true`).
pub fn session_is_tools_only(dir: &std::path::Path) -> bool {
    std::fs::read_to_string(dir.join("config.json"))
        .ok()
        .and_then(|t| emptyhand_api::pyjson::loads(&t).ok())
        .is_some_and(|c| py::truthy(c.get("tools_only")))
}

/// Give a tools-only session in `dir` the settings' MCP servers' tools. Returns what to tell the person: each
/// server that could not be listed, and a warning when no tool is left (the model then has nothing to call).
/// A session that is not tools-only is left as it is.
pub fn attach(agent: &mut emptyhand_core::Agent, dir: &std::path::Path) -> Vec<String> {
    if !session_is_tools_only(dir) {
        return Vec::new();
    }
    let settings = emptyhand_session::read_settings().unwrap_or_default();
    let (host, mut problems) = McpTools::list(&mcp::servers(&settings), mcp::TIMEOUT_S);
    if host.is_empty() {
        problems.push(
            "tools-only session: no MCP tool is available, so the model has nothing to call (`emptyhand mcp add`)."
                .into(),
        );
    }
    agent.tool_host = Some(Box::new(host));
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_are_safe_for_every_provider() {
        assert_eq!(tool_name("ragconverter", "ragconverter_convert"), "ragconverter__ragconverter_convert");
        assert_eq!(tool_name("faucet-twin", "list.campaigns"), "faucet-twin__list_campaigns");
        assert_eq!(tool_name(&"s".repeat(40), &"t".repeat(40)).len(), NAME_MAX);
    }

    #[test]
    fn a_schema_becomes_object_parameters_without_its_dollar_schema() {
        let p =
            parameters(Some(&json!({"$schema": "x", "type": "object", "properties": {"files": {"type": "array"}}})));
        assert_eq!(p, json!({"type": "object", "properties": {"files": {"type": "array"}}}));
        assert_eq!(parameters(None), json!({"type": "object", "properties": {}}));
    }
}
