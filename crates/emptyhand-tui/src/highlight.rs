//! Code in a reply in the palette's own few colours, so it reads the same on a dark and on a light terminal:
//! keywords in the accent, strings green, numbers amber, comments dim and slanted, everything else as text. A line
//! at a time and by token kind only: enough to read code by, not a parser. Unnamed and plain-text blocks are drawn in
//! the code colour, as upstream draws them.

use crate::text::{Spans, St};

fn keywords(lang: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    // (keywords, line comment markers)
    Some(match lang {
        "python" | "py" | "python3" => (
            &[
                "def", "class", "return", "if", "elif", "else", "for", "while", "in", "not", "and", "or", "import",
                "from", "as", "with", "try", "except", "finally", "raise", "yield", "lambda", "pass", "break",
                "continue", "is", "None", "True", "False", "async", "await", "global", "nonlocal", "del", "assert",
                "match", "case",
            ],
            &["#"],
        ),
        "rust" | "rs" => (
            &[
                "fn", "let", "mut", "pub", "struct", "enum", "impl", "trait", "use", "mod", "match", "if", "else",
                "for", "while", "loop", "in", "return", "self", "Self", "crate", "super", "where", "as", "const",
                "static", "move", "ref", "true", "false", "async", "await", "dyn", "type", "unsafe", "break",
                "continue", "Some", "None", "Ok", "Err",
            ],
            &["//"],
        ),
        "javascript" | "js" | "typescript" | "ts" | "jsx" | "tsx" => (
            &[
                "function",
                "const",
                "let",
                "var",
                "return",
                "if",
                "else",
                "for",
                "while",
                "of",
                "in",
                "new",
                "class",
                "extends",
                "import",
                "from",
                "export",
                "default",
                "async",
                "await",
                "try",
                "catch",
                "finally",
                "throw",
                "typeof",
                "instanceof",
                "null",
                "undefined",
                "true",
                "false",
                "this",
                "interface",
                "type",
                "switch",
                "case",
                "break",
                "continue",
            ],
            &["//"],
        ),
        "go" | "golang" => (
            &[
                "func",
                "package",
                "import",
                "return",
                "if",
                "else",
                "for",
                "range",
                "var",
                "const",
                "type",
                "struct",
                "interface",
                "map",
                "chan",
                "go",
                "defer",
                "select",
                "switch",
                "case",
                "default",
                "nil",
                "true",
                "false",
                "break",
                "continue",
            ],
            &["//"],
        ),
        "c" | "cpp" | "c++" | "h" | "hpp" | "java" | "cs" | "csharp" | "kotlin" | "swift" => (
            &[
                "int",
                "char",
                "void",
                "return",
                "if",
                "else",
                "for",
                "while",
                "do",
                "struct",
                "class",
                "public",
                "private",
                "protected",
                "static",
                "const",
                "new",
                "delete",
                "true",
                "false",
                "null",
                "nullptr",
                "include",
                "using",
                "namespace",
                "import",
                "package",
                "final",
                "var",
                "val",
                "fun",
                "let",
                "func",
                "switch",
                "case",
                "break",
                "continue",
                "this",
            ],
            &["//"],
        ),
        "bash" | "sh" | "shell" | "zsh" | "console" | "shellsession" => (
            &[
                "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "while", "case", "esac", "function",
                "return", "export", "local", "echo", "cd",
            ],
            &["#"],
        ),
        "json" | "jsonc" => (&["true", "false", "null"], &["//"]),
        "toml" | "yaml" | "yml" | "ini" => (&["true", "false"], &["#"]),
        "sql" => (
            &[
                "select", "from", "where", "insert", "into", "update", "delete", "create", "table", "join", "on",
                "and", "or", "not", "null", "as", "group", "by", "order", "limit", "values", "set", "SELECT", "FROM",
                "WHERE", "INSERT", "INTO", "UPDATE", "DELETE", "CREATE", "TABLE", "JOIN", "ON", "AND", "OR", "NOT",
                "NULL", "AS", "GROUP", "BY", "ORDER", "LIMIT", "VALUES", "SET",
            ],
            &["--"],
        ),
        "diff" | "patch" => (&[], &[]),
        _ => return None,
    })
}

