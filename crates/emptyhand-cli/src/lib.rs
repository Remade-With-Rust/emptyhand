//! `emptyhand`: the command line. Phase 1 carries the headless run (`-p`, upstream's contract: activity on stderr, the
//! final reply on stdout, `--json` events on stdout), continuing a session, OpenAI-compatible server detection, and the
//! session, trace and trust commands. The interactive terminal session arrives in plan Phase 5.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use emptyhand_api::{Obj, Value, json, py};
use emptyhand_core::Agent;
use emptyhand_core::home::shown;
use emptyhand_providers::compat;
use emptyhand_session as session;

const JSON_SCHEMA: i64 = 1;
const USAGE: &str = "\
emptyhand: an agent harness that leaves the decisions to the model.

Usage:
  emptyhand [TASK] [options]          the interactive session (TASK, when given, is its first message)
  emptyhand -c | --resume [ID] [--fork]   ... going on with the latest session here, or one picked
  emptyhand -p TASK [options]        run TASK headless: activity on stderr, the final reply on stdout
  emptyhand -p - [options]           read TASK from standard input
  emptyhand -c -p TASK               TASK is the next message of the latest session in this directory
  emptyhand --resume ID -p TASK      ... of the session ID (a unique prefix)
  emptyhand --resume ID --fork -p TASK   ... of a copy of it, leaving the session as it was

Options:
  --json                 with -p: one JSON event per line on stdout (session, text, tool_start, tool_end, ..., result)
  --model NAME           model for this session
  --effort LEVEL         reasoning effort (none, low, medium, high, xhigh, max)
  --provider NAME        openai-responses (default) or openai-chat (any OpenAI-compatible server)
  --api-base URL         API base, e.g. http://127.0.0.1:8080/v1 for llama-server
  --tools-only           no shell: the model's only tools are the MCP servers' tools, called directly
  --mcp-native           bash, and beside it the MCP servers' tools as the model's own (the default with MCP servers)
  --no-mcp-native        MCP servers reached from bash only (`emptyhand mcp call`), as before 0.4
  --api-key-env NAME     environment variable holding the API key
  --version

Commands:
  eval [--only a,b] [--out FILE]   the tool-call conformance suite against the model the options name
  models --api-base URL  what an OpenAI-compatible server serves, and its context windows
  sessions [--all] [--limit N]     list sessions (here, or everywhere)
  sessions export ID [--html] [-o FILE]   a session as Markdown (or a web page)
  sessions rm ID [-y]    delete a session
  sessions mark ID pass|fail [--why TEXT]   record how a session went (trace export carries it, for training)
  sessions import DIR    bring in a Freehand session directory (~/.freehand/sessions/<id>)
  sessions export ID --freehand DIR       write a session out as a Freehand session directory
  skills                 the skills a session here is told about
  acp                    serve the Agent Client Protocol on stdin/stdout (for editors such as Zed)
  mcp [list]             MCP servers set up for sessions
  mcp add NAME [--env K=V]... [--persistent] -- COMMAND [ARGS...]   add a server started as a process
  mcp add NAME --url URL [--header K=V]...   add a server reached over HTTP
  mcp remove NAME
  mcp tools NAME [TOOL] [--json] [--timeout S]   a server's tools (one with its input schema)
  mcp call NAME TOOL ['JSON' | -] [--timeout S]  call a tool (what the model runs from bash)
  trace [ID] [--request N] [--verify]   what each model call sent and got back
  trace export [ID...] [--here | --all] [-o FILE]   sessions as training rows (JSONL chat format, tools included)
  trust [--no]           trust (or not) this folder's AGENTS.md and project skills
  login SERVICE [--default] [--region R] [--resource R] [--project P] [--deployment D]
                         save an API key for a service (openai, anthropic, bedrock, azure, openrouter, ...), sealed in
                         the store; vertex / vertex-claude point new sessions at a Google Cloud project
  login --key-env NAME   save a key under any variable name
  logout SERVICE | --key-env NAME   remove a saved key
  models --sync [--catalog-url URL]   sync context windows, prices and efforts from a catalog (models.dev)
  status                 the sign-in and which API keys are there, without showing any
  web [--port N] [--no-open]   the interface in a browser window, served to this machine only
  web --background       start (or find) the server the desktop app uses; prints its address as JSON
";

struct Args {
    task: Option<String>,
    json: bool,
    cont: bool,
    resume: Option<String>,
    fork: bool,
    overrides: Obj,
    command: Option<String>,
    rest: Vec<String>,
    first: Option<String>,
}

