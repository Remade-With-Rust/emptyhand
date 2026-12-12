//! Regular expressions for the ports of `md.js` and `app.js`: the house engine (rusty_expressions, Oniguruma remade),
//! which reads the JavaScript patterns as they are (look-behind included). Patterns are compiled once per thread.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use rusty_expressions::{MatchParam, Options, Regex, Region, Syntax};

thread_local! {
    static CACHE: RefCell<HashMap<(String, bool), Rc<Regex>>> = RefCell::new(HashMap::new());
}

fn compile(pattern: &str, icase: bool) -> Rc<Regex> {
    CACHE.with(|c| {
        let key = (pattern.to_string(), icase);
        if let Some(r) = c.borrow().get(&key) {
            return Rc::clone(r);
        }
        let opts = if icase { Options::IGNORECASE } else { Options::NONE };
        let r = Rc::new(Regex::new_str(pattern, opts, Syntax::ONIGURUMA).unwrap_or_else(|e| panic!("bad pattern {pattern}: {e:?}")));
        c.borrow_mut().insert(key, Rc::clone(&r));
        r
    })
}

/// A match: its range and its groups' ranges, in bytes of the text searched.
pub struct M<'a> {
    pub text: &'a str,
    pub range: Range<usize>,
    pub groups: Vec<Option<Range<usize>>>,
}

impl<'a> M<'a> {
    pub fn all(&self) -> &'a str {
        &self.text[self.range.clone()]
    }

    /// Group `i`, None when it did not take part.
    pub fn get(&self, i: usize) -> Option<&'a str> {
        self.groups.get(i).cloned().flatten().map(|r| &self.text[r])
    }

    pub fn g(&self, i: usize) -> &'a str {
        self.get(i).unwrap_or("")
    }
}

#[derive(Clone)]
pub struct Re {
    re: Rc<Regex>,
}

impl Re {
    pub fn new(pattern: &str) -> Self {
        Self { re: compile(pattern, false) }
    }

    pub fn icase(pattern: &str) -> Self {
        Self { re: compile(pattern, true) }
    }

    fn found<'a>(&self, text: &'a str, region: Region) -> M<'a> {
        let n = self.re.capture_count();
        let groups = (0..=n).map(|i| region.get(i)).collect();
        M { text, range: region.range(), groups }
    }

    /// The first match at or after byte `from` (the engine's own search).
    pub fn find_at<'a>(&self, text: &'a str, from: usize) -> Option<M<'a>> {
        let region = self.re.search_range_param(text.as_bytes(), from, text.len(), &MatchParam::default()).ok().flatten()?;
        Some(self.found(text, region))
    }

    pub fn find<'a>(&self, text: &'a str) -> Option<M<'a>> {
        self.find_at(text, 0)
    }

    pub fn test(&self, text: &str) -> bool {
        self.find(text).is_some()
    }

    /// A match that starts exactly at `at` (JavaScript's sticky flag; `onig_match`).
    pub fn sticky<'a>(&self, text: &'a str, at: usize) -> Option<M<'a>> {
        if at > text.len() {
            return None;
        }
        let region = self.re.find_at(text.as_bytes(), at).ok().flatten()?;
        Some(self.found(text, region))
    }

    /// Every match replaced by what `f` makes of it (a global `String.replace` with a function).
    pub fn replace_all(&self, text: &str, mut f: impl FnMut(&M) -> String) -> String {
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        let mut last = 0;
        while at <= text.len() {
            let Some(m) = self.find_at(text, at) else { break };
            out.push_str(&text[last..m.range.start]);
            out.push_str(&f(&m));
            last = m.range.end;
            at = if m.range.is_empty() { next_char(text, m.range.end) } else { m.range.end };
            if m.range.is_empty() && m.range.end < text.len() {
                out.push_str(&text[m.range.end..at]);
                last = at;
            }
        }
        out.push_str(&text[last.min(text.len())..]);
        out
    }

    /// `String.split` with a pattern that has groups: the pieces between matches, and the groups in between.
    pub fn split_keep(&self, text: &str) -> Vec<String> {
        let mut out = Vec::new();
        let (mut at, mut last) = (0, 0);
        while at < text.len() {
            let Some(m) = self.find_at(text, at) else { break };
            if m.range.is_empty() {
                at = next_char(text, at);
                continue;
            }
            out.push(text[last..m.range.start].to_string());
            for g in 1..m.groups.len() {
                out.push(m.g(g).to_string());
            }
            last = m.range.end;
            at = m.range.end;
        }
        out.push(text[last..].to_string());
        out
    }
}

fn next_char(text: &str, at: usize) -> usize {
    text[at..].chars().next().map_or(at + 1, |c| at + c.len_utf8())
}
