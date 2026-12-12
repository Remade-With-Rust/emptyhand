//! Slash commands that are messages: the person's own (a Markdown file each), the skills by name, and two that come
//! with Emptyhand (/init, /review). Typed as `/name more words`, they send their text to the model, the words put in at
//! `$ARGUMENTS` (or after it). Looked for, a later one replacing an earlier one of the same name, in
//! `~/.emptyhand/commands/NAME.md` (the person's own) and `<repository>/.emptyhand/commands/NAME.md` (the project's,
//! in a folder the person trusts). A file may open with `---` lines holding `description: ...`, shown in the menu.

use emptyhand_api::py;
use std::path::{Path, PathBuf};

const BUILTIN: &[(&str, &str, &str)] = &[
    (
        "init",
        "write an AGENTS.md for this repository",
        "Look through this repository and write an AGENTS.md at its root for coding agents that work here: how to set it up, \
      build, lint and run the tests (the exact commands), how the code is laid out, and the conventions and rules that \
      matter here. Keep it short and specific to this repository. If there is an AGENTS.md already, improve it rather \
      than starting over.\n\n$ARGUMENTS",
    ),
    (
        "review",
        "review the uncommitted changes",
        "Review my uncommitted changes (`git diff` and `git diff --staged`, and new files) as a careful reviewer would: bugs, \
      missed cases, and anything that does not do what it seems to mean, most important first, each with the file and \
      line. Do not change any file.\n\n$ARGUMENTS",
    ),
];

pub struct Command {
    pub name: String,
    pub description: String,
    pub kind: &'static str,
    pub path: String,
}

fn valid(name: &str) -> bool {
    let mut c = name.chars();
    c.next().is_some_and(|f| f.is_ascii_lowercase() || f.is_ascii_digit())
        && name.len() <= 40
        && name.chars().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-')
}

fn command_dirs(cwd: &Path, project: bool) -> Vec<PathBuf> {
    let mut dirs = vec![emptyhand_core::home::home().join("commands")];
    if project {
        let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        let root = emptyhand_session::git_root(&cwd).unwrap_or_else(|| cwd.clone());
        for base in [root.clone(), cwd.clone()] {
            let d = base.join(".emptyhand").join("commands");
            if !dirs.contains(&d) {
                dirs.push(d);
            }
        }
    }
    dirs
}

fn without_front_matter(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if lines.first().is_some_and(|l| l.trim() == "---") {
        for (i, l) in lines.iter().enumerate().skip(1) {
            if l.trim() == "---" {
                return lines[i + 1..].join("\n");
            }
        }
    }
    text.to_string()
}

fn first_line(text: &str) -> String {
    without_front_matter(text)
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().trim_start_matches('#').trim().to_string())
        .unwrap_or_default()
}

/// Each command, by name; names in `taken` (Emptyhand's own commands) are left out.
pub fn available(cwd: &Path, project: bool, taken: &[&str]) -> Vec<Command> {
    let mut found: std::collections::BTreeMap<String, Command> = std::collections::BTreeMap::new();
    for (name, about, _) in BUILTIN {
        found.insert(
            name.to_string(),
            Command { name: name.to_string(), description: about.to_string(), kind: "builtin", path: String::new() },
        );
    }
    for skill in emptyhand_session::skills(cwd, project) {
        let name = py::str_or_empty(skill.get("name")).to_lowercase();
        if valid(&name) {
            let d: String = py::str_or_empty(skill.get("description")).chars().take(200).collect();
            found.insert(
                name.clone(),
                Command {
                    name,
                    description: if d.is_empty() { "a skill".into() } else { d },
                    kind: "skill",
                    path: py::str_or_empty(skill.get("path")),
                },
            );
        }
    }
    for root in command_dirs(cwd, project) {
        let Ok(rd) = std::fs::read_dir(&root) else { continue };
        let mut files: Vec<PathBuf> =
            rd.filter_map(Result::ok).map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "md")).collect();
        files.sort();
        for f in files {
            let name = f.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
            if !valid(&name) {
                continue;
            }
            let Ok(raw) = std::fs::read(&f) else { continue };
            let text: String = String::from_utf8_lossy(&raw).chars().take(20000).collect();
            let fm = emptyhand_session::front_matter(&text);
            let about = fm
                .get("description")
                .map(|d| py::str_of(Some(d)))
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| first_line(&text));
            let about: String = about.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
            found.insert(
                name.clone(),
                Command { name, description: about, kind: "file", path: f.to_string_lossy().into_owned() },
            );
        }
    }
    found.into_values().filter(|c| !taken.iter().any(|t| t.trim_start_matches('/') == c.name)).collect()
}

/// The message a `/name words` stands for, or None when no such command is here.
pub fn expand(cwd: &Path, text: &str, project: bool, taken: &[&str]) -> Option<String> {
    let text = text.trim();
    let (head, rest) = text.split_once(' ').unwrap_or((text, ""));
    let name = head.strip_prefix('/')?.to_lowercase();
    let args = rest.trim();
    let command = available(cwd, project, taken).into_iter().find(|c| c.name == name)?;
    let body = match command.kind {
        "builtin" => BUILTIN.iter().find(|(n, _, _)| *n == name).map(|(_, _, b)| b.to_string())?,
        "skill" => format!("Use the `{name}` skill: read {} first and follow it.\n\n$ARGUMENTS", command.path),
        _ => without_front_matter(&String::from_utf8_lossy(&std::fs::read(&command.path).ok()?)),
    };
    let body = if body.contains("$ARGUMENTS") {
        body.replace("$ARGUMENTS", args)
    } else if !args.is_empty() {
        format!("{}\n\n{args}", body.trim_end())
    } else {
        body
    };
    Some(body.trim().to_string())
}
