//! Server-sent events parsing.
//!
//! `SseParser` turns arbitrarily split byte chunks into complete `data:`
//! payloads, following the WHATWG event-stream rules that matter for model
//! APIs: fields are `name: value`, one leading space after the colon is
//! stripped, multiple `data:` lines of one event are joined with `\n`, blank
//! lines dispatch, and comment (`:`) and `event:`/`id:`/`retry:` lines are
//! ignored.
//!
//! [`ModelClient::complete_streamed`](crate::ModelClient::complete_streamed)
//! feeds provider response bytes through this parser, so a stream can be split
//! at any byte boundary without losing or reordering a frame.

/// Incremental parser for `text/event-stream` data payloads.
#[derive(Debug, Default)]
pub struct SseParser {
    buffer: Vec<u8>,
    data: Vec<String>,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one raw byte chunk and returns every event that completed in it.
    /// Chunks may split lines, events, and multi-byte UTF-8 sequences anywhere.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buffer.extend_from_slice(chunk);

        let mut lines = Vec::new();
        let mut consumed = 0;
        while let Some(offset) = self.buffer[consumed..]
            .iter()
            .position(|&byte| byte == b'\n')
        {
            let end = consumed + offset;
            lines.push(String::from_utf8_lossy(&self.buffer[consumed..end]).into_owned());
            consumed = end + 1;
        }
        self.buffer.drain(..consumed);

        lines
            .iter()
            .filter_map(|line| self.handle_line(line))
            .collect()
    }

    /// Flushes a final event that was not terminated by a blank line.
    pub fn finish(&mut self) -> Vec<String> {
        let mut events = Vec::new();

        if !self.buffer.is_empty() {
            let rest = std::mem::take(&mut self.buffer);
            let line = String::from_utf8_lossy(&rest).into_owned();
            if let Some(event) = self.handle_line(&line) {
                events.push(event);
            }
        }
        if let Some(event) = self.dispatch() {
            events.push(event);
        }

        events
    }

    fn handle_line(&mut self, line: &str) -> Option<String> {
        let line = line.strip_suffix('\r').unwrap_or(line);

        if line.is_empty() {
            return self.dispatch();
        }
        if line.starts_with(':') {
            return None;
        }

        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        if field == "data" {
            self.data.push(value.to_string());
        }

        None
    }

    fn dispatch(&mut self) -> Option<String> {
        if self.data.is_empty() {
            return None;
        }
        let payload = std::mem::take(&mut self.data).join("\n");
        if payload.is_empty() {
            return None;
        }
        Some(payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_an_event_split_across_chunks() {
        let mut parser = SseParser::new();

        assert_eq!(parser.feed(b"data: hel"), Vec::<String>::new());
        assert_eq!(parser.feed(b"lo\n\n"), vec!["hello".to_string()]);
    }

    #[test]
    fn parses_multiple_events_in_one_chunk() {
        let mut parser = SseParser::new();

        assert_eq!(
            parser.feed(b"data: a\n\ndata: b\n\n"),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn joins_multiple_data_lines_with_newlines() {
        let mut parser = SseParser::new();

        assert_eq!(
            parser.feed(b"data: one\ndata: two\n\n"),
            vec!["one\ntwo".to_string()]
        );
    }

    #[test]
    fn ignores_comments_and_non_data_fields() {
        let mut parser = SseParser::new();

        assert_eq!(
            parser.feed(b": keepalive\nevent: message\nid: 7\nretry: 100\ndata: x\n\n"),
            vec!["x".to_string()]
        );
    }

    #[test]
    fn handles_crlf_line_endings() {
        let mut parser = SseParser::new();

        assert_eq!(parser.feed(b"data: x\r\n\r\n"), vec!["x".to_string()]);
    }

    #[test]
    fn handles_a_blank_line_split_across_chunks() {
        let mut parser = SseParser::new();

        assert_eq!(parser.feed(b"data: x\n"), Vec::<String>::new());
        assert_eq!(parser.feed(b"\n"), vec!["x".to_string()]);
    }

    #[test]
    fn empty_data_is_not_dispatched() {
        let mut parser = SseParser::new();

        assert_eq!(parser.feed(b"\n\n"), Vec::<String>::new());
        assert_eq!(parser.feed(b"data\n\n"), Vec::<String>::new());
        assert_eq!(parser.feed(b"data: \n\n"), Vec::<String>::new());
    }

    #[test]
    fn data_values_may_contain_colons() {
        let mut parser = SseParser::new();

        assert_eq!(
            parser.feed(b"data: {\"a\":1}\n\n"),
            vec!["{\"a\":1}".to_string()]
        );
    }

    #[test]
    fn keeps_incomplete_utf8_until_the_line_completes() {
        let mut parser = SseParser::new();
        let event = "data: 你好\n\n";
        let bytes = event.as_bytes();

        // Split in the middle of the three-byte `你` codepoint.
        assert_eq!(parser.feed(&bytes[..7]), Vec::<String>::new());
        assert_eq!(parser.feed(&bytes[7..]), vec!["你好".to_string()]);
    }

    #[test]
    fn finish_flushes_an_unterminated_event() {
        let mut parser = SseParser::new();

        assert_eq!(parser.feed(b"data: tail"), Vec::<String>::new());
        assert_eq!(parser.finish(), vec!["tail".to_string()]);
        assert_eq!(parser.finish(), Vec::<String>::new());
    }
}
