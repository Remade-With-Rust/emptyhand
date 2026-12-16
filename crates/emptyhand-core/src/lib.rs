//! The Emptyhand agent loop: Freehand's runtime, remade in Rust.
//!
//! The model gets one `bash` tool, a short prompt, a transcript file it may edit, and a status line after each turn;
//! the loop decides nothing else. Every byte the model sees is upstream's (see [`text`]).

pub mod agent;
pub mod bash;
pub mod calltrace;
pub mod compaction;
pub mod errors;
pub mod faults;
pub mod home;
pub mod images;
pub mod pricing;
pub mod progress;
pub mod record;
pub mod shellenv;
pub mod text;

pub use agent::{Agent, CallErr, Cancelled, FINISHED_BY_TOOL, ToolHost, ToolReply, VERSION, write_json};
