//! Upstream's PTY-driven scenarios (test_fullscreen.py): `emptyhand` as a person runs it, its own process in a
//! pseudo-terminal, so it takes the full screen. What a terminal is left in afterwards only shows here.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use emptyhand_api::{Value, json};
use emptyhand_testkit::Fake;
use emptyhand_testkit::vt::Vt;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};

struct Home {
    root: PathBuf,
    home: PathBuf,
    work: PathBuf,
}

impl Home {
    fn new() -> Self {
        let root = emptyhand_testkit::temp_root();
        let (home, work) = (root.join("home"), root.join("work"));
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&work).expect("work");
        Self { root, home, work }
    }

    fn settings(&self, s: Value) {
        std::fs::write(self.home.join("config.json"), s.to_string()).expect("settings");
    }

    fn trust(&self, dir: &Path) {
        let ok = std::process::Command::new(env!("CARGO_BIN_EXE_emptyhand"))
            .arg("trust")
            .current_dir(dir)
            .env("EMPTYHAND_HOME", &self.home)
            .output()
            .expect("trust")
            .status
            .success();
        assert!(ok);
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// What the program wrote, applied to a terminal: the raw stream, the screen, and every line it has shown.
struct Seen {
    raw: Vec<u8>,
    vt: Vt,
    lines: Vec<String>,
}

/// A terminal that answers the colour questions: its background (OSC 11), whether it tells of scheme changes (mode
/// 2031, when `notifications`), and its scheme (?996n).
#[derive(Default)]
struct Colours {
    background: String,
    notifications: bool,
    background_queries: Vec<String>,
}

struct Pty {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    seen: Arc<Mutex<Seen>>,
    #[cfg_attr(not(unix), allow(dead_code))]
    colours: Arc<Mutex<Option<Colours>>>,
    _master: Box<dyn portable_pty::MasterPty + Send>,
}

impl Pty {
    fn new(args: &[&str], cwd: &Path, env: &[(&str, String)], cols: u16, rows: u16) -> Pty {
        Pty::with_colours(args, cwd, env, cols, rows, None)
    }

    fn with_colours(
        args: &[&str],
        cwd: &Path,
        env: &[(&str, String)],
        cols: u16,
        rows: u16,
        colours: Option<Colours>,
    ) -> Pty {
        let pair = native_pty_system().openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }).expect("pty");
        let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_emptyhand"));
        cmd.args(args);
        cmd.cwd(cwd);
        for (k, _) in std::env::vars() {
            if k.ends_with("_API_KEY") || k == "NO_COLOR" || k == "EMPTYHAND_SESSION" {
                cmd.env_remove(k);
            }
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("LANG", "en_US.UTF-8");
        for (k, v) in env {
            cmd.env(k, v);
        }
        let child = pair.slave.spawn_command(cmd).expect("spawn");
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().expect("reader");
        let writer = Arc::new(Mutex::new(pair.master.take_writer().expect("writer")));
        let seen = Arc::new(Mutex::new(Seen {
            raw: Vec::new(),
            vt: Vt::new(cols as usize, rows as usize),
            lines: Vec::new(),
        }));
        let colours = Arc::new(Mutex::new(colours));
        {
            let (seen, writer, colours) = (Arc::clone(&seen), Arc::clone(&writer), Arc::clone(&colours));
            std::thread::spawn(move || {
                let mut pending: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 65536];
                loop {
                    let n = match reader.read(&mut chunk) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    let mut b = seen.lock().expect("seen");
                    b.raw.extend_from_slice(&chunk[..n]);
                    b.vt.feed(&chunk[..n]);
                    let screen = b.vt.screen();
                    for line in screen.lines() {
                        if !line.trim().is_empty() && !b.lines.iter().any(|l| l == line) {
                            b.lines.push(line.to_string());
                        }
                    }
                    // answer the queries as a terminal would (ConPTY asks for the cursor at its start)
                    pending.extend_from_slice(&chunk[..n]);
                    let queries: [&[u8]; 4] = [b"\x1b[6n", b"\x1b]11;?\x1b\\", b"\x1b[?2031$p", b"\x1b[?996n"];
                    let mut end = 0;
                    let mut at = 0;
                    while at < pending.len() {
                        let Some((q, len)) = queries
                            .iter()
                            .enumerate()
                            .find(|(_, q)| pending[at..].starts_with(q))
                            .map(|(i, q)| (i, q.len()))
                        else {
                            at += 1;
                            continue;
                        };
                        let mut c = colours.lock().expect("colours");
                        let answer: Option<String> = match (q, c.as_mut()) {
                            (0, _) => Some("\x1b[1;1R".into()),
                            (1, Some(c)) => {
                                c.background_queries.push(c.background.clone());
                                Some(format!(
                                    "\x1b]11;rgb:{}\x1b\\",
                                    if c.background == "light" { "ffff/ffff/ffff" } else { "0000/0000/0000" }
                                ))
                            }
                            (2, Some(c)) if c.notifications => Some("\x1b[?2031;2$y".into()),
                            (3, Some(c)) if c.notifications => {
                                Some(format!("\x1b[?997;{}n", if c.background == "dark" { 1 } else { 2 }))
                            }
                            _ => None,
                        };
                        drop(c);
                        if let Some(a) = answer {
                            let _ = writer.lock().expect("w").write_all(a.as_bytes());
                        }
                        at += len;
                        end = at;
                    }
                    pending.drain(..end);
                    let keep = pending.len().saturating_sub(64);
                    pending.drain(..keep);
                }
            });
        }
        Pty { child, writer, seen, colours, _master: pair.master }
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    fn raw(&self) -> String {
        String::from_utf8_lossy(&self.seen.lock().expect("seen").raw).into_owned()
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    fn set_background(&self, name: &str) {
        if let Some(c) = self.colours.lock().expect("colours").as_mut() {
            c.background = name.into();
        }
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    fn background_queries(&self) -> Vec<String> {
        self.colours.lock().expect("colours").as_ref().map(|c| c.background_queries.clone()).unwrap_or_default()
    }

    fn wait_until(&self, what: &str, f: impl Fn(&Pty) -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            if f(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("{what} did not happen; the screen had:\n{}\n-- and has now:\n{}", self.text(), self.screen_now());
    }

    /// Every line the screen has shown (and the scrollback), for looking for words in it.
    fn text(&self) -> String {
        let s = self.seen.lock().expect("seen");
        let mut all = s.lines.join("\n");
        all.push('\n');
        all.push_str(&s.vt.history());
        all
    }

    /// What the terminal keeps once the program has left the full screen: its scrollback and screen.
    fn screen_now(&self) -> String {
        self.seen.lock().expect("seen").vt.screen()
    }

    fn history(&self) -> String {
        self.seen.lock().expect("seen").vt.history()
    }

    fn send(&self, keys: &str) {
        let mut w = self.writer.lock().expect("w");
        let _ = w.write_all(keys.as_bytes());
        let _ = w.flush();
    }

    fn wait_for(&mut self, words: &str) {
        let end = Instant::now() + Duration::from_secs(30);
        while Instant::now() < end {
            if self.text().contains(words) {
                return;
            }
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                std::thread::sleep(Duration::from_millis(200));
                if self.text().contains(words) {
                    return;
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let t = self.text();
        let tail: String = t.chars().rev().take(3000).collect::<Vec<_>>().into_iter().rev().collect();
        panic!("{words:?} did not appear; the screen had:\n{tail}");
    }

    fn wait_exit(&mut self) -> u32 {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(Some(st)) = self.child.try_wait() {
                std::thread::sleep(Duration::from_millis(300)); // the reader drains what was written last
                return st.exit_code();
            }
            assert!(Instant::now() < end, "it did not exit; the screen had:\n{}", self.text());
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Whether the program left DEC private mode `number` set (true) or reset (false), by the last time it said.
    fn mode(&self, number: u32) -> Option<bool> {
        self.seen.lock().expect("seen").vt.mode(number)
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
    }
}

fn env(h: &Home, extra: &[(&str, &str)]) -> Vec<(&'static str, String)> {
    let mut v = vec![
        ("EMPTYHAND_HOME", h.home.to_string_lossy().into_owned()),
        ("HOME", h.root.to_string_lossy().into_owned()),
    ];
    for (k, val) in extra {
        let k: &'static str = Box::leak(k.to_string().into_boxed_str());
        v.push((k, val.to_string()));
    }
    v
}

fn say(t: &str) -> Value {
    json!([{"say": t}])
}

#[test]
fn quitting_gives_the_terminal_back_as_it_was() {
    // Left as the full screen sets them, the shell afterwards cuts every long line at the edge or prints mouse
    // movements as text.
    let h = Home::new();
    let fake = Fake::start("openai-responses", vec![say(&"hello ".repeat(60))], vec![]);
    h.settings(json!({"api_base": fake.url, "model": "offline", "session_titles": "off"}));
    h.trust(&h.work);
    let mut term = Pty::new(&[], &h.work, &env(&h, &[("OPENAI_API_KEY", "sk-test")]), 100, 30);
    term.wait_for("Ask anything");
    term.send("hi\r");
    term.wait_for("Worked for"); // Ctrl-D quits only once the turn is over
    term.send("\x04");
    assert_eq!(term.wait_exit(), 0);
    if !cfg!(windows) {
        // ConPTY draws the screen itself and does not pass the program's mode changes through as they were written
        assert_eq!(term.mode(1049), Some(false)); // the alternate screen is left
        assert_eq!(term.mode(7), Some(true)); // lines wrap again
        assert_ne!(term.mode(25), Some(false)); // the cursor shows
        for mouse in [1000, 1003, 1006] {
            assert_ne!(term.mode(mouse), Some(true));
        }
        assert_ne!(term.mode(2004), Some(true)); // bracketed paste is off
    }
    let text = term.text();
    assert!(text.contains("Session saved") && text.contains("--resume "), "{text}");
    // what was said stays in the scrollback, written out once the alternate screen is gone
    let after = term.history();
    assert!(after.contains("› hi") && after.contains("hello hello"), "{after}");
    assert!(after.rfind("hello").expect("hello") < after.rfind("Session saved").expect("saved"));
}

#[test]
fn shortcuts_can_be_paged_in_a_small_terminal() {
    let h = Home::new();
    h.settings(
        json!({"api_base": "http://127.0.0.1:1", "model": "offline", "theme": "dark", "api_key_env": "PTY_TEST_KEY"}),
    );
    h.trust(&h.work);
    let mut term = Pty::new(&[], &h.work, &env(&h, &[("PTY_TEST_KEY", "k")]), 40, 12);
    term.wait_for("Ask anything");
    // a full redraw makes text contiguous in the PTY stream instead of cursor-positioned patches
    term.send("?\x0c");
    term.wait_for("1/3 · ↑↓ more · esc close");
    term.send("\x1b[6~\x0c");
    term.wait_for("2/3");
    term.send("\x1b[B\x0c");
    term.wait_for("3/3");
    term.wait_for("ctrl+d");
    term.send("\x1b");
    std::thread::sleep(Duration::from_millis(200));
    term.send("\x04");
    assert_eq!(term.wait_exit(), 0);
    if !cfg!(windows) {
        assert!(term.mode(1049) == Some(false) && term.mode(7) == Some(true));
    }
}

#[test]
fn small_terminal_setup_reaches_every_choice_and_shows_how_to_cancel() {
    let h = Home::new();
    h.settings(json!({"theme": "dark"}));
    h.trust(&h.work);
    let mut term = Pty::new(&[], &h.work, &env(&h, &[]), 40, 12);
    term.wait_for("Set up Emptyhand");
    term.wait_for("esc cancel");
    term.send("\x1b[B\x1b[B");
    term.send("\x0c");
    term.wait_for("❯ Another service");
    term.send("\x1b");
    term.wait_for("Ask anything");
    term.send("\x04");
    assert!(term.wait_exit() == 0 && !term.text().contains("panicked"));
}

#[test]
fn a_task_after_emptyhand_is_the_first_message() {
    // `emptyhand "fix the test"`: the session opens and the message is sent at once.
    let h = Home::new();
    let fake = Fake::start("openai-responses", vec![say("on it")], vec![]);
    h.settings(json!({"api_base": fake.url, "model": "offline", "session_titles": "off"}));
    h.trust(&h.work);
    let mut term = Pty::new(
        &["--effort", "low", "fix the failing test"],
        &h.work,
        &env(&h, &[("OPENAI_API_KEY", "sk-test")]),
        100,
        30,
    );
    term.wait_for("on it");
    term.wait_for("Worked for");
    term.wait_for("Ask anything");
    term.send("\x04");
    assert_eq!(term.wait_exit(), 0);
    let seen = fake.seen.lock().expect("seen");
    let sent = seen.requests[0]["input"][0]["content"][0]["text"].as_str().unwrap_or("").to_string();
    assert!(sent.ends_with("fix the failing test"), "{sent}");
    assert_eq!(seen.requests[0]["reasoning"]["effort"], "low");
}

/// The theme follows the terminal: asked once at the start, then told of changes (mode 2031) or asked again by
/// /theme auto; the terminal is left as it was. On Unix: on Windows the answers would arrive as typed keys, so none
/// of these questions is asked there.
#[cfg(unix)]
fn follows_or_rechecks_background(notifications: bool) {
    let h = Home::new();
    h.settings(json!({"api_base": "http://127.0.0.1:1", "model": "offline", "api_key_env": "PTY_TEST_KEY"}));
    h.trust(&h.work);
    let colours = Colours { background: "dark".into(), notifications, background_queries: Vec::new() };
    let mut term = Pty::with_colours(
        &[],
        &h.work,
        &env(&h, &[("PTY_TEST_KEY", "k"), ("COLORTERM", "truecolor")]),
        100,
        30,
        Some(colours),
    );
    term.wait_for("Ask anything");
    assert_eq!(term.background_queries(), ["dark"]);
    if notifications {
        term.wait_until("mode 2031 set", |t| t.mode(2031) == Some(true));
        term.send("draft remains");
        term.wait_for("draft remains");
    }
    let start = term.raw().len();
    term.set_background("light");
    if notifications {
        term.send("\x1b[?997;2n");
    } else {
        term.send("/theme auto\r");
        term.wait_until("a second background query", |t| t.background_queries() == ["dark", "light"]);
    }
    // the light palette's grey (#66666B) in what is drawn from here on
    term.wait_until("light palette in the real screen", |t| t.raw()[start..].contains("38;2;102;102;107"));
    if notifications {
        term.wait_until("the draft kept", |t| t.screen_now().contains("draft remains"));
        term.send("\x15");
    }
    term.send("\x04");
    assert_eq!(term.wait_exit(), 0);
    assert_eq!(term.mode(2031), if notifications { Some(false) } else { None });
    assert_eq!(term.mode(1049), Some(false));
    let text = term.text();
    assert!(!text.contains("panicked"));
    for fragment in ["997;", "2031;", "11;rgb:"] {
        assert!(!text.contains(fragment), "{fragment} in {text}");
    }
}

#[cfg(unix)]
#[test]
fn the_theme_follows_the_terminals_notifications_and_restores_the_terminal() {
    follows_or_rechecks_background(true);
}

#[cfg(unix)]
#[test]
fn theme_auto_asks_the_terminal_again_and_restores_the_terminal() {
    follows_or_rechecks_background(false);
}

fn bash(command: &str) -> Value {
    json!([{"call": {"name": "bash", "args": {"command": command, "description": "Run a command"}}}])
}

/// A session in a trusted work folder whose model is `fake`, on a 100x30 screen.
fn start(h: &Home, fake: &Fake) -> Pty {
    h.settings(json!({"api_base": fake.url, "model": "offline", "session_titles": "off"}));
    h.trust(&h.work);
    let trace = std::env::var("EMPTYHAND_TUI_TRACE").unwrap_or_default();
    let mut term =
        Pty::new(&[], &h.work, &env(h, &[("OPENAI_API_KEY", "sk-test"), ("EMPTYHAND_TUI_TRACE", &trace)]), 100, 30);
    term.wait_for("Ask anything");
    term
}

/// Ctrl-D once the session is idle (while the model works it only asks), and the exit code.
fn quit(term: &mut Pty) -> u32 {
    term.wait_until("idle", |t| {
        let s = t.screen_now();
        s.contains("Ask anything") && !s.contains("esc to interrupt")
    });
    term.send("\x04");
    term.wait_exit()
}

fn requests(fake: &Fake) -> Vec<Value> {
    fake.seen.lock().expect("seen").requests.clone()
}

/// The turns done so far (their receipts), counted once the session is idle again: the empty input's placeholder
/// is on the screen and nothing is running.
fn turns_done(term: &Pty) -> usize {
    let screen = term.screen_now();
    if !screen.contains("Ask anything") || screen.contains("esc to interrupt") {
        return 0;
    }
    screen.lines().filter(|l| l.contains("Worked for")).count()
}

#[test]
fn a_message_goes_with_its_context_and_status_answers_under_it() {
    let h = Home::new();
    let fake = Fake::start("openai-responses", vec![say("Hello from the model.")], vec![]);
    let mut term = start(&h, &fake);
    term.send("hello there\r");
    term.wait_for("Hello from the model.");
    term.wait_for("Worked for");
    term.send("/status\r");
    term.wait_for("model calls 1");
    assert_eq!(quit(&mut term), 0);
    let sent = &requests(&fake)[0];
    let first = sent["input"][0]["content"][0]["text"].as_str().unwrap_or("").to_string();
    assert!(first.starts_with("<context>\n<environment>") && first.ends_with("</context>\n\nhello there"), "{first}");
    assert_eq!(sent["reasoning"]["summary"], "auto");
    assert!(term.history().contains("Session saved"));
}

#[test]
fn typing_while_the_model_works_is_delivered_at_its_next_step() {
    let h = Home::new();
    let fake = Fake::start("openai-responses", vec![bash("sleep 2; echo slept"), say("Checked both.")], vec![]);
    let mut term = start(&h, &fake);
    term.send("check a\r");
    term.wait_until("the first model call", |_| !requests(&fake).is_empty());
    term.send("also check b\r");
    term.wait_for("↳ also check b");
    term.wait_for("Checked both.");
    term.wait_for("Worked for");
    assert_eq!(quit(&mut term), 0);
    let reqs = requests(&fake);
    assert_eq!(reqs.len(), 2);
    let second = reqs[1]["input"].as_array().expect("input").clone();
    let texts: Vec<String> = second
        .iter()
        .filter(|i| i["role"] == "user")
        .flat_map(|i| i["content"].as_array().cloned().unwrap_or_default())
        .map(|c| c["text"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(texts.last().map(String::as_str), Some("also check b"));
    let out_at = second.iter().rposition(|i| i["type"] == "function_call_output").expect("output");
    let user_at = second.iter().rposition(|i| i["role"] == "user").expect("user");
    assert!(user_at > out_at);
    let shown = term.history();
    assert!(shown.find("also check b").expect("shown") < shown.find("Checked both.").expect("reply"), "{shown}");
}

#[test]
fn esc_stops_a_running_command_and_the_session_goes_on() {
    let h = Home::new();
    let fake =
        Fake::start("openai-responses", vec![bash("echo $$ > pid; sleep 30"), say("Stopped, as you asked.")], vec![]);
    let mut term = start(&h, &fake);
    term.send("run the long job\r");
    let pid = h.work.join("pid");
    term.wait_until("the command", |_| std::fs::read_to_string(&pid).is_ok_and(|p| !p.trim().is_empty()));
    let t0 = Instant::now();
    term.send("\x1b");
    term.wait_for("Interrupted");
    assert!(t0.elapsed() < Duration::from_secs(5));
    term.wait_until("idle again", |t| t.text().contains("Ask anything"));
    term.send("ok, what happened?\r");
    term.wait_for("Stopped, as you asked.");
    assert_eq!(quit(&mut term), 0);
    let sent = requests(&fake)[1]["input"].as_array().expect("input").clone();
    let outputs: Vec<&str> =
        sent.iter().filter(|i| i["type"] == "function_call_output").filter_map(|i| i["output"].as_str()).collect();
    assert_eq!(outputs, ["[interrupted by the user before this finished]"]);
    assert!(sent.iter().any(|i| i.to_string().contains("interrupted your previous turn")));
}

#[test]
fn esc_esc_rewinds_the_conversation_and_the_files_to_before_a_message() {
    let h = Home::new();
    let fake = Fake::start("openai-responses", vec![say("one"), bash("echo hi > made.txt"), say("two")], vec![]);
    let mut term = start(&h, &fake);
    term.send("first message\r");
    term.wait_until("the first turn", |t| turns_done(t) >= 1);
    term.send("second message\r");
    term.wait_until("the second turn", |t| turns_done(t) >= 2);
    assert!(h.work.join("made.txt").exists());
    term.send("\x1b");
    std::thread::sleep(Duration::from_millis(300));
    term.send("\x1b");
    term.wait_for("Go back to before one of your messages");
    term.send("\r"); // the newest message is selected
    term.wait_for("Restore code and conversation");
    term.send("\r");
    term.wait_for("Rewound to before “second message”");
    term.wait_until("the message back in the input", |t| {
        t.screen_now().lines().any(|l| l.starts_with("› second message"))
    });
    assert!(!h.work.join("made.txt").exists());
    term.send("\x15");
    assert_eq!(quit(&mut term), 0);
}

#[test]
fn a_slash_command_is_echoed_and_a_mistyped_one_is_not_sent_to_the_model() {
    let h = Home::new();
    let fake = Fake::start("openai-responses", vec![say("unused")], vec![]);
    let mut term = start(&h, &fake);
    term.send("/stauts\r");
    term.wait_for("No command /stauts. Did you mean /status?");
    term.send("\x15/help\r");
    term.wait_for("commands and keys");
    term.send("!echo shared-output\r");
    term.wait_for("shared-output");
    term.wait_for("The model will see this output with your next message");
    assert_eq!(quit(&mut term), 0);
    assert!(requests(&fake).is_empty());
}

#[test]
fn a_session_is_named_after_its_first_exchange() {
    let h = Home::new();
    let fake = Fake::start("openai-responses", vec![say("Hello from the model."), say("Greeting the model")], vec![]);
    h.settings(json!({"api_base": fake.url, "model": "offline", "session_titles": "on"}));
    h.trust(&h.work);
    let mut term = Pty::new(&[], &h.work, &env(&h, &[("OPENAI_API_KEY", "sk-test")]), 100, 30);
    term.wait_for("Ask anything");
    term.send("hello there\r");
    term.wait_for("Hello from the model.");
    let title = || -> String {
        std::fs::read_dir(h.home.join("sessions"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| std::fs::read(e.path().join("session.json")).ok())
            .filter_map(|r| serde_json::from_slice::<Value>(&r).ok())
            .map(|v| v["title"].as_str().unwrap_or("").to_string())
            .collect()
    };
    term.wait_until("the name", |_| title() == "Greeting the model");
    assert_eq!(quit(&mut term), 0);
    assert_eq!(requests(&fake).len(), 2);
}

/// The input row as drawn now (`› ` and what is typed, or the placeholder).
fn input_row(term: &Pty) -> String {
    term.screen_now().lines().rev().find(|l| l.starts_with("› ")).unwrap_or("").to_string()
}

#[test]
fn vim_keys_in_the_input() {
    let h = Home::new();
    let fake = Fake::start("openai-responses", vec![say("unused")], vec![]);
    let mut term = start(&h, &fake);
    term.send("/vim\r");
    term.wait_for("Vim keys in the input");
    let saved: Value =
        serde_json::from_slice(&std::fs::read(h.home.join("config.json")).expect("settings")).expect("json");
    assert_eq!(saved["editor_mode"], "vim");
    term.send("hello world");
    term.wait_until("the typing", |t| input_row(t) == "› hello world");
    term.send("\x1b");
    std::thread::sleep(Duration::from_millis(300));
    term.send("0xx");
    term.wait_until("normal-mode edits", |t| input_row(t) == "› llo world");
    term.wait_for("-- NORMAL --");
    term.send("A!");
    term.wait_until("typing again", |t| input_row(t) == "› llo world!");
    for _ in 0..3 {
        term.send("\x1b");
        std::thread::sleep(Duration::from_millis(300));
    }
    term.wait_until("Esc Esc clears, from normal mode", |t| input_row(t).starts_with("› Ask anything"));
    term.send("i/vim\r");
    term.wait_for("The usual keys in the input again.");
    assert_eq!(quit(&mut term), 0);
    assert!(requests(&fake).is_empty());
}

#[test]
fn search_marks_the_matches_and_moves_between_them() {
    let h = Home::new();
    let reply = "a needle here\n\nnothing\n\nanother needle\n\nand the last needle";
    let fake = Fake::start("openai-responses", vec![say(reply)], vec![]);
    let mut term = start(&h, &fake);
    term.send("find them\r");
    term.wait_until("the turn", |t| turns_done(t) >= 1);
    term.send("\x06needle");
    term.wait_for("3 of 3 · enter/n older · N newer · esc close");
    term.send("\r");
    term.wait_for("2 of 3");
    term.send("n");
    term.wait_for("1 of 3");
    term.send("N");
    term.wait_until("moving down again", |t| t.screen_now().contains("2 of 3"));
    term.send("\x1b");
    term.wait_until("the search closed", |t| t.screen_now().contains("? for shortcuts"));
    assert_eq!(quit(&mut term), 0);
}

#[test]
fn ctrl_r_searches_what_was_sent_and_puts_the_pick_in_the_input() {
    let h = Home::new();
    let fake = Fake::start("openai-responses", vec![say("one"), say("two")], vec![]);
    let mut term = start(&h, &fake);
    term.send("first message\r");
    term.wait_until("the first turn", |t| turns_done(t) >= 1);
    term.send("second message\r");
    term.wait_until("the second turn", |t| turns_done(t) >= 2);
    term.send("draft\x12");
    term.wait_for("Search what you sent");
    term.send("first");
    term.wait_until("the filter", |t| t.screen_now().contains("filter: first"));
    term.send("\r");
    term.wait_until("the pick in the input", |t| input_row(t) == "› first message");
    term.send("\x15");
    assert_eq!(quit(&mut term), 0);
}

#[test]
fn at_offers_files_and_folders_and_slash_offers_commands() {
    let h = Home::new();
    let fake = Fake::start("openai-responses", vec![say("unused")], vec![]);
    std::fs::create_dir_all(h.work.join("src")).expect("src");
    std::fs::write(h.work.join("src").join("main.rs"), "fn main() {}\n").expect("file");
    std::fs::create_dir_all(h.work.join("__pycache__")).expect("cache");
    std::fs::write(h.work.join("__pycache__").join("main.cpython-312.pyc"), "x").expect("pyc");
    let mut term = start(&h, &fake);
    term.send("look at @mai");
    term.wait_for("src/main.rs");
    assert!(!term.screen_now().contains("pycache"), "what tools write is left out");
    term.send("\t");
    term.wait_until("the file in the input", |t| input_row(t) == "› look at @src/main.rs");
    term.send("\x15/sta");
    term.wait_for("model, credentials, context and cost of this session");
    term.send("\r");
    term.wait_for("model calls 0");
    assert_eq!(quit(&mut term), 0);
    assert!(requests(&fake).is_empty());
}

// ---- the exit of Phase 8 ---------------------------------------------------------------------------------------- //

/// A page in a browser or a webview, driven through the Chrome DevTools Protocol (our own WebSocket client).
struct Cdp {
    ws: emptyhand_providers::ws::WebSocket,
    seq: u64,
    child: Option<std::process::Child>,
}

fn http_json(port: u16, path: &str) -> Option<Value> {
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").ok()?;
    let mut raw = String::new();
    let _ = s.read_to_string(&mut raw);
    serde_json::from_str(raw.split_once("\r\n\r\n")?.1).ok()
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").expect("port").local_addr().expect("addr").port()
}

impl Cdp {
    /// The first page target at `port` whose address starts with `prefix`.
    fn attach(port: u16, prefix: &str, child: Option<std::process::Child>) -> Cdp {
        let end = Instant::now() + Duration::from_secs(120); // a webview's first start can be slow
        loop {
            if let Some(Value::Array(targets)) = http_json(port, "/json/list")
                && let Some(ws) = targets
                    .iter()
                    .find(|t| t["type"] == "page" && t["url"].as_str().is_some_and(|u| u.starts_with(prefix)))
                    .and_then(|t| t["webSocketDebuggerUrl"].as_str())
            {
                let ws = emptyhand_providers::ws::WebSocket::connect(
                    ws,
                    &[],
                    Duration::from_secs(30),
                    &emptyhand_api::Cancel::default(),
                )
                .expect("devtools");
                return Cdp { ws, seq: 0, child };
            }
            assert!(
                Instant::now() < end,
                "no page at {prefix} on devtools port {port}: {:?}",
                http_json(port, "/json/list")
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Headless Edge (or Chrome) on a page of its own.
    fn browser(root: &Path) -> Cdp {
        let candidates = [
            std::env::var("EMPTYHAND_BROWSER").unwrap_or_default(),
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe".into(),
            r"C:\Program Files\Google\Chrome\Application\chrome.exe".into(),
            "/usr/bin/google-chrome".into(),
            "/usr/bin/chromium".into(),
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into(),
        ];
        let exe = candidates
            .iter()
            .find(|c| !c.is_empty() && Path::new(c.as_str()).is_file())
            .expect("Edge or Chrome (EMPTYHAND_BROWSER)")
            .clone();
        let port = free_port();
        let child = std::process::Command::new(exe)
            .args([
                "--headless=new",
                &format!("--remote-debugging-port={port}"),
                "--remote-allow-origins=*",
                &format!("--user-data-dir={}", root.join("browser").display()),
                "--no-first-run",
                "--window-size=1280,860",
                "about:blank",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("browser");
        Cdp::attach(port, "about:blank", Some(child))
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.seq += 1;
        let id = self.seq;
        self.ws.send_json(&json!({"id": id, "method": method, "params": params})).expect("send");
        loop {
            let msg =
                self.ws.recv_json(&emptyhand_api::Cancel::default()).expect("devtools reply").expect("devtools open");
            if msg["id"] == json!(id) {
                return msg["result"].clone();
            }
        }
    }

    fn eval(&mut self, expr: &str) -> Value {
        self.call("Runtime.evaluate", json!({"expression": expr, "returnByValue": true, "awaitPromise": true}))["result"]["value"].clone()
    }

    fn wait(&mut self, what: &str, expr: &str) {
        let end = Instant::now() + Duration::from_secs(60);
        while Instant::now() < end {
            if self.eval(expr) == json!(true) {
                return;
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        panic!("timed out waiting for {what}; the page says: {}", self.eval("document.body.innerText.slice(0, 2000)"));
    }

    fn says(&mut self, text: &str) {
        self.wait(text, &format!("document.body.innerText.includes({})", json!(text)));
    }

    /// Type a message and press Enter, as a person would.
    fn send(&mut self, text: &str) {
        self.eval("document.getElementById('input').focus()");
        self.call("Input.insertText", json!({"text": text}));
        std::thread::sleep(Duration::from_millis(200));
        for kind in ["keyDown", "keyUp"] {
            self.call(
                "Input.dispatchKeyEvent",
                json!({"type": kind, "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13}),
            );
        }
    }

    fn open_session(&mut self, title: &str) {
        let find = format!(
            "[...document.querySelectorAll('#sessions .row')].find(r => r.textContent.includes({}))",
            json!(title)
        );
        self.wait("the session in the sidebar", &format!("Boolean({find})"));
        self.eval(&format!("{find}.click()"));
    }

    fn shot(&mut self, name: &str) {
        use base64::Engine;
        let data =
            self.call("Page.captureScreenshot", json!({"format": "png"}))["data"].as_str().unwrap_or("").to_string();
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/ui-shots/out/gate");
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(
            dir.join(format!("{name}.png")),
            base64::engine::general_purpose::STANDARD.decode(data).unwrap_or_default(),
        );
    }
}

impl Drop for Cdp {
    fn drop(&mut self) {
        if let Some(c) = self.child.as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// The exit of Phase 8: a session started in the terminal continues in the browser and in the desktop app. Needs
/// Edge or Chrome, WebView2, the page built into this binary (tools/build-web.sh) and the desktop app built
/// (crates/emptyhand-desktop, or EMPTYHAND_DESKTOP); run with `--ignored`. Screenshots go to tools/ui-shots/out/gate.
#[test]
#[ignore]
fn a_session_started_in_the_terminal_continues_in_the_browser_and_the_desktop_app() {
    let h = Home::new();
    let fake = Fake::start(
        "openai-responses",
        vec![say("From the terminal."), say("From the browser."), say("From the desktop app.")],
        vec![],
    );
    let key = [("OPENAI_API_KEY", "sk-test")];
    // the terminal
    let mut term = start(&h, &fake);
    term.send("start in the terminal\r");
    term.wait_for("From the terminal.");
    assert_eq!(quit(&mut term), 0);
    // the browser, on `emptyhand web`
    let mut web = std::process::Command::new(env!("CARGO_BIN_EXE_emptyhand"))
        .args(["web", "--json", "--no-open"])
        .current_dir(&h.work)
        .envs(env(&h, &key))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("emptyhand web");
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(web.stdout.take().expect("stdout")), &mut line)
        .expect("address");
    let url = serde_json::from_str::<Value>(&line).expect("json")["url"].as_str().expect("url").to_string();
    {
        let mut page = Cdp::browser(&h.root);
        page.call("Page.navigate", json!({"url": url}));
        page.open_session("start in the terminal");
        page.says("From the terminal.");
        page.send("and now the browser");
        page.says("From the browser.");
        page.shot("browser");
    }
    let _ = web.kill();
    let _ = web.wait();
    // the desktop app, on the background server it starts
    let desktop = std::env::var("EMPTYHAND_DESKTOP").map(PathBuf::from).unwrap_or_else(|_| {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/desktop/release").join(if cfg!(windows) {
            "emptyhand-desktop.exe"
        } else {
            "emptyhand-desktop"
        })
    });
    assert!(desktop.is_file(), "build the desktop app first: {}", desktop.display());
    std::fs::write(h.home.join("desktop.json"), json!({"folder": h.work.to_string_lossy()}).to_string())
        .expect("desktop.json");
    let port = free_port();
    let child = std::process::Command::new(&desktop)
        .envs(env(&h, &key))
        .env("EMPTYHAND_BIN", env!("CARGO_BIN_EXE_emptyhand"))
        .env("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", format!("--remote-debugging-port={port}"))
        .env("WEBVIEW2_USER_DATA_FOLDER", h.root.join("webview"))
        .stdout(std::fs::File::create(h.root.join("desktop.out")).expect("out"))
        .stderr(std::fs::File::create(h.root.join("desktop.err")).expect("err"))
        .spawn()
        .expect("desktop app");
    let mut child = child;
    let end = Instant::now() + Duration::from_secs(120);
    while !matches!(http_json(port, "/json/list"), Some(Value::Array(ref t)) if t.iter().any(|t| t["url"].as_str().is_some_and(|u| u.starts_with("http://127.0.0.1:"))))
    {
        if let Ok(Some(status)) = child.try_wait() {
            panic!(
                "the desktop app ended ({status}): {}",
                std::fs::read_to_string(h.root.join("desktop.err")).unwrap_or_default()
            );
        }
        assert!(
            Instant::now() < end,
            "the desktop app shows no page; it said: {} {}; web.log: {}",
            std::fs::read_to_string(h.root.join("desktop.out")).unwrap_or_default(),
            std::fs::read_to_string(h.root.join("desktop.err")).unwrap_or_default(),
            std::fs::read_to_string(h.home.join("web.log")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(300));
    }
    {
        let mut app = Cdp::attach(port, "http://127.0.0.1:", Some(child));
        app.wait("the page", "Boolean(document.getElementById('app'))");
        app.open_session("start in the terminal");
        app.says("From the browser.");
        app.send("and now the desktop");
        app.says("From the desktop app.");
        app.shot("desktop");
    }
    // the background server outlives the window, as upstream's does: stopped here, by the address it wrote
    let state: Value =
        serde_json::from_slice(&std::fs::read(h.home.join("web.json")).expect("web.json")).expect("json");
    let base =
        state["url"].as_str().unwrap_or("").split("/?").next().unwrap_or("").trim_start_matches("http://").to_string();
    if let Ok(mut s) = std::net::TcpStream::connect(base.as_str()) {
        let _ = write!(
            s,
            "POST /api/shutdown HTTP/1.1\r\nHost: {base}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
            state["token"].as_str().unwrap_or("")
        );
    }
    // and the model read one conversation, from all three
    let sent = serde_json::to_string(&requests(&fake)[2]).expect("json");
    for said in [
        "start in the terminal",
        "From the terminal.",
        "and now the browser",
        "From the browser.",
        "and now the desktop",
    ] {
        assert!(sent.contains(said), "{said} is not in what the model read last");
    }
}
