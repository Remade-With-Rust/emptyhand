//! Freehand's model-visible text, byte for byte (gate P1). Extracted from upstream by `spec/record/extract_text.py`;
//! `spec/manifest.json` pins each file's SHA-256 and `tests/frozen.rs` checks them. Changing any of these needs
//! benchmark evidence in the PR (upstream's rule, adopted here).

use std::sync::OnceLock;

use emptyhand_api::{Obj, Value};

pub const PROMPT: &str = include_str!("../text/prompt.md");
pub const TOOL_SPECS: &str = include_str!("../text/tool_specs.json");
/// The system prompt of a tools-only session (`tools_only`): no bash, the MCP servers' tools as the model's own.
/// Emptyhand's own text, not one of the frozen upstream files.
pub const TOOLS_ONLY_PROMPT: &str = include_str!("../text/tools_only_prompt.md");
pub const PROGRESS_PROMPT: &str = include_str!("../text/progress_prompt.txt");
pub const PROGRESS_REMINDER: &str = include_str!("../text/progress_reminder.txt");
pub const COMPACTION_PREFIX: &str = include_str!("../text/compaction_prefix.txt");
pub const COMPACTION_SUFFIX: &str = include_str!("../text/compaction_suffix.txt");
pub const COMPACTION_SYSTEM: &str = include_str!("../text/compaction_system.txt");
pub const COMPACTION_FORMAT: &str = include_str!("../text/compaction_format.txt");
pub const COMPACTION_SPLIT_FORMAT: &str = include_str!("../text/compaction_split_format.txt");
pub const NO_RESULT: &str = include_str!("../text/no_result.txt");
pub const IMAGE_REMOVED: &str = include_str!("../text/image_removed.txt");
pub const INTERACTIVE_NOTE: &str = include_str!("../text/interactive_note.txt");
pub const DISPLAY_NOTE: &str = include_str!("../text/display_note.txt");
pub const DEFAULT_CONFIG_JSON: &str = include_str!("../text/default_config.json");
pub const PRICING_JSON: &str = include_str!("../text/pricing.json");

/// Every frozen file by its name in `text/`, for the P1 check.
pub const FROZEN: &[(&str, &str)] = &[
    ("compaction_format.txt", COMPACTION_FORMAT),
    ("compaction_prefix.txt", COMPACTION_PREFIX),
    ("compaction_split_format.txt", COMPACTION_SPLIT_FORMAT),
    ("compaction_suffix.txt", COMPACTION_SUFFIX),
    ("compaction_system.txt", COMPACTION_SYSTEM),
    ("default_config.json", DEFAULT_CONFIG_JSON),
    ("display_note.txt", DISPLAY_NOTE),
    ("image_removed.txt", IMAGE_REMOVED),
    ("interactive_note.txt", INTERACTIVE_NOTE),
    ("no_result.txt", NO_RESULT),
    ("pricing.json", PRICING_JSON),
    ("progress_prompt.txt", PROGRESS_PROMPT),
    ("progress_reminder.txt", PROGRESS_REMINDER),
    ("prompt.md", PROMPT),
    ("tool_specs.json", TOOL_SPECS),
];

/// Upstream's DEFAULT_CONFIG, `_doc` included, in its key order.
pub fn default_config() -> Obj {
    static CFG: OnceLock<Obj> = OnceLock::new();
    CFG.get_or_init(|| serde_json::from_str(DEFAULT_CONFIG_JSON).expect("frozen default_config.json parses")).clone()
}

/// USD per token by model (upstream's PRICING table).
pub fn pricing() -> &'static Obj {
    static P: OnceLock<Obj> = OnceLock::new();
    P.get_or_init(|| serde_json::from_str(PRICING_JSON).expect("frozen pricing.json parses"))
}

/// The one tool, bash; its description names the account commands run as.
pub fn tool_specs(user: &str) -> Vec<Value> {
    let mut specs: Vec<Value> = serde_json::from_str(TOOL_SPECS).expect("frozen tool_specs.json parses");
    for spec in &mut specs {
        if let Some(Value::String(d)) = spec.get_mut("description") {
            *d = d.replace("{user}", user);
        }
    }
    specs
}
