//! `json.loads` with CPython's exact error messages. Where a parse error reaches the model (a tool call with invalid
//! arguments, an edited transcript.json or config.json that does not load), upstream shows `str(JSONDecodeError)`;
//! this produces the same text, e.g. `Unterminated string starting at: line 1 column 13 (char 12)`.
//!
//! Semantics follow CPython's scanner: whitespace is space, tab, newline and return; `NaN`, `Infinity` and
//! `-Infinity` are accepted (and become null, which JSON values cannot hold otherwise); a duplicate key keeps its first
//! position with the last value; a lone surrogate escape becomes U+FFFD.

use serde_json::{Map, Number, Value};

struct P<'a> {
    s: &'a [char],
}

type R<T> = Result<T, (String, usize)>;

const STOP: &str = "\u{0}stop"; // StopIteration: no value starts here

impl P<'_> {
    fn ws(&self, mut i: usize) -> usize {
        while i < self.s.len() && matches!(self.s[i], ' ' | '\t' | '\n' | '\r') {
            i += 1;
        }
        i
    }

    fn starts(&self, i: usize, lit: &str) -> bool {
        let n = lit.chars().count();
        i + n <= self.s.len() && self.s[i..i + n].iter().copied().eq(lit.chars())
    }

    fn value(&self, i: usize) -> R<(Value, usize)> {
        let Some(&c) = self.s.get(i) else { return Err((STOP.into(), i)) };
        match c {
            '"' => self.string(i + 1).map(|(s, e)| (Value::String(s), e)),
            '{' => self.object(i + 1),
            '[' => self.array(i + 1),
            'n' if self.starts(i, "null") => Ok((Value::Null, i + 4)),
            't' if self.starts(i, "true") => Ok((Value::Bool(true), i + 4)),
            'f' if self.starts(i, "false") => Ok((Value::Bool(false), i + 5)),
            _ => {
                if let Some(r) = self.number(i) {
                    return Ok(r);
                }
                if c == 'N' && self.starts(i, "NaN") {
                    Ok((Value::Null, i + 3))
                } else if c == 'I' && self.starts(i, "Infinity") {
                    Ok((Value::Null, i + 8))
                } else if c == '-' && self.starts(i, "-Infinity") {
                    Ok((Value::Null, i + 9))
                } else {
                    Err((STOP.into(), i))
                }
            }
        }
    }

    /// `(-?(?:0|[1-9][0-9]*))(\.[0-9]+)?([eE][-+]?[0-9]+)?`
    fn number(&self, i: usize) -> Option<(Value, usize)> {
        let s = self.s;
        let mut j = i;
        if s.get(j) == Some(&'-') {
            j += 1;
        }
        match s.get(j) {
            Some('0') => j += 1,
            Some(c) if c.is_ascii_digit() => {
                while s.get(j).is_some_and(char::is_ascii_digit) {
                    j += 1;
                }
            }
            _ => return None,
        }
        let int_end = j;
        let mut is_float = false;
        if s.get(j) == Some(&'.') && s.get(j + 1).is_some_and(char::is_ascii_digit) {
            j += 1;
            while s.get(j).is_some_and(char::is_ascii_digit) {
                j += 1;
            }
            is_float = true;
        }
        if matches!(s.get(j), Some('e' | 'E')) {
            let mut k = j + 1;
            if matches!(s.get(k), Some('+' | '-')) {
                k += 1;
            }
            if s.get(k).is_some_and(char::is_ascii_digit) {
                while s.get(k).is_some_and(char::is_ascii_digit) {
                    k += 1;
                }
                j = k;
                is_float = true;
            }
        }
        let text: String = s[i..j].iter().collect();
        let v = if is_float {
            text.parse::<f64>().ok().and_then(Number::from_f64).map_or(Value::Null, Value::Number)
        } else if let Ok(n) = text.parse::<i64>() {
            Value::Number(n.into())
        } else if let Ok(n) = text.parse::<u64>() {
            Value::Number(n.into())
        } else {
            text.parse::<f64>().ok().and_then(Number::from_f64).map_or(Value::Null, Value::Number)
        };
        let _ = int_end;
        Some((v, j))
    }

    fn string(&self, mut end: usize) -> R<(String, usize)> {
        let begin = end - 1;
        let s = self.s;
        let mut out = String::new();
        loop {
            let Some(&c) = s.get(end) else { return Err(("Unterminated string starting at".into(), begin)) };
            match c {
                '"' => return Ok((out, end + 1)),
                '\\' => {
                    let Some(&esc) = s.get(end + 1) else {
                        return Err(("Unterminated string starting at".into(), begin));
                    };
                    if esc == 'u' {
                        let hex4 = |at: usize| -> Option<u32> {
                            if at + 4 > s.len() {
                                return None;
                            }
                            let h: String = s[at..at + 4].iter().collect();
                            if h.chars().all(|c| c.is_ascii_hexdigit()) {
                                u32::from_str_radix(&h, 16).ok()
                            } else {
                                None
                            }
                        };
                        let Some(u) = hex4(end + 2) else { return Err(("Invalid \\uXXXX escape".into(), end + 1)) };
                        let mut next = end + 6;
                        let ch = if (0xD800..0xDC00).contains(&u)
                            && s.get(next) == Some(&'\\')
                            && s.get(next + 1) == Some(&'u')
                        {
                            match hex4(next + 2) {
                                Some(lo) if (0xDC00..0xE000).contains(&lo) => {
                                    next += 6;
                                    char::from_u32(0x10000 + ((u - 0xD800) << 10) + (lo - 0xDC00))
                                }
                                _ => None,
                            }
                        } else {
                            char::from_u32(u)
                        };
                        out.push(ch.unwrap_or('\u{FFFD}'));
                        end = next;
                    } else {
                        let ch = match esc {
                            '"' => '"',
                            '\\' => '\\',
                            '/' => '/',
                            'b' => '\u{8}',
                            'f' => '\u{c}',
                            'n' => '\n',
                            'r' => '\r',
                            't' => '\t',
                            _ => return Err(("Invalid \\escape".into(), end)),
                        };
                        out.push(ch);
                        end += 2;
                    }
                }
                c if (c as u32) < 0x20 => return Err(("Invalid control character at".into(), end)),
                c => {
                    out.push(c);
                    end += 1;
                }
            }
        }
    }

    fn object(&self, start: usize) -> R<(Value, usize)> {
        let mut map = Map::new();
        let mut end = self.ws(start);
        match self.s.get(end) {
            Some('}') => return Ok((Value::Object(map), end + 1)),
            Some('"') => {}
            _ => return Err(("Expecting property name enclosed in double quotes".into(), end)),
        }
        loop {
            let (key, e) = self.string(end + 1)?;
            end = self.ws(e);
            if self.s.get(end) != Some(&':') {
                return Err(("Expecting ':' delimiter".into(), end));
            }
            end = self.ws(end + 1);
            let (val, e) =
                self.value(end).map_err(|(m, i)| if m == STOP { ("Expecting value".into(), i) } else { (m, i) })?;
            map.insert(key, val);
            end = self.ws(e);
            match self.s.get(end) {
                Some('}') => return Ok((Value::Object(map), end + 1)),
                Some(',') => {}
                _ => return Err(("Expecting ',' delimiter".into(), end)),
            }
            end = self.ws(end + 1);
            if self.s.get(end) != Some(&'"') {
                return Err(("Expecting property name enclosed in double quotes".into(), end));
            }
        }
    }

    fn array(&self, start: usize) -> R<(Value, usize)> {
        let mut out = Vec::new();
        let mut end = self.ws(start);
        if self.s.get(end) == Some(&']') {
            return Ok((Value::Array(out), end + 1));
        }
        loop {
            let (val, e) =
                self.value(end).map_err(|(m, i)| if m == STOP { ("Expecting value".into(), i) } else { (m, i) })?;
            out.push(val);
            end = self.ws(e);
            match self.s.get(end) {
                Some(']') => return Ok((Value::Array(out), end + 1)),
                Some(',') => {}
                _ => return Err(("Expecting ',' delimiter".into(), end)),
            }
            end = self.ws(end + 1);
        }
    }
}

