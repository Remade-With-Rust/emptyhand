//! What drives a session from outside the headless run: MCP servers the model reaches from bash, the ACP server an
//! editor speaks to, and the session controller they (and the terminal and web interfaces) share.

pub mod acp;
pub mod acp_mcp;
pub mod control;
pub mod mcp;
pub mod mcp_tools;
pub mod uitext;
pub mod usercommands;
