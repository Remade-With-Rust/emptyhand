//! Reading a transcript edit: how big the context is without image data, and whether an edit only viewed images
//! (added them, as the prompt tells the model to) rather than changing what the model had seen.

use base64::Engine as _;
use emptyhand_api::{Obj, Value, json, py};

pub const IMAGE_TOKENS_EST: i64 = 1500;
const IMAGE_TYPES: &[&str] = &["input_image", "image", "image_url"];
const VIEW_LABEL_CHARS: usize = 400;

fn is_image(v: &Value) -> bool {
    v.get("type").and_then(Value::as_str).is_some_and(|t| IMAGE_TYPES.contains(&t))
}

/// (JSON characters without image data, number of images).
pub fn text_size(items: &[Value]) -> (usize, usize) {
    fn strip(v: &Value, images: &mut usize) -> Value {
        match v {
            Value::Object(o) if is_image(v) => {
                *images += 1;
                json!({"type": o.get("type").cloned().unwrap_or(Value::Null)})
            }
            Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), strip(x, images))).collect()),
            Value::Array(a) => Value::Array(a.iter().map(|x| strip(x, images)).collect()),
            other => other.clone(),
        }
    }
    let mut images = 0;
    let stripped = strip(&Value::Array(items.to_vec()), &mut images);
    (py::dumps(&stripped, false).chars().count(), images)
}

/// The context after an edit, from the context before it (`t0` tokens): text scaled by its size, images counted.
pub fn estimate_tokens(t0: i64, before: &[Value], after: &[Value]) -> (Option<i64>, usize, usize) {
    let ((b, bi), (a, ai)) = (text_size(before), text_size(after));
    if t0 == 0 || b == 0 {
        return (None, bi, ai);
    }
    let text = (t0 - bi as i64 * IMAGE_TOKENS_EST).max(0) as f64;
    let est = text * a as f64 / b as f64 + ai as f64 * IMAGE_TOKENS_EST as f64;
    (Some(round_half_even(est)), bi, ai)
}

/// Python's `round()` to an integer.
pub fn round_half_even(x: f64) -> i64 {
    let r = x.round();
    if (x - x.trunc()).abs() == 0.5 && (r as i64) % 2 != 0 { (r - x.signum()) as i64 } else { r as i64 }
}

/// An image part's data (a data: URL, base64, or a URL).
pub fn image_payload(part: &Value) -> String {
    if part.get("type").and_then(Value::as_str) == Some("image") {
        let src = part.get("source").cloned().unwrap_or(json!({}));
        return py::str_or_empty(src.get("data").filter(|d| py::truthy(Some(d))).or(src.get("url")));
    }
    match part.get("image_url") {
        Some(Value::Object(o)) => py::str_or_empty(o.get("url")),
        other => py::str_or_empty(other),
    }
}

/// `{"kb", "w", "h"}` of a base64 image (width and height when the header gives them).
pub fn image_size(payload: &str) -> Obj {
    let b64 = if payload.starts_with("data:") { payload.split_once("base64,").map_or("", |(_, d)| d) } else { payload };
    let mut out = Obj::new();
    out.insert("kb".into(), json!(b64.len() * 3 / 4 / 1024));
    let head_len = b64.len().min(87_384);
    let mut head_b64 = b64[..head_len].to_string();
    while head_b64.len() % 4 != 0 {
        head_b64.push('=');
    }
    let Ok(head) = base64::engine::general_purpose::STANDARD.decode(head_b64.as_bytes()) else { return out };
    let be = |s: &[u8]| s.iter().fold(0u64, |a, b| a << 8 | u64::from(*b));
    let le = |s: &[u8]| s.iter().rev().fold(0u64, |a, b| a << 8 | u64::from(*b));
    if head.starts_with(b"\x89PNG\r\n\x1a\n") && head.len() >= 24 {
        out.insert("w".into(), json!(be(&head[16..20])));
        out.insert("h".into(), json!(be(&head[20..24])));
    } else if head.len() >= 10 && (head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a")) {
        out.insert("w".into(), json!(le(&head[6..8])));
        out.insert("h".into(), json!(le(&head[8..10])));
    } else if head.starts_with(b"\xff\xd8\xff") {
        let mut i = 2;
        while i + 9 < head.len() && head[i] == 0xFF {
            let marker = head[i + 1];
            let length = be(&head[i + 2..i + 4]) as usize;
            if (0xC0..=0xCF).contains(&marker) && ![0xC4, 0xC8, 0xCC].contains(&marker) {
                out.insert("h".into(), json!(be(&head[i + 5..i + 7])));
                out.insert("w".into(), json!(be(&head[i + 7..i + 9])));
                break;
            }
            i += 2 + length;
        }
    }
    out
}