fn parse(argv: Vec<String>) -> Result<Args, String> {
    const COMMANDS: &[&str] =
        &["models", "sessions", "trace", "trust", "login", "logout", "status", "eval", "skills", "mcp", "acp", "web"];
    let mut a = Args {
        task: None,
        json: false,
        cont: false,
        resume: None,
        fork: false,
        overrides: Obj::new(),
        command: None,
        rest: Vec::new(),
        first: None,
    };
    let mut it = argv.into_iter().peekable();
    let value = |it: &mut std::iter::Peekable<std::vec::IntoIter<String>>, flag: &str| {
        it.next().ok_or_else(|| format!("{flag} needs a value"))
    };
    let mut verbatim = false;
    while let Some(arg) = it.next() {
        // After a command, the model options still apply (`emptyhand eval --model ...`); the rest are the command's.
        // After `--` everything is the command's (`mcp add NAME -- server --model x`).
        const GLOBAL: &[&str] = &["--model", "--effort", "--provider", "--api-base", "--api-key-env"];
        if a.command.is_some() && (verbatim || arg == "--") {
            verbatim = true;
            a.rest.push(arg);
            continue;
        }
        if a.command.is_some() && !GLOBAL.contains(&arg.split('=').next().unwrap_or("")) {
            a.rest.push(arg);
            continue;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        let take = |it: &mut std::iter::Peekable<std::vec::IntoIter<String>>| match inline.clone() {
            Some(v) => Ok(v),
            None => value(it, &flag),
        };
        match flag.as_str() {
            "-h" | "--help" => return Err(String::new()),
            "--version" | "-V" => {
                println!("emptyhand {}", emptyhand_core::VERSION);
                std::process::exit(0);
            }
            "-p" | "--print" => a.task = Some(take(&mut it)?),
            "--json" => a.json = true,
            "--tools-only" => {
                a.overrides.insert("tools_only".into(), json!(true));
            }
            "--mcp-native" => {
                a.overrides.insert("mcp_native".into(), json!(true));
            }
            "--no-mcp-native" => {
                a.overrides.insert("mcp_native".into(), json!(false));
            }
            "-c" | "--continue" => a.cont = true,
            "--fork" | "--fork-session" => a.fork = true,
            "--resume" => {
                a.resume = Some(match inline.clone() {
                    Some(v) => v,
                    None => match it.peek() {
                        Some(n) if !n.starts_with('-') && !COMMANDS.contains(&n.as_str()) => {
                            it.next().unwrap_or_default()
                        }
                        _ => String::new(),
                    },
                });
            }
            "--model" => {
                a.overrides.insert("model".into(), json!(take(&mut it)?));
            }
            "--effort" => {
                let e = take(&mut it)?;
                if !["none", "low", "medium", "high", "xhigh", "max"].contains(&e.as_str()) {
                    return Err(format!("--effort: {e:?} is not one of none, low, medium, high, xhigh, max"));
                }
                a.overrides.insert("reasoning_effort".into(), json!(e));
            }
            "--provider" => {
                a.overrides.insert("provider".into(), json!(take(&mut it)?));
            }
            "--api-base" => {
                a.overrides.insert("api_base".into(), json!(take(&mut it)?));
            }
            "--api-key-env" => {
                a.overrides.insert("api_key_env".into(), json!(take(&mut it)?));
            }
            f if f.starts_with('-') && f != "-" => return Err(format!("unknown option {f}")),
            c if COMMANDS.contains(&c) && a.task.is_none() && a.first.is_none() => a.command = Some(c.to_string()),
            _ => {
                if a.first.is_some() {
                    return Err(format!("unexpected argument {arg:?}"));
                }
                a.first = Some(arg);
            }
        }
    }
    if a.first.is_some() && a.task.is_some() {
        return Err("give the task once: after -p, or as a first word without -p".into());
    }
    Ok(a)
}

/// The whole command line: parse `std::env::args`, run, and return the exit code. A binary that links an in-process
/// engine registers its provider (`emptyhand_providers::register`) and then calls this.
pub fn run() -> i32 {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse(argv) {
        Ok(a) => a,
        Err(e) if e.is_empty() => {
            print!("{USAGE}");
            return 0;
        }
        Err(e) => {
            eprintln!("emptyhand: {e}\n\n{USAGE}");
            return 2;
        }
    };
    if let Err(e) = session::read_settings() {
        eprintln!("{e}");
        return 2;
    }
    emptyhand_providers::set_saved_keys(|name| emptyhand_store::keys::get(&emptyhand_core::home::home(), name));
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    match args.command.as_deref() {
        Some("models") => cmd_models(&args),
        Some("eval") => cmd_eval(&args, &cwd),
        Some("sessions") => cmd_sessions(&args, &cwd),
        Some("trace") => cmd_trace(&args, &cwd),
        Some("trust") => cmd_trust(&args, &cwd),
        Some("skills") => cmd_skills(&cwd),
        Some("mcp") => cmd_mcp(&args),
        Some("acp") => emptyhand_control::acp::run(args.overrides.clone()),
        Some("web") => cmd_web(&args, &cwd),
        Some(cmd @ ("login" | "logout")) => cmd_login(&args, cmd == "login"),
        Some("status") => cmd_status(),
        _ => match args.task.clone().or(args.first.clone()) {
            Some(task) if args.task.is_some() => run_print(&task, &cwd, &args),
            first => {
                let mut overrides = args.overrides.clone();
                local_model(&mut overrides);
                emptyhand_tui::run(
                    &cwd,
                    emptyhand_tui::Start {
                        cont: args.cont,
                        resume: args.resume.clone(),
                        fork: args.fork,
                        first,
                        overrides,
                    },
                )
            }
        },
    }
}

/// `emptyhand web`: the interface in a browser window, served to this machine only. `--background` starts (or finds)
/// the server the desktop app uses and prints its address as JSON; `--daemon` is that server itself.
fn cmd_web(args: &Args, cwd: &Path) -> i32 {
    let flag = |f: &str| args.rest.iter().any(|a| a == f);
    if flag("--daemon") {
        return emptyhand_server::daemon::serve(cwd);
    }
    if flag("--background") {
        return match emptyhand_server::daemon::ensure(cwd) {
            Ok(v) => {
                println!("{}", emptyhand_api::py::dumps(&v, false));
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    let port = option(&args.rest, "--port").and_then(|p| p.parse::<u16>().ok()).unwrap_or(0);
    let (hub, server) = match emptyhand_server::serve(cwd, port) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("Could not listen on 127.0.0.1:{port} ({e}).");
            return 1;
        }
    };
    let url = emptyhand_server::address(&hub);
    if args.json || flag("--json") {
        println!("{}", emptyhand_api::py::dumps(&json!({"url": url, "version": emptyhand_server::VERSION}), false));
    } else {
        println!(
            "Emptyhand {} is at {url}\nIt answers this machine only, and only someone with this address. Ctrl-C stops it.",
            emptyhand_server::VERSION
        );
        if !flag("--no-open") {
            open_browser(&emptyhand_server::login_address(&hub));
        }
    }
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let _ = ctrlc::set_handler(move || {
        let _ = tx.send(());
    });
    let _ = rx.recv();
    server.shutdown();
    emptyhand_server::daemon::finish(&hub);
    0
}

fn open_browser(url: &str) {
    let mut cmd = if cfg!(windows) {
        let mut c = std::process::Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    let _ = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

fn option<'a>(rest: &'a [String], name: &str) -> Option<&'a str> {
    rest.iter()
        .position(|a| a == name)
        .and_then(|i| rest.get(i + 1))
        .map(String::as_str)
        .or_else(|| rest.iter().find_map(|a| a.strip_prefix(&format!("{name}="))))
}

// ---- OpenAI-compatible servers ------------------------------------------------------------------------------------ //

/// For `--provider openai-chat`: ask the server what it serves; pick the model when it serves one and none was named,
/// and take its context window when the server reports it. Says what it found on stderr.
fn detect(overrides: &mut Obj) -> Result<(), String> {
    let base = py::str_or_empty(overrides.get("api_base"));
    if base.is_empty() {
        return Err("--provider openai-chat needs --api-base (for example --api-base http://127.0.0.1:8080/v1 for llama-server, \
                    http://127.0.0.1:11434/v1 for Ollama)".into());
    }
    let key = overrides.get("api_key_env").and_then(Value::as_str).and_then(|e| emptyhand_providers::api_key(Some(e)));
    let named = overrides.get("model").and_then(Value::as_str).map(str::to_string);
    let Some(server) = compat::probe_for(&base, key.as_deref(), Duration::from_secs(5), named.as_deref()) else {
        if named.is_some() {
            return Ok(()); // a service without GET /models: go on with the model named
        }
        return Err(format!(
            "nothing at {base}/models said what it serves; start the server there, or name the model with --model"
        ));
    };
    let chosen = match named {
        Some(m) => server.models.iter().find(|s| s.id == m).cloned(),
        None => match server.models.as_slice() {
            [one] => {
                eprintln!("Using {} (the one model the {} server at {base} serves).", one.id, server.kind);
                overrides.insert("model".into(), json!(one.id));
                Some(one.clone())
            }
            [] => return Err(format!("the server at {base} lists no models; name one with --model")),
            many => {
                let ids: Vec<&str> = many.iter().map(|m| m.id.as_str()).collect();
                return Err(format!(
                    "the server at {base} serves {} models; name one with --model: {}",
                    ids.len(),
                    ids.join(", ")
                ));
            }
        },
    };
    if !overrides.contains_key("context_window")
        && let Some(w) = chosen.and_then(|m| m.context_window)
    {
        overrides.insert("context_window".into(), json!(w));
    }
    Ok(())
}

fn cmd_models(args: &Args) -> i32 {
    if args.rest.iter().any(|a| a == "--sync") {
        let url = option(&args.rest, "--catalog-url");
        let fetch = |u: &str| -> Result<Value, String> {
            let cancel = emptyhand_api::Cancel::default();
            let mut resp = emptyhand_providers::http::get(
                u,
                &[
                    ("Accept".into(), "application/json".into()),
                    ("User-Agent".into(), format!("emptyhand/{}", emptyhand_core::VERSION)),
                ],
                Duration::from_secs(15),
                &cancel,
            )
            .map_err(|e| e.to_string())?;
            if resp.status >= 300 {
                return Err(format!("HTTP Error {}: {}", resp.status, resp.reason));
            }
            let raw = resp.read_all().map_err(|e| e.to_string())?;
            serde_json::from_slice(&raw).map_err(|e| e.to_string())
        };
        return match session::models::sync_catalog(url, &fetch) {
            Ok(0) => {
                println!("Catalog sync is disabled (`model_catalog_url` is empty/null) or returned no entries.");
                0
            }
            Ok(n) => {
                println!("Synced {n} model entries into {}.", shown(&session::models::models_path()));
                0
            }
            Err(e) => {
                eprintln!("Could not sync model catalog: {e}");
                1
            }
        };
    }
    let Some(base) = option(&args.rest, "--api-base")
        .map(str::to_string)
        .or_else(|| args.overrides.get("api_base").and_then(Value::as_str).map(str::to_string))
    else {
        eprintln!("models needs --api-base URL (an OpenAI-compatible server, e.g. http://127.0.0.1:8080/v1)");
        return 2;
    };
    let key = option(&args.rest, "--api-key-env").and_then(|e| emptyhand_providers::api_key(Some(e)));
    match compat::probe(&base, key.as_deref(), Duration::from_secs(10)) {
        None => {
            eprintln!("nothing at {base}/models answered");
            1
        }
        Some(s) => {
            println!("{} server at {base}:", s.kind);
            for m in &s.models {
                let w = m
                    .context_window
                    .map(|w| format!("context {}", py::commas(w as i64)))
                    .unwrap_or_else(|| "context unknown".into());
                println!("  {}  ({w})", m.id);
            }
            0
        }
    }
}

// ---- sessions ----------------------------------------------------------------------------------------------------- //

fn cmd_sessions(args: &Args, cwd: &Path) -> i32 {
    // sessions [list|export|rm|import] [ID|DIR] [--all] [--limit N] [-o FILE] [--html] [-y] [--freehand DIR]
    let valued = ["--limit", "-o", "--output", "--freehand", "--why"];
    let mut words = Vec::new();
    let mut i = 0;
    while i < args.rest.len() {
        let a = &args.rest[i];
        if valued.contains(&a.as_str()) {
            i += 2;
            continue;
        }
        if !a.starts_with('-') {
            words.push(a.as_str());
        }
        i += 1;
    }
    let flag = |f: &[&str]| args.rest.iter().any(|a| f.contains(&a.as_str()));
    if words.first() == Some(&"mark") {
        // sessions mark ID pass|fail [--why TEXT]: the session's outcome, which `trace export` carries into its rows
        let (Some(id), Some(verdict)) = (words.get(1), words.get(2)) else {
            eprintln!("sessions mark ID pass|fail [--why TEXT]");
            return 2;
        };
        if !["pass", "fail"].contains(verdict) {
            eprintln!("sessions mark: the outcome is pass or fail, not {verdict:?}");
            return 2;
        }
        let Some(d) = session::find(id) else {
            eprintln!("No single session matches {id:?} (see `emptyhand sessions`).");
            return 1;
        };
        let why = option(&args.rest, "--why").unwrap_or_default();
        return match session::trajectory::set_outcome(&d, verdict, "person", why) {
            Ok(()) => {
                println!(
                    "Marked {} {verdict}.",
                    d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                );
                0
            }
            Err(e) => {
                eprintln!("cannot write the outcome: {e}");
                1
            }
        };
    }
    let (action, id) = match words.as_slice() {
        [] => ("list", None),
        [a] if ["list", "export", "rm", "import"].contains(a) => (*a, None),
        [a, id] if ["list", "export", "rm", "import"].contains(a) => (*a, Some(*id)),
        _ => {
            eprintln!("sessions: expected list, export ID, rm ID or import DIR");
            return 2;
        }
    };
    if action == "import" {
        let Some(src) = id else {
            eprintln!("sessions import needs a Freehand session directory (~/.freehand/sessions/<id>)");
            return 2;
        };
        return match session::import(Path::new(src)) {
            Ok(d) => {
                println!(
                    "Imported {} as {}.",
                    src,
                    d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                );
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    if action == "rm" || action == "export" {
        let found = id.and_then(session::find);
        let Some(d) = found else {
            eprintln!("No single session matches {:?} (see `emptyhand sessions`).", id.unwrap_or(""));
            return 1;
        };
        if action == "export" {
            if let Some(dest) = option(&args.rest, "--freehand") {
                return match session::export_dir(&d, Path::new(dest)) {
                    Ok(()) => {
                        println!("Exported to {dest}");
                        0
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        1
                    }
                };
            }
            let output = option(&args.rest, "-o").or_else(|| option(&args.rest, "--output"));
            let html = flag(&["--html"])
                || output.is_some_and(|o| {
                    let o = o.to_lowercase();
                    o.ends_with(".html") || o.ends_with(".htm")
                });
            let text = if html { session::export::export_html(&d) } else { session::export::export_markdown(&d, 60) };
            return match output {
                Some(o) => match std::fs::write(o, text) {
                    Ok(()) => {
                        println!("Exported to {o}");
                        0
                    }
                    Err(e) => {
                        eprintln!("could not write {o}: {e}");
                        1
                    }
                },
                None => {
                    println!("{text}");
                    0
                }
            };
        }
        if !flag(&["-y", "--yes"]) {
            let title = session::info(&d)
                .map(|i| py::str_or_empty(i.get("title")))
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| "untitled".into());
            eprint!(
                "Delete session {} ({title})? [y/N] ",
                d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            );
            let _ = std::io::stderr().flush();
            let mut answer = String::new();
            let _ = std::io::stdin().read_line(&mut answer);
            if answer.trim().to_lowercase() != "y" {
                return 1;
            }
        }
        let _ = std::fs::remove_dir_all(emptyhand_core::calltrace::trace_dir(&d));
        return match std::fs::remove_dir_all(&d) {
            Ok(()) => {
                println!("Deleted {}", d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                0
            }
            Err(e) => {
                eprintln!("Could not delete {}: {e}", shown(&d));
                1
            }
        };
    }
    let all = flag(&["--all"]);
    let limit = option(&args.rest, "--limit").and_then(|n| n.parse::<usize>().ok()).unwrap_or(30);
    // From the index (checked against each session's files), or from the files when the store cannot be read.
    let indexed = if std::env::var_os("EMPTYHAND_NO_STORE").is_some() {
        None
    } else {
        emptyhand_store::list(&emptyhand_core::home::home()).ok()
    };
    let mut rows: Vec<Obj> = match indexed {
        Some(entries) => entries
            .into_iter()
            .map(|e| {
                json!({"id": e.id, "cwd": e.cwd, "title": e.title, "updated": e.updated,
            "meta": {"model_calls": e.model_calls, "input_tokens": e.input_tokens}})
                .as_object()
                .cloned()
                .unwrap_or_default()
            })
            .collect(),
        None => session::all_sessions(),
    };
    if !all {
        let here = shown(cwd);
        rows.retain(|r| r.get("cwd").and_then(Value::as_str) == Some(here.as_str()));
    }
    for r in rows.iter().take(limit) {
        let m = r.get("meta").and_then(Value::as_object).cloned().unwrap_or_default();
        let updated = r.get("updated").and_then(Value::as_f64).unwrap_or(0.0);
        let when = jiff::Timestamp::from_millisecond((updated * 1000.0) as i64)
            .ok()
            .map(|t| t.to_zoned_datetime(jiff::tz::TimeZone::system()).strftime("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_default();
        let calls = m.get("model_calls").and_then(py::int_of).unwrap_or(0);
        let tokens = m.get("input_tokens").and_then(py::float_of).unwrap_or(0.0) / 1e6;
        let title = py::str_or_empty(r.get("title"));
        let title = if title.is_empty() { "(untitled)".to_string() } else { py::take_chars(&title, 60).to_string() };
        let place = if all { format!("  {}", py::str_of(r.get("cwd"))) } else { String::new() };
        println!("{}  {when}  {calls:>4} calls  {tokens:>6.2}M in  {title}{place}", py::str_of(r.get("id")));
    }
    if rows.is_empty() {
        println!("{}", if all { "No sessions yet." } else { "No sessions here yet." });
    }
    0
}

/// Every credential Emptyhand could use, without showing any of them.
fn cmd_status() -> i32 {
    let signed: Vec<String> = session::auth::registered().iter().filter_map(|s| s.status()).collect();
    if signed.is_empty() {
        println!("Not signed in (no sign-in is available in this build; API keys and local models work).");
    }
    for line in signed {
        println!("{line}");
    }
    let home = emptyhand_core::home::home();
    let saved = emptyhand_store::keys::names(&home);
    let mut names: Vec<String> = session::services::SERVICES
        .iter()
        .filter_map(|s| s.api_key_env.map(str::to_string))
        .chain(saved.iter().cloned())
        .collect();
    names.sort();
    names.dedup();
    let mut found = 0;
    for name in &names {
        let env = std::env::var_os(name).is_some_and(|v| !v.is_empty());
        if env || saved.contains(name) {
            println!("API key {name}: {}", if env { "environment" } else { "saved" });
            found += 1;
        }
    }
    if found == 0 {
        println!("No API keys (`emptyhand login openai`, `emptyhand login anthropic`, or the environment).");
    }
    let settings = session::load_settings();
    println!(
        "Provider of new sessions: {}{}",
        settings
            .get("provider")
            .filter(|p| py::truthy(Some(p)))
            .map_or_else(|| emptyhand_api::RESPONSES.to_string(), |p| py::str_of(Some(p))),
        if session::services::gateway().is_some() { " (through the gateway in config.json)" } else { "" }
    );
    0
}

const GOOGLE_SERVICES: &[&str] = &["vertex", "vertex-claude"];

/// A key typed without echo, or the first line of a pipe; never an argument, which the shell would record.
fn read_secret(prompt: &str) -> Option<String> {
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() {
        return rpassword::prompt_password(prompt).ok().map(|s| s.trim().to_string());
    }
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).ok()?;
    Some(line.trim().to_string())
}

/// A line typed at a terminal, or `offered` when nothing is typed or nobody is there to type it.
fn read_line(prompt: &str, offered: &str) -> String {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        return offered.to_string();
    }
    if offered.is_empty() {
        eprint!("{prompt}: ")
    } else {
        eprint!("{prompt} [{offered}]: ")
    }
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    let t = line.trim();
    if t.is_empty() { offered.to_string() } else { t.to_string() }
}

/// The places a service's address leaves open, from the flags or typed at a terminal; None (said why) when one is
/// missing or malformed.
fn ask_places(rest: &[String], service: &str, label: &str) -> Option<Obj> {
    let mut places = Obj::new();
    for (place, offered) in session::services::service_places(service) {
        let given = option(rest, &format!("--{place}"))
            .map(str::to_string)
            .unwrap_or_else(|| read_line(&format!("{label} {place}"), &offered));
        let value = given.trim().to_string();
        if let Some(problem) = session::services::place_problem(&place, &value) {
            eprintln!("{problem}{}", if value.is_empty() { format!(" Pass --{place}.") } else { String::new() });
            return None;
        }
        places.insert(place, json!(value));
    }
    Some(places)
}

/// `login`/`logout`: a saved API key for a service (or under `--key-env NAME`), a Vertex AI project, or a sign-in
/// (none ships).
fn cmd_login(args: &Args, login: bool) -> i32 {
    let rest = &args.rest;
    let valued = ["--key-env", "--region", "--resource", "--project", "--deployment", "--port"];
    let mut service: Option<&str> = None;
    let mut i = 0;
    while i < rest.len() {
        if valued.contains(&rest[i].as_str()) {
            i += 2;
            continue;
        }
        if !rest[i].starts_with('-') && service.is_none() {
            service = Some(rest[i].as_str());
        }
        i += 1;
    }
    let key_env = option(rest, "--key-env");
    let default = rest.iter().any(|a| a == "--default");
    let home = emptyhand_core::home::home();
    let target: Option<(String, Option<&'static str>, String)> = match (key_env, service) {
        (Some(k), _) => Some((k.to_string(), None, k.to_string())),
        (None, Some(s)) => session::services::service(s)
            .and_then(|svc| svc.api_key_env.map(|e| (svc.label.to_string(), Some(svc.provider), e.to_string()))),
        _ => None,
    };
    if !login {
        return match target {
            Some((label, _, name)) => {
                match emptyhand_store::keys::remove(&home, &name) {
                    Ok(true) => println!("Removed the saved {label} API key."),
                    Ok(false) => println!("No {label} API key is saved."),
                    Err(e) => {
                        eprintln!("{e}");
                        return 1;
                    }
                }
                0
            }
            None => match session::auth::find(service) {
                Some(s) => match s.logout() {
                    Ok(line) => {
                        println!("{line}");
                        0
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        1
                    }
                },
                None => {
                    println!("Not signed in.");
                    0
                }
            },
        };
    }
    if let Some(s) = service.filter(|s| GOOGLE_SERVICES.contains(s) && key_env.is_none()) {
        let svc = session::services::service(s).expect("google service");
        let Some(places) = ask_places(rest, s, svc.label) else { return 1 };
        let extra = match session::services::service_settings(s, &places, None) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        };
        let dropped = match session::services::set_default_provider(svc.provider, &extra) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        };
        println!(
            "New sessions use {} in the project {}{}",
            svc.label,
            py::str_of(places.get("project")),
            if dropped.is_empty() {
                ".".to_string()
            } else {
                format!(
                    " (removed the previous provider's {} from {}).",
                    dropped.join(", "),
                    shown(&session::settings_path())
                )
            }
        );
        if std::env::var_os("GOOGLE_OAUTH_ACCESS_TOKEN").is_none() {
            eprintln!(
                "Requests are signed with GOOGLE_OAUTH_ACCESS_TOKEN: set it from `gcloud auth print-access-token`."
            );
        }
        return 0;
    }
    let Some((label, provider, name)) = target else {
        return match session::auth::find(service) {
            Some(s) => match s.login() {
                Ok(line) => {
                    println!("{line}");
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            },
            None => {
                eprintln!("{}", session::auth::unavailable(service));
                2
            }
        };
    };
    let preset = if key_env.is_some() { None } else { service.and_then(session::services::service) };
    let places = if key_env.is_some() { Some(Obj::new()) } else { ask_places(rest, service.unwrap_or(""), &label) };
    let Some(places) = places else { return 1 };
    let model = preset.filter(|p| p.deployment).map(|p| {
        option(rest, "--deployment")
            .map(str::to_string)
            .unwrap_or_else(|| read_line(&format!("{label} deployment name"), p.model.unwrap_or("")))
            .trim()
            .to_string()
    });
    let Some(key) = read_secret(&format!("{label} API key (not shown): ")) else { return 1 };
    if key.is_empty() {
        eprintln!("No key given; nothing was saved.");
        return 1;
    }
    let others = session::services::SERVICES
        .iter()
        .filter_map(|s| s.api_key_env)
        .any(|e| emptyhand_providers::api_key(Some(e)).is_some());
    if let Err(e) = emptyhand_store::keys::save(&home, &name, &key) {
        eprintln!("{e}");
        return 1;
    }
    println!(
        "Saved, sealed with the store key, in {} (only your account can read it). It is used when {name} is not set \
              in the environment.",
        shown(&emptyhand_store::keys::path(&home))
    );
    let Some(provider) = provider else {
        println!("Name it in the settings that use it: \"api_key_env\": \"{name}\".");
        return 0;
    };
    let svc_name = service.unwrap_or("");
    let extra = match session::services::service_settings(svc_name, &places, model.as_deref()) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let settings = session::load_settings();
    let current = settings
        .get("provider")
        .filter(|p| py::truthy(Some(p)))
        .map_or_else(|| emptyhand_api::RESPONSES.to_string(), |p| py::str_of(Some(p)));
    let same_service =
        current == provider && extra.iter().filter(|(k, _)| *k != "model").all(|(k, v)| settings.get(k) == Some(v));
    if default || (!same_service && !others) {
        match session::services::set_default_provider(provider, &extra) {
            Ok(dropped) => println!(
                "New sessions use {label}{}",
                if dropped.is_empty() {
                    ".".to_string()
                } else {
                    format!(
                        " (removed the previous provider's {} from {}).",
                        dropped.join(", "),
                        shown(&session::settings_path())
                    )
                }
            ),
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        }
    } else if !same_service {
        let mut flags = format!("--provider {provider}");
        if let Some(b) = extra.get("api_base") {
            flags.push_str(&format!(" --api-base {} --api-key-env {name}", py::str_of(Some(b))));
        }
        if preset.is_some_and(|p| p.deployment) {
            flags.push_str(&format!(" --model {}", py::str_of(extra.get("model"))));
        }
        println!("Use it with `emptyhand {flags}`, or make it the default: `emptyhand login {svc_name} --default`.");
    }
    0
}

/// The person's MCP servers: list, add, remove; and what the model runs from bash: tools, call.
fn cmd_mcp(args: &Args) -> i32 {
    use emptyhand_control::mcp;
    let rest = &args.rest;
    let dash = rest.iter().position(|a| a == "--");
    let (head, argv) = match dash {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (&rest[..], &rest[rest.len()..]),
    };
    if head.iter().any(|a| a == "--help" || a == "-h") {
        // The `mcp` lines of the usage, rather than reading the flag as a server's name.
        for line in USAGE.lines().filter(|l| l.trim_start().starts_with("mcp")) {
            println!("{}", line.trim_start());
        }
        return 0;
    }
    let valued = ["--env", "--header", "--url", "--timeout"];
    let (mut words, mut env, mut header, mut url, mut timeout) = (Vec::new(), Vec::new(), Vec::new(), None, None);
    let mut i = 0;
    while i < head.len() {
        let a = head[i].as_str();
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if valued.contains(&f) => (f, Some(v.to_string())),
            _ => (a, None),
        };
        if valued.contains(&flag) {
            let v = inline.or_else(|| head.get(i + 1).cloned());
            i += if head[i].contains('=') { 1 } else { 2 };
            let Some(v) = v else {
                eprintln!("{flag} needs a value");
                return 2;
            };
            match flag {
                "--env" => env.push(v),
                "--header" => header.push(v),
                "--url" => url = Some(v),
                _ => timeout = v.parse::<f64>().ok(),
            }
            continue;
        }
        if !a.starts_with("--") || a == "-" {
            words.push(a.to_string());
        }
        i += 1;
    }
    let flag = |f: &str| head.iter().any(|a| a == f);
    let action = words.first().cloned().unwrap_or_else(|| "list".into());
    let server = words.get(1).cloned().unwrap_or_default();
    let settings = match session::read_settings() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let raw = settings.get("mcp_servers").and_then(Value::as_object).cloned().unwrap_or_default();
    let mut known = mcp::servers(&settings);
    if action == "__acp_worker" {
        return emptyhand_control::acp_mcp::worker();
    }
    if matches!(action.as_str(), "list" | "tools" | "call")
        && let Some(sdir) = std::env::var_os("EMPTYHAND_SESSION")
    {
        // inside a session an ACP client opened: its own servers too
        match emptyhand_control::acp_mcp::servers(&settings, Path::new(&sdir)) {
            Ok(k) => known = k,
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        }
    }
    match action.as_str() {
        "list" => {
            for (name, spec) in &known {
                let tag = if py::truthy(spec.get("persistent")) { " (persistent)" } else { "" };
                let label = if spec.get("_acp_socket").is_some() {
                    "ACP session server".to_string()
                } else {
                    mcp::describe(spec)
                };
                println!("{name}  {label}{tag}");
            }
            if known.is_empty() {
                println!(
                    "No MCP servers. Add one with `emptyhand mcp add NAME -- COMMAND [ARGS...]` or `emptyhand mcp add NAME --url URL`."
                );
            }
            return 0;
        }
        "add" => {
            let mut pairs = Vec::new();
            for items in [&env, &header] {
                if let Some(bad) = items.iter().find(|x| !x.contains('=')) {
                    eprintln!("'{bad}' is not NAME=VALUE.");
                    return 2;
                }
                pairs.push(
                    items
                        .iter()
                        .filter_map(|x| x.split_once('='))
                        .map(|(k, v)| (k.to_string(), json!(v)))
                        .collect::<Obj>(),
                );
            }
            let ok_name = server.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
                && server.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
            if !ok_name {
                eprintln!("A server's name is letters, digits, `_`, `.` and `-`.");
                return 2;
            }
            if url.is_some() == !argv.is_empty() {
                eprintln!("Give either --url URL or, after `--`, the command that starts the server.");
                return 2;
            }
            let mut spec = Obj::new();
            if let Some(u) = &url {
                spec.insert("url".into(), json!(u));
                if !pairs[1].is_empty() {
                    spec.insert("headers".into(), Value::Object(pairs[1].clone()));
                }
            } else {
                spec.insert("command".into(), json!(argv[0]));
                spec.insert("args".into(), json!(argv[1..]));
                if !pairs[0].is_empty() {
                    spec.insert("env".into(), Value::Object(pairs[0].clone()));
                }
                if flag("--persistent") {
                    spec.insert("persistent".into(), json!(true));
                }
            }
            let mut all = raw.clone();
            all.insert(server.clone(), Value::Object(spec.clone()));
            if let Err(e) = session::services::save_setting("mcp_servers", Value::Object(all)) {
                eprintln!("{e}");
                return 1;
            }
            println!(
                "Added {server}: {}\nNew sessions are told about it; `emptyhand mcp tools {server}` checks that it answers.",
                mcp::describe(&Value::Object(spec))
            );
            return 0;
        }
        "remove" => {
            if !raw.contains_key(&server) {
                eprintln!("No MCP server is called '{server}'.");
                return 1;
            }
            let kept: Obj = raw.into_iter().filter(|(k, _)| *k != server).collect();
            if let Err(e) = session::services::save_setting("mcp_servers", Value::Object(kept)) {
                eprintln!("{e}");
                return 1;
            }
            println!("Removed {server}.");
            return 0;
        }
        _ => {}
    }
    let Some(spec) = known.get(&server) else {
        let names: Vec<&String> = known.keys().collect();
        eprintln!(
            "No MCP server is called '{server}'{}",
            if names.is_empty() {
                "; none is set up (`emptyhand mcp add`).".to_string()
            } else {
                format!("; there are: {}.", names.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "))
            }
        );
        return 2;
    };
    if action == "_daemon" {
        #[cfg(unix)]
        return mcp::persistent::serve_daemon(&server, spec, mcp::DAEMON_IDLE_S);
        #[cfg(not(unix))]
        return 1;
    }
    let tool = words.get(2).cloned();
    let mut arguments = json!({});
    if action == "call" {
        let given = words.get(3).cloned().unwrap_or_default();
        let text = if given == "-" {
            let mut s = String::new();
            let _ = std::io::stdin().read_to_string(&mut s);
            s
        } else {
            given
        };
        match emptyhand_api::pyjson::loads(if text.trim().is_empty() { "{}" } else { &text }) {
            Ok(v @ Value::Object(_)) => arguments = v,
            Ok(_) => {
                eprintln!("The arguments must be a JSON object, e.g. '{{\"path\": \"README.md\"}}'.");
                eprintln!("{}", tools_hint(&server));
                return 2;
            }
            Err(e) => {
                eprintln!("The arguments are not valid JSON ({e}).");
                eprintln!("{}", tools_hint(&server));
                return 2;
            }
        }
    }
    let t = timeout.unwrap_or(mcp::TIMEOUT_S);
    let result = (|| -> Result<i32, mcp::McpError> {
        let mut client = mcp::open_client(&server, spec, t)?;
        if action == "call" {
            let name = tool.as_deref().unwrap_or("");
            let r = match client.call(name, &arguments) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("{server}: {e}");
                    eprintln!("{}", call_help(&mut client, &server, name));
                    return Ok(1);
                }
            };
            println!("{}", mcp::result_text(&r, None));
            if py::truthy(r.get("isError")) {
                eprintln!("{}", call_help(&mut client, &server, name));
                return Ok(1);
            }
            return Ok(0);
        }
        let tools = client.tools()?;
        if let Some(name) = &tool {
            let Some(found) = tools.iter().find(|t| t.get("name").and_then(Value::as_str) == Some(name.as_str()))
            else {
                let names: Vec<String> = tools.iter().map(|t| py::str_of(t.get("name"))).collect();
                eprintln!("{server} has no tool '{name}'; it has: {}.", names.join(", "));
                return Ok(1);
            };
            if flag("--json") {
                println!("{}", mcp::indent1(found));
                return Ok(0);
            }
            println!(
                "{}\n{}\n\nInput schema:\n{}",
                py::str_of(found.get("name")),
                py::str_or_empty(found.get("description")).trim(),
                mcp::indent1(found.get("inputSchema").filter(|v| py::truthy(Some(v))).unwrap_or(&json!({})))
            );
        } else if flag("--json") {
            println!("{}", mcp::indent1(&Value::Array(tools)));
        } else {
            for t in &tools {
                let desc = py::str_or_empty(t.get("description"));
                let first = desc.trim().lines().next().unwrap_or("");
                println!("{}  {}", py::str_of(t.get("name")), py::take_chars(first, 160));
            }
            if tools.is_empty() {
                println!("{server} offers no tools.");
            }
        }
        Ok(0)
    })();
    match result {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{server}: {e}");
            if action == "call" {
                eprintln!("{}", tools_hint(&server));
            }
            1
        }
    }
}

/// After a failed call: the tool's arguments and a call to copy, or (an unknown tool) the nearest names the server has.
/// Ends with `tools_hint`, the line a small model follows.
fn call_help(client: &mut emptyhand_control::mcp::Connection, server: &str, tool: &str) -> String {
    use emptyhand_control::mcp_tools::{example, signature};
    let me = session::own_command();
    let mut lines = Vec::new();
    if let Ok(tools) = client.tools() {
        match tools.iter().find(|t| t.get("name").and_then(Value::as_str) == Some(tool)) {
            Some(t) => {
                let ex = py::dumps(&example(t.get("inputSchema")), false);
                lines.push(format!("{tool} takes: {}", signature(t.get("inputSchema"))));
                lines.push(format!("For example: {me} mcp call {server} {tool} '{ex}'"));
            }
            None => {
                let mut names: Vec<String> = tools.iter().map(|t| py::str_of(t.get("name"))).collect();
                let key = tool.to_lowercase();
                names.sort_by_key(|n| std::cmp::Reverse(common_run(&n.to_lowercase(), &key)));
                lines.push(format!(
                    "{server} has no tool {tool}. Nearest: {}",
                    names.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
                ));
            }
        }
    }
    lines.push(tools_hint(server));
    lines.join("\n")
}

/// The longest run of characters two names share: enough to put `convert` next to `doc_convert`.
fn common_run(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut best = 0;
    let mut prev = vec![0usize; b.len() + 1];
    for x in &a {
        let mut cur = vec![0usize; b.len() + 1];
        for (j, y) in b.iter().enumerate() {
            if x == y {
                cur[j + 1] = prev[j] + 1;
                best = best.max(cur[j + 1]);
            }
        }
        prev = cur;
    }
    best
}

/// The last line of a failed call: where the tools and their arguments are. A small model follows the last line of an
/// error far more reliably than a note at the start of its session.
fn tools_hint(server: &str) -> String {
    format!("See the tools and their JSON arguments: {} mcp tools {server} [TOOL]", session::own_command())
}

/// The skills a session started here would be told about, and where they are looked for.
fn cmd_skills(cwd: &Path) -> i32 {
    let trusted = session::trust(cwd) == Some(true);
    let found = session::skills(cwd, trusted);
    for s in &found {
        println!(
            "{}  {}\n    {}",
            py::str_of(s.get("name")),
            py::take_chars(&py::str_of(s.get("description")), 100),
            py::str_of(s.get("path"))
        );
    }
    if found.is_empty() {
        println!("No skills. A skill is a directory with a SKILL.md that opens with `name:` and `description:`, in:");
        for d in session::skill_dirs(cwd, trusted) {
            println!("  {}", shown(&d));
        }
    }
    if !trusted {
        println!("This folder is not trusted, so its own skills are left out.");
    }
    0
}

fn pick(id: Option<&str>, cwd: &Path) -> Option<PathBuf> {
    match id {
        Some(p) => session::find(p),
        None => session::for_cwd(cwd).first().and_then(|s| s.get("path").and_then(Value::as_str)).map(PathBuf::from),
    }
}

fn cmd_trace(args: &Args, cwd: &Path) -> i32 {
    if args.rest.first().map(String::as_str) == Some("export") {
        return cmd_trace_export(&args.rest[1..], cwd);
    }
    let id = args
        .rest
        .iter()
        .find(|a| !a.starts_with('-') && option(&args.rest, "--request") != Some(a.as_str()))
        .map(String::as_str);
    let Some(d) = pick(id, cwd) else {
        eprintln!("No single session matches.");
        return 2;
    };
    let reader = emptyhand_core::calltrace::Reader::open(&emptyhand_core::calltrace::trace_dir(&d));
    if let Some(n) = option(&args.rest, "--request").and_then(|n| n.parse::<u64>().ok()) {
        return match reader.body(n) {
            Some(b) => {
                println!("{}", serde_json::to_string_pretty(&b).unwrap_or_default());
                0
            }
            None => {
                eprintln!("No request {n} in this session's trace.");
                1
            }
        };
    }
    let verify = args.rest.iter().any(|a| a == "--verify");
    let mut bad = 0;
    for (n, (rec, _)) in &reader.requests {
        let ok = !verify || reader.check(*n);
        bad += usize::from(!ok);
        println!(
            "{n:>4}  turn {:>3}  {:>4} items  {:>9} bytes{}",
            py::str_of(rec.get("turn")),
            py::str_of(rec.get("items")),
            py::str_of(rec.get("bytes")),
            if verify { if ok { "  ok" } else { "  MISMATCH" } } else { "" }
        );
    }
    if bad > 0 { 1 } else { 0 }
}

/// `trace export`: the training rows of the sessions named (or the latest here, every session here with `--here`,
/// every session with `--all`), one JSON object per line.
fn cmd_trace_export(rest: &[String], cwd: &Path) -> i32 {
    let out_path = option(rest, "-o").or_else(|| option(rest, "--out"));
    let ids: Vec<&str> =
        rest.iter().map(String::as_str).filter(|a| !a.starts_with('-') && Some(*a) != out_path).collect();
    let dirs: Vec<PathBuf> = if rest.iter().any(|a| a == "--all") {
        session::all_sessions()
            .iter()
            .filter_map(|s| s.get("path").and_then(Value::as_str))
            .map(PathBuf::from)
            .collect()
    } else if rest.iter().any(|a| a == "--here") {
        session::for_cwd(cwd).iter().filter_map(|s| s.get("path").and_then(Value::as_str)).map(PathBuf::from).collect()
    } else if ids.is_empty() {
        pick(None, cwd).into_iter().collect()
    } else {
        let mut found = Vec::new();
        for id in &ids {
            match session::find(id) {
                Some(d) => found.push(d),
                None => {
                    eprintln!("No single session matches {id}.");
                    return 2;
                }
            }
        }
        found
    };
    if dirs.is_empty() {
        eprintln!("No session to export.");
        return 2;
    }
    let mut text = String::new();
    let mut n = 0;
    for d in &dirs {
        for row in session::trajectory::rows(d) {
            text.push_str(&py::dumps(&row, false));
            text.push('\n');
            n += 1;
        }
    }
    match out_path {
        Some(p) => {
            if let Err(e) = std::fs::write(p, &text) {
                eprintln!("could not write {p}: {e}");
                return 1;
            }
            eprintln!("{n} rows from {} sessions written to {p}", dirs.len());
        }
        None => print!("{text}"),
    }
    0
}

fn cmd_trust(args: &Args, cwd: &Path) -> i32 {
    let trusted = !args.rest.iter().any(|a| a == "--no");
    match session::set_trust(cwd, trusted) {
        Ok(()) => {
            println!(
                "{} {}: its AGENTS.md and project skills are {}. Either way, commands run with your permissions: \
                      Emptyhand has no sandbox.",
                if trusted { "Trusted" } else { "Not trusted" },
                session::project_key(cwd),
                if trusted { "loaded" } else { "left out" }
            );
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

// ---- headless ----------------------------------------------------------------------------------------------------- //

fn emit(obj: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", py::dumps(obj, false));
    let _ = out.flush();
}

/// `-p --json`: one JSON object per line on stdout for what the agent does (upstream's JsonEvents).
fn json_observer() -> emptyhand_core::agent::Observer {
    Box::new(|kind: &str, data: &Obj| {
        let mut ev = Obj::new();
        match kind {
            "stream" => {
                let name = match data.get("event").and_then(Value::as_str) {
                    Some("response.output_text.delta") => "text",
                    Some("response.reasoning_summary_text.delta") => "reasoning",
                    _ => return,
                };
                ev.insert("type".into(), json!(name));
                ev.insert("delta".into(), data.get("data").and_then(|d| d.get("delta")).cloned().unwrap_or(json!("")));
            }
            "model_call" => {
                ev.insert("type".into(), json!("model_call"));
                ev.insert("turn".into(), data.get("turn").cloned().unwrap_or(Value::Null));
            }
            "tool_start" => {
                ev.insert("type".into(), json!("tool_start"));
                ev.insert("name".into(), data.get("name").cloned().unwrap_or(Value::Null));
                ev.insert("args".into(), data.get("args").cloned().unwrap_or(Value::Null));
            }
            "tool_end" => {
                ev.insert("type".into(), json!("tool_end"));
                ev.insert("name".into(), data.get("name").cloned().unwrap_or(Value::Null));
                ev.insert("result".into(), json!(py::str_of(data.get("result"))));
            }
            "transcript_edit" => {
                ev.insert("type".into(), json!("context_edit"));
                ev.extend(data.clone());
            }
            "retry" | "transport_fallback" | "compaction_start" | "compaction" | "compaction_failed" => {
                ev.insert("type".into(), json!(kind));
                ev.extend(data.clone());
            }
            _ => return,
        }
        emit(&Value::Object(ev));
    })
}

/// The plain headless display on stderr: the reply as it streams, each command as it starts, retries.
fn text_observer() -> emptyhand_core::agent::Observer {
    let mut at_line_start = true;
    Box::new(move |kind: &str, data: &Obj| {
        let mut err = std::io::stderr().lock();
        match kind {
            "stream" if data.get("event").and_then(Value::as_str) == Some("response.output_text.delta") => {
                let d = py::str_or_empty(data.get("data").and_then(|d| d.get("delta")));
                let _ = write!(err, "{d}");
                at_line_start = d.ends_with('\n');
            }
            "tool_start" => {
                if !at_line_start {
                    let _ = writeln!(err);
                }
                let args = data.get("args").cloned().unwrap_or(json!({}));
                let what = args
                    .get("description")
                    .filter(|d| py::truthy(Some(d)))
                    .or(args.get("command"))
                    .map(|v| py::str_of(Some(v)))
                    .unwrap_or_default();
                let _ = writeln!(err, "• {what}");
                at_line_start = true;
            }
            "retry" => {
                let _ = writeln!(err, "  (retrying: {})", py::str_of(data.get("reason")));
                at_line_start = true;
            }
            "compaction" | "compaction_failed" => {
                let _ = writeln!(err, "  ({kind})");
                at_line_start = true;
            }
            "transcript_edit" => {
                let _ = writeln!(
                    err,
                    "  (the model edited its context: {} -> {} items)",
                    py::str_of(data.get("before")),
                    py::str_of(data.get("after"))
                );
                at_line_start = true;
            }
            _ => {}
        }
        let _ = err.flush();
    })
}

/// A `.gguf` model with no provider named goes to the in-process engine when this binary links one; the engine's
/// profile fills in what the config leaves open (its context window and reply budget).
fn local_model(overrides: &mut Obj) {
    let model = py::str_or_empty(overrides.get("model"));
    let registered = emptyhand_providers::registered();
    if model.to_lowercase().ends_with(".gguf") && !overrides.contains_key("provider") && registered.contains(&"mylodon")
    {
        overrides.insert("provider".into(), json!("mylodon"));
    }
    if overrides.get("provider").and_then(Value::as_str) == Some("mylodon")
        && let Some(p) = emptyhand_eval::profile(&model)
    {
        overrides.entry("context_window").or_insert(json!(p.context_window));
        overrides.entry("max_output_tokens").or_insert(json!(p.max_output_tokens));
    }
}

fn cmd_eval(args: &Args, cwd: &Path) -> i32 {
    let mut overrides = args.overrides.clone();
    local_model(&mut overrides);
    if overrides.get("provider").and_then(Value::as_str) == Some(emptyhand_api::CHAT)
        && let Err(e) = detect(&mut overrides)
    {
        eprintln!("{e}");
        return 2;
    }
    let base = match session::new_config(cwd, false, &overrides) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if let Some(problem) = session::credentials_problem(&base) {
        eprintln!("{problem}");
        return 2;
    }
    let only: Vec<String> =
        option(&args.rest, "--only").map(|o| o.split(',').map(|s| s.trim().to_string()).collect()).unwrap_or_default();
    let model = py::str_of(base.get("model"));
    let via = match base.get("provider").and_then(Value::as_str) {
        Some("mylodon") => "Mylodon, in process".to_string(),
        Some(p) => format!("{p} at {}", py::str_or_empty(base.get("api_base"))),
        None => "openai-responses".into(),
    };
    let root = emptyhand_eval::default_root();
    eprintln!(
        "Conformance suite: {model} via {via} ({} checks; sessions under {})",
        if only.is_empty() { emptyhand_eval::CHECKS.len() } else { only.len() },
        shown(&root)
    );
    let verdicts = emptyhand_eval::run_suite(&base, &only, &root, |v| {
        eprintln!(
            "  {:<22} {}  ({} turns, {:.1} s){}",
            v.check,
            if v.passed { "pass" } else { "FAIL" },
            v.turns,
            v.seconds,
            if v.why.is_empty() { String::new() } else { format!("  {}", v.why) }
        );
    });
    let table = emptyhand_eval::table(&model, &via, &verdicts);
    println!("{table}");
    if let Some(out) = option(&args.rest, "--out")
        && let Err(e) = std::fs::write(out, &table)
    {
        eprintln!("could not write {out}: {e}");
    }
    if verdicts.iter().all(|v| v.passed) { 0 } else { 1 }
}

fn run_print(task: &str, cwd: &Path, args: &Args) -> i32 {
    let mut task = task.to_string();
    if task.trim() == "-" {
        let mut s = String::new();
        let _ = std::io::stdin().read_to_string(&mut s);
        task = s;
    }
    if task.trim().is_empty() {
        eprintln!("No task: give it after -p, or use `-p -` and write it to standard input.");
        return 2;
    }
    let mut overrides = args.overrides.clone();
    let mut existing: Option<PathBuf> = None;
    if let Some(r) = args.resume.as_deref().filter(|r| !r.is_empty()) {
        match session::find(r) {
            Some(d) => existing = Some(d),
            None => {
                eprintln!("No single session matches {r:?} (see `emptyhand sessions --all`).");
                return 2;
            }
        }
    } else if args.cont || args.resume.is_some() {
        match pick(None, cwd) {
            Some(d) => existing = Some(d),
            None => eprintln!("No earlier session in this directory; starting a new one."),
        }
    }
    if args.fork
        && let Some(src) = existing.clone()
    {
        match session::fork(&src, None, None, None) {
            Ok(d) => {
                eprintln!(
                    "Forked {} into {}.",
                    src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                );
                existing = Some(d);
            }
            Err(e) => {
                eprintln!("Could not fork the session: {e}");
                return 2;
            }
        }
    }
    let d = match existing {
        Some(d) => {
            let bound: Vec<&str> =
                ["provider", "api_base", "api_key_env"].into_iter().filter(|k| overrides.contains_key(*k)).collect();
            if !bound.is_empty() {
                let flags: Vec<String> = bound.iter().map(|k| format!("--{}", k.replace('_', "-"))).collect();
                eprintln!("Ignored for a resumed session: {}.", flags.join(", "));
                for k in bound {
                    overrides.shift_remove(k);
                }
            }
            return run_headless(&d, args.json, Some(task.trim()), &overrides);
        }
        None => {
            local_model(&mut overrides);
            if overrides.get("provider").and_then(Value::as_str) == Some(emptyhand_api::CHAT)
                && let Err(e) = detect(&mut overrides)
            {
                eprintln!("{e}");
                return 2;
            }
            let trusted = session::trust(cwd) == Some(true);
            if !trusted
                && (!session::project_files(cwd).is_empty()
                    || session::skills(cwd, true).len() != session::skills(cwd, false).len())
            {
                // Nobody is asked here, so without this line the project's instructions would just quietly be missing.
                eprintln!("{}", session::UNTRUSTED_HEADLESS);
            }
            // A tools-only session gets its tools as tools, so its first message names no servers to reach from bash.
            let no_servers: &[String] = &[];
            // Tools-only and hybrid sessions get the MCP tools as tools: no note, no index.
            let only = session::tools_only(&overrides) || session::mcp_native(&overrides);
            let names = only.then_some(no_servers);
            let index = if only { None } else { emptyhand_control::mcp_tools::settings_index() };
            let task_md =
                format!("{}{}\n", session::context_block_indexed(cwd, trusted, names, index.as_deref()), task.trim());
            let d = match session::create_with(cwd, false, &overrides, Some(trusted), true, &[("task.md", &task_md)]) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("{e}");
                    return 2;
                }
            };
            let mut probe = Agent::new(&d);
            probe.load_config();
            if let Some(problem) = session::credentials_problem(&probe.cfg) {
                drop(probe);
                let _ = std::fs::remove_dir_all(&d);
                let _ = std::fs::remove_dir_all(emptyhand_core::calltrace::trace_dir(&d));
                eprintln!("{problem}");
                if args.json {
                    emit(&json!({"type": "result", "status": "error", "summary": problem}));
                }
                return 2;
            }
            d
        }
    };
    run_headless(&d, args.json, None, &Obj::new())
}

/// Run a session without the interface: a new one works on its task.md; with `message` an earlier one gets that as
/// its next message and ends when the model replies.
fn run_headless(d: &Path, as_json: bool, message: Option<&str>, overrides: &Obj) -> i32 {
    let mut agent = Agent::new(d);
    agent.io.log_to_stderr = false;
    for line in emptyhand_control::mcp_tools::attach(&mut agent, d) {
        eprintln!("{line}");
    }
    let workdir = agent
        .cfg
        .get("workdir")
        .filter(|w| py::truthy(Some(w)))
        .map(|w| PathBuf::from(py::str_of(Some(w))))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    session::hooks::attach(&mut agent, d, &workdir);
    agent.io.observer = Some(if as_json { json_observer() } else { text_observer() });
    let cancel = agent.cancel_handle();
    let _ = ctrlc::set_handler(move || cancel.cancel());
    if as_json {
        emit(
            &json!({"type": "session", "schema": JSON_SCHEMA, "id": d.file_name().map(|n| n.to_string_lossy().into_owned()),
                     "path": shown(d), "version": emptyhand_core::VERSION, "resumed": message.is_some()}),
        );
    }
    let lock = match agent.lock() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    // The record of truth (plan §5.1), opened by the lock's holder: files it can rebuild are restored first.
    // EMPTYHAND_NO_STORE=1 keeps files only (the measurement arm of plan §5.8, and an escape hatch).
    let store = if std::env::var_os("EMPTYHAND_NO_STORE").is_some() {
        Err("EMPTYHAND_NO_STORE".to_string())
    } else {
        emptyhand_store::Recorder::open(d, &emptyhand_core::home::home())
    };
    match store {
        Err(e) if e == "EMPTYHAND_NO_STORE" => {}
        Ok((rec, restored)) => {
            if !restored.is_empty() {
                eprintln!("Restored {} from the session's record.", restored.join(", "));
            }
            agent.record = Some(std::sync::Mutex::new(Box::new(rec)));
        }
        Err(e) => eprintln!("The session's record could not be opened ({e}); going on with its files only."),
    }
    let (rc, status, summary) = match message {
        None => {
            let rc = agent.run();
            let status = py::str_of(agent.meta.get("status"));
            (rc, status, py::str_or_empty(agent.meta.get("finish_summary")))
        }
        Some(msg) => {
            if let Err(e) = agent.start() {
                eprintln!("{e}");
                return 2;
            }
            for (k, v) in overrides {
                agent.cfg.insert(k.clone(), v.clone());
            }
            if let Some(problem) = session::credentials_problem(&agent.cfg) {
                eprintln!("{problem}");
                if as_json {
                    emit(&json!({"type": "result", "status": "error", "summary": problem, "session": shown(d)}));
                }
                return 2;
            }
            match agent.submit(msg, Vec::new()) {
                Ok((status, summary)) => {
                    let rc = if status == "error" || status == "stopped_usage_limit" { 1 } else { 0 };
                    (rc, status, summary)
                }
                Err(_) => {
                    agent.interrupted();
                    agent.finish("interrupted", "interrupted by the user");
                    (130, "interrupted".to_string(), String::new())
                }
            }
        }
    };
    drop(lock);
    let rc = if status == "interrupted" { 130 } else { rc };
    if as_json {
        let usage: Obj = [
            "model_calls",
            "tool_calls",
            "input_tokens",
            "cached_tokens",
            "cache_write_tokens",
            "output_tokens",
            "cost_usd",
        ]
        .iter()
        .map(|k| (k.to_string(), agent.meta.get(*k).cloned().unwrap_or(Value::Null)))
        .collect();
        emit(&json!({"type": "result", "status": status, "summary": summary, "session": shown(d),
                     "model": agent.cfg.get("model"), "usage": usage}));
        return rc;
    }
    eprintln!();
    let line = agent.status_line();
    eprintln!("{} · {status} · session {}", line.trim_start_matches("[harness] "), shown(d));
    if rc != 130 && !summary.is_empty() {
        if rc == 0 {
            println!("{summary}");
        } else {
            eprintln!("{summary}");
        }
    }
    rc
}
