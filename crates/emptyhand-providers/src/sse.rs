//! Server-sent events, as upstream's `iter_sse` reads them.

use std::io::BufRead;

use emptyhand_api::SendError;

use crate::util::stream_io;

pub struct SseReader<'a> {
    lines: &'a mut dyn BufRead,
    done: bool,
}

impl<'a> SseReader<'a> {
    pub fn new(lines: &'a mut dyn BufRead) -> Self {
        Self { lines, done: false }
    }

    /// The next (event, data) pair; None at the end of the stream. A failed read is a network error.
    pub fn next_event(&mut self) -> Result<Option<(Option<String>, String)>, SendError> {
        if self.done {
            return Ok(None);
        }
        let mut event: Option<String> = None;
        let mut data: Vec<String> = Vec::new();
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let (n, cut) = crate::http::read_line_max(&mut *self.lines, &mut buf, crate::http::LINE_MAX)
                .map_err(|e| stream_io(&e))?;
            if cut || data.iter().map(String::len).sum::<usize>() > crate::http::LINE_MAX {
                return Err(stream_io(&std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("an event larger than {} MB", crate::http::LINE_MAX >> 20),
                )));
            }
            if n == 0 {
                self.done = true;
                return Ok(if data.is_empty() { None } else { Some((event, data.join("\n"))) });
            }
            let raw = String::from_utf8_lossy(&buf);
            let line = raw.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                if !data.is_empty() {
                    return Ok(Some((event, data.join("\n"))));
                }
                event = None;
                continue;
            }
            if line.starts_with(':') {
                continue;
            }
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "event" => event = Some(value.to_string()),
                "data" => data.push(value.to_string()),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P8: an event line that never ends is refused at LINE_MAX, not held until memory runs out.
    #[test]
    fn an_event_that_never_ends_is_refused() {
        struct Endless;
        impl std::io::Read for Endless {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                buf.fill(b'a');
                Ok(buf.len())
            }
        }
        let mut lines = std::io::BufReader::new(std::io::Read::chain(&b"data: "[..], Endless));
        let mut r = SseReader::new(&mut lines);
        assert!(r.next_event().is_err());
    }

    #[test]
    fn events() {
        let raw = b"event: a\ndata: {\"x\":1}\n\n: comment\ndata: one\ndata: two\n\n\ndata: tail";
        let mut cur = std::io::Cursor::new(&raw[..]);
        let mut r = SseReader::new(&mut cur);
        assert_eq!(r.next_event().unwrap(), Some((Some("a".into()), "{\"x\":1}".into())));
        assert_eq!(r.next_event().unwrap(), Some((None, "one\ntwo".into())));
        assert_eq!(r.next_event().unwrap(), Some((None, "tail".into())));
        assert_eq!(r.next_event().unwrap(), None);
    }
}
