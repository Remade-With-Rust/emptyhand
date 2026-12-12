//! Emptyhand's home directory: `$EMPTYHAND_HOME`, default `~/.emptyhand` (upstream: `$FREEHAND_HOME`, `~/.freehand`).

use std::path::PathBuf;

pub fn home() -> PathBuf {
    match std::env::var_os("EMPTYHAND_HOME").filter(|v| !v.is_empty()) {
        Some(h) => PathBuf::from(h),
        None => user_home().join(".emptyhand"),
    }
}

/// The person's home directory.
pub fn user_home() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// A path as the model and bash see it: forward slashes, so a Windows path works in Git Bash too.
pub fn shown(p: &std::path::Path) -> String {
    let s = p.to_string_lossy().into_owned();
    if cfg!(windows) { s.replace('\\', "/") } else { s }
}

/// `getpass.getuser()`: LOGNAME, USER, LNAME, USERNAME, else the account database (here: "the current user").
pub fn user_name() -> String {
    for k in ["LOGNAME", "USER", "LNAME", "USERNAME"] {
        if let Some(v) = std::env::var_os(k).filter(|v| !v.is_empty()) {
            return v.to_string_lossy().into_owned();
        }
    }
    "the current user".into()
}