#[derive(PartialEq)]
enum Tok {
    T(String),
    I(String),
    U(String),
    O(String),
}

fn other_tokens(o: &Obj, out: &mut Vec<Tok>) {
    let mut own: Vec<(&String, &Value)> = o.iter().filter(|(k, _)| *k != "content").collect();
    own.sort_by(|a, b| a.0.cmp(b.0));
    let own_obj: Obj = own.into_iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let user = own_obj.get("role").and_then(Value::as_str) == Some("user")
        && (matches!(own_obj.get("type"), None | Some(Value::Null))
            || own_obj.get("type").and_then(Value::as_str) == Some("message"));
    let dumped = py::dumps(&Value::Object(own_obj), false);
    out.push(if user { Tok::U(dumped) } else { Tok::O(dumped) });
    if let Some(c) = o.get("content") {
        edit_tokens(c, out);
    }
}

fn edit_tokens(v: &Value, out: &mut Vec<Tok>) {
    match v {
        Value::String(s) => out.push(Tok::T(s.clone())),
        Value::Array(a) => a.iter().for_each(|x| edit_tokens(x, out)),
        Value::Object(o) => {
            let t = o.get("type");
            if is_image(v) {
                out.push(Tok::I(image_payload(v)));
            } else if matches!(t, None | Some(Value::Null))
                || matches!(t.and_then(Value::as_str), Some("text" | "input_text" | "output_text"))
                    && o.get("text").is_some_and(Value::is_string)
                    && !o.contains_key("content")
            {
                if o.get("text").is_some_and(Value::is_string) && !o.contains_key("content") {
                    out.push(Tok::T(o["text"].as_str().unwrap_or("").to_string()));
                } else {
                    other_tokens(o, out);
                }
            } else {
                other_tokens(o, out);
            }
        }
        Value::Null => {}
        other => out.push(Tok::O(py::dumps(other, true))),
    }
}

/// When an edit only puts images into the transcript, the new images' sizes; None when it changed anything else.
pub fn viewed_images(before: &[Value], after: &[Value]) -> Option<Vec<Obj>> {
    let (mut a, mut b) = (Vec::new(), Vec::new());
    edit_tokens(&Value::Array(before.to_vec()), &mut a);
    edit_tokens(&Value::Array(after.to_vec()), &mut b);
    let had: Vec<&String> = a.iter().filter_map(|t| if let Tok::I(d) = t { Some(d) } else { None }).collect();
    let added: Vec<String> = b
        .iter()
        .filter_map(|t| if let Tok::I(d) = t { Some(d) } else { None })
        .filter(|d| !had.contains(d))
        .cloned()
        .collect();
    if added.is_empty() {
        return None;
    }
    let a: Vec<&Tok> = a.iter().filter(|t| !matches!(t, Tok::I(_))).collect();
    let b: Vec<&Tok> = b.iter().filter(|t| !matches!(t, Tok::I(_))).collect();
    let (mut i, mut label) = (0, 0);
    for t in b {
        if i < a.len() && t == a[i] {
            i += 1;
        } else if let Tok::T(s) = t {
            label += s.chars().count();
        } else if !matches!(t, Tok::U(_)) {
            return None;
        }
    }
    if i < a.len() || label > VIEW_LABEL_CHARS {
        return None;
    }
    Some(added.iter().map(|d| image_size(d)).collect())
}
