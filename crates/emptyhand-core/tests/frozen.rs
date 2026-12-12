//! Gate P1: the model-visible text compiled into Emptyhand is byte-identical to upstream Freehand at the pinned commit.
//! spec/manifest.json (written by spec/record/extract_text.py from the upstream checkout) holds each file's SHA-256.

use std::path::PathBuf;

use emptyhand_api::Value;
use emptyhand_core::calltrace::sha_hex;
use emptyhand_core::text;

#[test]
fn frozen_text_matches_upstream() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/manifest.json");
    let m: Value = serde_json::from_str(&std::fs::read_to_string(manifest).expect("spec/manifest.json")).expect("json");
    let files = m["files"].as_object().expect("files");
    assert_eq!(files.len(), text::FROZEN.len(), "manifest and text::FROZEN list different files");
    for (name, content) in text::FROZEN {
        let want = files.get(*name).and_then(Value::as_str).unwrap_or_else(|| panic!("{name} is not in the manifest"));
        assert_eq!(sha_hex(content.as_bytes()), want, "{name} differs from upstream {}", m["commit"]);
    }
}

#[test]
fn tool_spec_names_the_user() {
    let specs = text::tool_specs("alice");
    let d = specs[0]["description"].as_str().unwrap();
    assert!(d.starts_with("Run a bash command (bash -lc) as alice in the workdir"));
    assert_eq!(specs[0]["parameters"]["required"], serde_json::json!(["command", "description"]));
}
