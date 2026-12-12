//! Running one bash command the way upstream's `tool_bash` does: `bash -lc` in the work directory, stdin from the null
//! device, stdout and stderr into one file, in a process group of its own (a Job Object on Windows) that is killed
//! whole on a timeout or a cancel.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use emptyhand_api::Cancel;
use process_wrap::std::{ChildWrapper, CommandWrap};

/// How a command ended.
pub struct Ran {
    pub code: i32,
    pub killed: bool,
    pub seconds: f64,
}

/// The shell commands run in. `$EMPTYHAND_BASH` wins; on Windows Git for Windows' bash is preferred over the WSL
/// launcher in System32 (its paths are another filesystem's), then any other bash on PATH, then sh.
pub fn find_shell() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("EMPTYHAND_BASH").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    if cfg!(windows) {
        let mut candidates: Vec<PathBuf> = Vec::new();
        for var in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(base) = std::env::var_os(var) {
                let base = PathBuf::from(base);
                candidates.push(base.join("Git").join("bin").join("bash.exe"));
                candidates.push(base.join("Programs").join("Git").join("bin").join("bash.exe"));
            }
        }
        for d in &dirs {
            if d.join("git.exe").is_file()
                && let Some(root) = d.parent()
            {
                candidates.push(root.join("bin").join("bash.exe"));
                if let Some(up) = root.parent() {
                    candidates.push(up.join("bin").join("bash.exe"));
                }
            }
        }
        for d in &dirs {
            let low = d.to_string_lossy().to_lowercase();
            if !low.contains("system32") && !low.contains("windowsapps") {
                candidates.push(d.join("bash.exe"));
            }
        }
        for d in &dirs {
            candidates.push(d.join("sh.exe"));
        }
        return candidates.into_iter().find(|c| c.is_file());
    }
    for name in ["bash", "sh"] {
        if let Some(found) = dirs.iter().map(|d| d.join(name)).find(|p| p.is_file()) {
            return Some(found);
        }
    }
    None
}

fn exit_code(status: ExitStatus) -> i32 {
    if let Some(c) = status.code() {
        return c;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return -sig; // Python's returncode for a signal
        }
    }
    -1
}

/// Run `cmd` with `shell -lc` in `cwd`, writing `$ cmd\n` then its output to `outfile`. A timeout kills the group;
/// a cancel does too, and the caller sees it through `cancel.is_set()`.
pub fn run(
    shell: &Path,
    cmd: &str,
    cwd: &Path,
    env: &BTreeMap<String, String>,
    outfile: &Path,
    timeout: Duration,
    cancel: &Cancel,
) -> std::io::Result<Ran> {
    let mut f = File::create(outfile)?;
    f.write_all(format!("$ {cmd}\n").as_bytes())?;
    f.flush()?;
    let out = f.try_clone()?;
    let err = f.try_clone()?;
    let mut wrap = CommandWrap::with_new(shell, |c: &mut Command| {
        c.arg("-lc")
            .arg(cmd)
            .current_dir(cwd)
            .env_clear()
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err));
    });
    #[cfg(unix)]
    wrap.wrap(process_wrap::std::ProcessSession);
    #[cfg(windows)]
    wrap.wrap(process_wrap::std::JobObject);
    let start = Instant::now();
    let child: Arc<Mutex<Box<dyn ChildWrapper>>> = Arc::new(Mutex::new(wrap.spawn()?));
    let killer = Arc::clone(&child);
    cancel.set_killer(Box::new(move || {
        if let Ok(mut c) = killer.lock() {
            let _ = c.start_kill();
        }
    }));
    let mut killed = false;
    let status = loop {
        let polled = child.lock().map_err(|_| std::io::Error::other("child lock poisoned"))?.try_wait()?;
        if let Some(s) = polled {
            break s;
        }
        if !killed && start.elapsed() >= timeout {
            killed = true;
            if let Ok(mut c) = child.lock() {
                let _ = c.start_kill();
            }
        }
        std::thread::sleep(Duration::from_millis(if start.elapsed() < Duration::from_millis(200) { 2 } else { 20 }));
    };
    cancel.clear_killer();
    Ok(Ran { code: exit_code(status), killed, seconds: start.elapsed().as_secs_f64() })
}