/// `json.loads(text)`; the error is `str(JSONDecodeError)`.
pub fn loads(text: &str) -> Result<Value, String> {
    let chars: Vec<char> = text.chars().collect();
    let fail = |msg: &str, pos: usize| {
        let before = &chars[..pos.min(chars.len())];
        let line = before.iter().filter(|c| **c == '\n').count() + 1;
        let col = match before.iter().rposition(|c| *c == '\n') {
            Some(nl) => pos - nl,
            None => pos + 1,
        };
        format!("{msg}: line {line} column {col} (char {pos})")
    };
    if chars.first() == Some(&'\u{feff}') {
        return Err(fail("Unexpected UTF-8 BOM (decode using utf-8-sig)", 0));
    }
    let p = P { s: &chars };
    let start = p.ws(0);
    let (v, end) = p.value(start).map_err(|(m, i)| fail(if m == STOP { "Expecting value" } else { &m }, i))?;
    let end = p.ws(end);
    if end != chars.len() {
        return Err(fail("Extra data", end));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Recorded from CPython 3.11 (`json.loads`, C scanner): input, then the error or the parsed value as JSON.
    const CASES: &[(&str, &str)] = &[
        ("{\"command\": \"echo", "Unterminated string starting at: line 1 column 13 (char 12)"),
        ("{\"command\": ", "Expecting value: line 1 column 13 (char 12)"),
        ("", "Expecting value: line 1 column 1 (char 0)"),
        ("  ", "Expecting value: line 1 column 3 (char 2)"),
        ("[1, 2", "Expecting ',' delimiter: line 1 column 6 (char 5)"),
        ("{\"a\" 1}", "Expecting ':' delimiter: line 1 column 6 (char 5)"),
        ("{\"a\": 1 \"b\": 2}", "Expecting ',' delimiter: line 1 column 9 (char 8)"),
        ("{a: 1}", "Expecting property name enclosed in double quotes: line 1 column 2 (char 1)"),
        ("{\"a\": 1,}", "Expecting property name enclosed in double quotes: line 1 column 9 (char 8)"),
        ("[1,]", "Expecting value: line 1 column 4 (char 3)"),
        ("[1 2]", "Expecting ',' delimiter: line 1 column 4 (char 3)"),
        ("\"abc\\x\"", "Invalid \\escape: line 1 column 5 (char 4)"),
        ("\"a\u{1}b\"", "Invalid control character at: line 1 column 3 (char 2)"),
        ("{\"a\": tru}", "Expecting value: line 1 column 7 (char 6)"),
        ("nul", "Expecting value: line 1 column 1 (char 0)"),
        ("1 2", "Extra data: line 1 column 3 (char 2)"),
        ("{} x", "Extra data: line 1 column 4 (char 3)"),
        ("\"\\u12\"", "Invalid \\uXXXX escape: line 1 column 3 (char 2)"),
        ("[", "Expecting value: line 1 column 2 (char 1)"),
        ("{", "Expecting property name enclosed in double quotes: line 1 column 2 (char 1)"),
        ("{\"a\":", "Expecting value: line 1 column 6 (char 5)"),
        ("\"abc", "Unterminated string starting at: line 1 column 1 (char 0)"),
        ("\n\n  [1,\n 2", "Expecting ',' delimiter: line 4 column 3 (char 10)"),
        ("-", "Expecting value: line 1 column 1 (char 0)"),
        ("1.", "Extra data: line 1 column 2 (char 1)"),
        ("01", "Extra data: line 1 column 2 (char 1)"),
        ("[1,\n\"\\q\"]", "Invalid \\escape: line 2 column 2 (char 5)"),
        ("{\"\u{e9}\": \"\u{fc}", "Unterminated string starting at: line 1 column 7 (char 6)"),
        ("[1, 2]]", "Extra data: line 1 column 7 (char 6)"),
        ("\"\\\"", "Unterminated string starting at: line 1 column 1 (char 0)"),
        ("[-]", "Expecting value: line 1 column 2 (char 1)"),
        ("{\"x\": [1, {\"y\": }]}", "Expecting value: line 1 column 17 (char 16)"),
        ("\u{feff}[]", "Unexpected UTF-8 BOM (decode using utf-8-sig): line 1 column 1 (char 0)"),
    ];

    #[test]
    fn cpython_messages() {
        for (input, want) in CASES {
            assert_eq!(loads(input).unwrap_err(), *want, "input {input:?}");
        }
    }

    #[test]
    fn values() {
        assert_eq!(loads("{\"a\":1}\n\n").unwrap(), serde_json::json!({"a": 1}));
        assert_eq!(loads("{\"a\":1, \"a\":2, \"b\":3}").unwrap(), serde_json::json!({"a": 2, "b": 3}));
        assert_eq!(
            loads("[true, false, null, -0, 1e5, 2.5]").unwrap(),
            serde_json::json!([true, false, null, 0, 100000.0, 2.5])
        );
        assert_eq!(loads("\"\\ud83d\\ude00 \\u00e9\"").unwrap(), serde_json::json!("\u{1F600} \u{e9}"));
        assert_eq!(loads("NaN").unwrap(), Value::Null);
    }
}
