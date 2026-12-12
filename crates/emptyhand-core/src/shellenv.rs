//! The environment bash commands get (`shell_environment_policy`). Not a security boundary (there is no sandbox): it
//! keeps keys and tokens out of commands for people who ask for that.

use std::collections::BTreeMap;

use emptyhand_api::{Value, py};

const CORE_ENV: &[&str] = &[
    "HOME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LOGNAME",
    "PATH",
    "SHELL",
    "TERM",
    "TMPDIR",
    "USER",
    "TZ",
    "EMPTYHAND_HOME",
    "EMPTYHAND_SESSION",
    // Windows needs these to start processes at all
    "SYSTEMROOT",
    "SystemRoot",
    "COMSPEC",
    "PATHEXT",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "WINDIR",
];
const DEFAULT_ENV_EXCLUDES: &[&str] = &["*KEY*", "*SECRET*", "*TOKEN*"];

/// `fnmatch.fnmatchcase`: `*`, `?` and `[...]` classes.
pub fn fnmatch(name: &str, pat: &str) -> bool {
    fn m(n: &[char], p: &[char]) -> bool {
        match p.first() {
            None => n.is_empty(),
            Some('*') => (0..=n.len()).any(|i| m(&n[i..], &p[1..])),
            Some('?') => !n.is_empty() && m(&n[1..], &p[1..]),
            Some('[') => {
                let Some(end) = p.iter().skip(1).position(|c| *c == ']').map(|e| e + 1) else {
                    return n.first() == Some(&'[') && m(&n[1..], &p[1..]);
                };
                let Some(c) = n.first() else { return false };
                let mut class = &p[1..end];
                let negate = class.first() == Some(&'!');
                if negate {
                    class = &class[1..];
                }
                let mut hit = false;
                let mut i = 0;
                while i < class.len() {
                    if i + 2 < class.len() && class[i + 1] == '-' {
                        hit |= class[i] <= *c && *c <= class[i + 2];
                        i += 3;
                    } else {
                        hit |= class[i] == *c;
                        i += 1;
                    }
                }
                hit != negate && m(&n[1..], &p[end + 1..])
            }
            Some(ch) => n.first() == Some(ch) && m(&n[1..], &p[1..]),
        }
    }
    let n: Vec<char> = name.chars().collect();
    let p: Vec<char> = pat.chars().collect();
    m(&n, &p)
}

/// Filter `env` by `shell_environment_policy`. Defaults keep everything, so workflows keep working.
pub fn filter_env(env: BTreeMap<String, String>, policy: Option<&Value>) -> BTreeMap<String, String> {
    let Some(Value::Object(policy)) = policy.filter(|p| py::truthy(Some(p))) else { return env };
    let inherit =
        if py::truthy(policy.get("inherit")) { py::str_of(policy.get("inherit")).to_lowercase() } else { "all".into() };
    let mut out: BTreeMap<String, String> = match inherit.as_str() {
        "none" => BTreeMap::new(),
        "core" => env.into_iter().filter(|(k, _)| CORE_ENV.contains(&k.as_str())).collect(),
        _ => env,
    };
    let strings = |key: &str| -> Vec<String> {
        policy
            .get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default()
    };
    let ignore_defaults = policy.get("ignore_default_excludes").cloned().unwrap_or(Value::Bool(true));
    let mut excludes: Vec<String> = if ignore_defaults == Value::Bool(false) {
        DEFAULT_ENV_EXCLUDES.iter().map(|s| s.to_string()).collect()
    } else {
        Vec::new()
    };
    excludes.extend(strings("exclude"));
    if !excludes.is_empty() {
        let pats: Vec<String> = excludes.iter().map(|p| p.to_uppercase()).collect();
        out.retain(|k, _| !pats.iter().any(|p| fnmatch(&k.to_uppercase(), p)));
    }
    let only: Vec<String> = strings("include_only").iter().map(|p| p.to_uppercase()).collect();
    if !only.is_empty() {
        out.retain(|k, _| only.iter().any(|p| fnmatch(&k.to_uppercase(), p)));
    }
    if let Some(Value::Object(set)) = policy.get("set") {
        for (k, v) in set {
            if !v.is_null() {
                out.insert(k.clone(), py::str_of(Some(v)));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use emptyhand_api::json;

    #[test]
    fn globs() {
        assert!(fnmatch("OPENAI_API_KEY", "*KEY*"));
        assert!(!fnmatch("PATH", "*KEY*"));
        assert!(fnmatch("A1", "A[0-9]"));
        assert!(fnmatch("AB", "A[!0-9]"));
    }

    #[test]
    fn policy() {
        let env: BTreeMap<String, String> = [("PATH", "/bin"), ("OPENAI_API_KEY", "x"), ("FOO", "1")]
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        assert_eq!(filter_env(env.clone(), None).len(), 3);
        let p = json!({"ignore_default_excludes": false});
        assert!(!filter_env(env.clone(), Some(&p)).contains_key("OPENAI_API_KEY"));
        let p = json!({"inherit": "core", "set": {"X": 1}});
        let out = filter_env(env, Some(&p));
        assert_eq!(out.keys().cloned().collect::<Vec<_>>(), vec!["PATH".to_string(), "X".to_string()]);
    }
}
