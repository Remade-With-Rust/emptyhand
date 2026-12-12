//! `emptyhand-runtime`: the headless loop alone, for benchmark containers (upstream's `run.sh` + `agent.py` main).
//!
//! It runs the session directory `$EMPTYHAND_SESSION` (default `/emptyhand`) laid out as upstream's container mode lays
//! it out: prompt.md, config.json, task.md. Exit codes as upstream: 0 normal, 1 error or usage limit or crash, 2 when the
//! session is busy in another process, 130 when interrupted.

use std::path::PathBuf;

use emptyhand_api::json;
use emptyhand_core::Agent;

#[global_allocator]
static ALLOC: emptyhand_alloc::Alloc = emptyhand_alloc::Alloc;

fn main() {
    let root = PathBuf::from(
        std::env::var_os("EMPTYHAND_SESSION").filter(|v| !v.is_empty()).unwrap_or_else(|| "/emptyhand".into()),
    );
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!("emptyhand-runtime {}", emptyhand_core::VERSION);
        return;
    }
    let _ = std::fs::create_dir_all(root.join("log"));
    let mut agent = Agent::new(&root);
    let cancel = agent.cancel_handle();
    let _ = ctrlc::set_handler(move || cancel.cancel());
    let lock = match agent.lock() {
        Ok(l) => l,
        Err(e) => {
            // Another process owns the session. Its files are current; this process loaded nothing to save.
            agent.log(&format!("not started: {e}"));
            std::process::exit(2);
        }
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| agent.run()));
    let code = match result {
        Ok(rc) => rc,
        Err(panic) => {
            let msg = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "a panic".into());
            let mut agent = Agent::new(&root);
            let _ = agent.load_state();
            agent.log(&format!("crash:\n{msg}"));
            agent.meta.insert("status".into(), json!("error"));
            let crashes = agent.meta.get("crashes").and_then(|v| v.as_i64()).unwrap_or(0) + 1;
            agent.meta.insert("crashes".into(), json!(crashes));
            agent.meta.insert("finish_summary".into(), json!("harness process crashed; see .state/last_error.txt"));
            agent.save_meta();
            let _ = std::fs::write(agent.state_dir().join("last_error.txt"), msg);
            1
        }
    };
    drop(lock);
    std::process::exit(code);
}
