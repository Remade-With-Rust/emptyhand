//! Regular expressions as the port uses them: Python `re` patterns, run by rusty_expressions (Oniguruma remade, no C)
//! in its Perl dialect over UTF-8, which matches Python's semantics for every pattern here.

use std::ops::Range;

use rusty_expressions::{MatchParam, Options, Regex, Syntax};

pub struct Re {
    re: Regex,
}

impl Re {
    /// Compile *pattern*; `icase` is `re.I`, `dotall` is `re.S`. Patterns are fixed in the source, so a bad one is a
    /// bug, caught by the tests that use it.
    pub fn new(pattern: &str, icase: bool, dotall: bool) -> Self {
        let mut opts = Options::NONE;
        if icase {
            opts = opts | Options::IGNORECASE;
        }
        if dotall {
            opts = opts | Options::MULTILINE; // Oniguruma's MULTILINE is "dot matches newline"
        }
        let re = Regex::new_str(&python_anchors(pattern), opts, Syntax::perl())
            .unwrap_or_else(|e| panic!("invalid built-in pattern {pattern:?}: {e:?}"));
        Self { re }
    }

    /// `re.search(pattern, hay)` is not None.
    pub fn is_match(&self, hay: &str) -> bool {
        self.find(hay).is_some()
    }

    /// The first match's span.
    pub fn find(&self, hay: &str) -> Option<Range<usize>> {
        self.captures(hay).and_then(|c| c.into_iter().next().flatten())
    }

    /// All groups of the first match (group 0 is the whole match).
    pub fn captures(&self, hay: &str) -> Option<Vec<Option<Range<usize>>>> {
        self.captures_at(hay, 0)
    }

    pub fn captures_at(&self, hay: &str, at: usize) -> Option<Vec<Option<Range<usize>>>> {
        if at > hay.len() {
            return None;
        }
        match self.re.search_range_param(hay.as_bytes(), at, hay.len(), &MatchParam::default()) {
            Ok(Some(region)) => Some(region.captures),
            _ => None,
        }
    }

    /// `re.sub(pattern, f, hay)`: every non-overlapping match replaced by `f(groups)`.
    pub fn replace_all(&self, hay: &str, mut f: impl FnMut(&[Option<&str>]) -> String) -> String {
        let mut out = String::with_capacity(hay.len());
        let mut last = 0;
        let mut at = 0;
        while at <= hay.len() {
            let Some(caps) = self.captures_at(hay, at) else { break };
            let Some(whole) = caps.first().cloned().flatten() else { break };
            let groups: Vec<Option<&str>> = caps.iter().map(|c| c.clone().map(|r| &hay[r])).collect();
            out.push_str(&hay[last..whole.start]);
            out.push_str(&f(&groups));
            last = whole.end;
            at = if whole.end == whole.start {
                // an empty match: step one character so the scan advances
                match hay[whole.end..].chars().next() {
                    Some(c) => {
                        let next = whole.end + c.len_utf8();
                        out.push_str(&hay[whole.end..next]);
                        last = next;
                        next
                    }
                    None => break,
                }
            } else {
                whole.end
            };
        }
        out.push_str(&hay[last.min(hay.len())..]);
        out
    }
}

/// Python's `^` and `$` (without `re.M`) are the start of the text and its end or a final newline; Oniguruma's are line
/// anchors. Unescaped ones outside a character class become `\A` and `\Z`.
fn python_anchors(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 4);
    let mut chars = pattern.chars();
    let mut class = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                out.push(c);
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            '[' if !class => {
                class = true;
                out.push(c);
            }
            ']' if class => {
                class = false;
                out.push(c);
            }
            '^' if !class => out.push_str("\\A"),
            '$' if !class => out.push_str("\\Z"),
            c => out.push(c),
        }
    }
    out
}

/// A lazily compiled pattern in a static.
#[macro_export]
macro_rules! re {
    ($pat:expr) => {
        $crate::re!($pat, false, false)
    };
    ($pat:expr, $icase:expr) => {
        $crate::re!($pat, $icase, false)
    };
    ($pat:expr, $icase:expr, $dotall:expr) => {{
        static RE: ::std::sync::OnceLock<$crate::rx::Re> = ::std::sync::OnceLock::new();
        RE.get_or_init(|| $crate::rx::Re::new($pat, $icase, $dotall))
    }};
}

#[cfg(test)]
mod tests {
    #[test]
    fn python_like() {
        assert!(re!(r"\bimage data\b.*\b(?:invalid|decode)\b", true).is_match("Bad IMAGE DATA could not decode"));
        assert!(!re!(r"^abc").is_match("x\nabc"));
        assert!(re!(r"^(?:a|b)c$").is_match("bc\n"));
        assert!(re!(r"[^x]$").is_match("ab"));
        assert!(re!(r"<title>(.*?)</title>", true, true).is_match("<TITLE>a\nb</title>"));
        assert_eq!(
            re!(r"\d+\.\d min").replace_all("1.5 min and 22.0 min", |_| "<T> min".into()),
            "<T> min and <T> min"
        );
        assert_eq!(re!(r"x*").replace_all("abc", |_| "-".into()), "-a-b-c-");
    }
}