/// One line of code in a block of language `lang`, as spans.
pub fn line(lang: &str, code: &str) -> Spans {
    let lang = lang.to_ascii_lowercase();
    if matches!(lang.as_str(), "" | "text" | "default" | "plaintext" | "plain" | "txt") {
        return vec![(St::fg("code"), code.to_string())];
    }
    if lang == "diff" || lang == "patch" {
        let st = if code.starts_with('+') {
            St::fg("add")
        } else if code.starts_with('-') {
            St::fg("del")
        } else if code.starts_with("@@") {
            St::fg("accent")
        } else {
            St::PLAIN
        };
        return vec![(st, code.to_string())];
    }
    let Some((words, comments)) = keywords(&lang) else {
        return vec![(St::PLAIN, code.to_string())];
    };
    let mut out: Spans = Vec::new();
    let mut push = |st: St, t: &str| {
        if t.is_empty() {
            return;
        }
        if let Some((s, last)) = out.last_mut()
            && *s == st
        {
            last.push_str(t);
            return;
        }
        out.push((st, t.to_string()));
    };
    let chars: Vec<(usize, char)> = code.char_indices().collect();
    let mut k = 0;
    while k < chars.len() {
        let (at, ch) = chars[k];
        let rest = &code[at..];
        if let Some(_m) = comments.iter().find(|m| rest.starts_with(**m)) {
            push(St::fg("dim").italic(), rest);
            break;
        }
        if ch == '"' || ch == '\'' || ch == '`' {
            let mut j = k + 1;
            while j < chars.len() && chars[j].1 != ch {
                if chars[j].1 == '\\' {
                    j += 1;
                }
                j += 1;
            }
            let end = chars.get(j + 1).map_or(code.len(), |c| c.0);
            push(St::fg("str"), &code[at..end]);
            k = j + 1;
            continue;
        }
        if ch.is_ascii_digit() && (k == 0 || !(chars[k - 1].1.is_alphanumeric() || chars[k - 1].1 == '_')) {
            let mut j = k;
            while j < chars.len() && (chars[j].1.is_ascii_alphanumeric() || chars[j].1 == '.' || chars[j].1 == '_') {
                j += 1;
            }
            let end = chars.get(j).map_or(code.len(), |c| c.0);
            push(St::fg("num"), &code[at..end]);
            k = j;
            continue;
        }
        if ch.is_alphabetic() || ch == '_' {
            let mut j = k;
            while j < chars.len() && (chars[j].1.is_alphanumeric() || chars[j].1 == '_') {
                j += 1;
            }
            let end = chars.get(j).map_or(code.len(), |c| c.0);
            let word = &code[at..end];
            let next = chars.get(j).map(|c| c.1);
            let st = if words.contains(&word) {
                St::fg("accent")
            } else if next == Some('(') {
                St::fg("code")
            } else {
                St::PLAIN
            };
            push(st, word);
            k = j;
            continue;
        }
        push(St::PLAIN, &code[at..at + ch.len_utf8()]);
        k += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keywords_strings_numbers_and_comments_are_told_apart() {
        let spans = line("python", "def f(x): return 'a' + 1  # note");
        let kinds: Vec<(St, &str)> = spans.iter().map(|(s, t)| (*s, t.as_str())).collect();
        assert!(kinds.contains(&(St::fg("accent"), "def")));
        assert!(kinds.contains(&(St::fg("str"), "'a'")));
        assert!(kinds.contains(&(St::fg("num"), "1")));
        assert!(kinds.contains(&(St::fg("dim").italic(), "# note")));
        assert_eq!(spans.iter().map(|(_, t)| t.as_str()).collect::<String>(), "def f(x): return 'a' + 1  # note");
    }
}
