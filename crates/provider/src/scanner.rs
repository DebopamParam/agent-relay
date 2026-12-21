//! `UsageScanner` from server.py: finds the usage blocks in a provider's SSE stream without
//! keeping the stream. The bytes themselves pass through untouched; this only reads alongside.

use crate::Provider;
use serde_json::{Map, Value};
use std::borrow::Cow;

/// Finds the usage blocks in a provider's SSE stream without keeping the stream.
#[derive(Debug)]
pub struct UsageScanner {
    provider: Provider,
    buffer: Vec<u8>,
    usage: Map<String, Value>,
    finished: bool,
    failed: bool,
}

impl UsageScanner {
    /// A block longer than this without an end is dropped, as in server.py.
    pub const LIMIT: usize = 8 * 1024 * 1024;

    pub fn new(provider: Provider) -> UsageScanner {
        UsageScanner {
            provider,
            buffer: Vec::new(),
            usage: Map::new(),
            finished: false,
            failed: false,
        }
    }

    fn markers(&self) -> &'static [&'static [u8]] {
        match self.provider {
            Provider::Codex => &[
                b"response.completed",
                b"response.incomplete",
                b"response.failed",
                b"error",
            ],
            Provider::Claude => &[
                b"message_start",
                b"message_delta",
                b"message_stop",
                b"error",
            ],
            Provider::Antigravity => &[b"usageMetadata", b"finishReason", b"error", b"blockReason"],
        }
    }

    /// Feeds the next piece of the stream.
    ///
    /// Python re-normalises `\r\n` over the whole buffer on every call; this normalises only
    /// the new bytes and the one before them, which is the same for any stream that does not
    /// contain `\r\r\n` split across feeds.
    pub fn feed(&mut self, chunk: &[u8]) {
        // Keep the buffer local so parse can borrow each block while updating the scanner.
        let mut buf = std::mem::take(&mut self.buffer);
        let start = buf.len().saturating_sub(1);
        buf.extend_from_slice(chunk);
        normalize_crlf(&mut buf, start);
        let mut cursor = 0;
        let mut from = start.saturating_sub(1);
        while let Some(pos) = find(&buf[from..], b"\n\n").map(|p| p + from) {
            let block = &buf[cursor..pos];
            if self.markers().iter().any(|m| find(block, m).is_some()) {
                self.parse(block);
            }
            cursor = pos + 2;
            from = cursor;
        }
        if buf.len() - cursor > Self::LIMIT {
            buf.clear();
        } else if cursor != 0 {
            buf.drain(..cursor);
        }
        if buf.capacity() > Self::LIMIT {
            let target = if buf.len() <= Self::LIMIT / 2 {
                buf.len()
            } else {
                Self::LIMIT
            };
            buf.shrink_to(target);
        }
        self.buffer = buf;
    }

    fn parse(&mut self, block: &[u8]) {
        let mut data: Option<Cow<'_, [u8]>> = None;
        for line in block.split(|b| *b == b'\n') {
            if let Some(name) = line.strip_prefix(b"event:") {
                self.failed |= strip(name) == b"error";
            } else if let Some(value) = line.strip_prefix(b"data:") {
                let value = strip(value);
                if let Some(joined) = &mut data {
                    let bytes = joined.to_mut();
                    bytes.push(b'\n');
                    bytes.extend_from_slice(value);
                } else {
                    data = Some(Cow::Borrowed(value));
                }
            }
        }
        if let Some(data) = data {
            self.parse_json(&data);
        }
    }

    /// Records quota usage in a non-streaming Gemini reply.
    pub fn parse_json(&mut self, data: &[u8]) {
        let Ok(Value::Object(event)) = serde_json::from_slice::<Value>(data) else {
            return;
        };
        let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
        // Inspect event fields only. Never interpret text deltas or tool arguments as errors.
        if kind == "error"
            || (self.provider == Provider::Codex && kind == "response.failed")
            || event.get("error").is_some_and(Value::is_object)
        {
            self.failed = true;
            return;
        }
        if matches!(
            (self.provider, kind),
            (
                Provider::Codex,
                "response.completed" | "response.incomplete"
            ) | (Provider::Claude, "message_stop")
        ) {
            self.finished = true;
        }
        if self.provider == Provider::Antigravity
            && (event
                .get("promptFeedback")
                .and_then(|p| p.get("blockReason"))
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
                || event
                    .get("candidates")
                    .and_then(Value::as_array)
                    .is_some_and(|candidates| {
                        candidates.iter().any(|c| {
                            c.get("finishReason")
                                .and_then(Value::as_str)
                                .is_some_and(|s| !s.is_empty() && s != "FINISH_REASON_UNSPECIFIED")
                        })
                    }))
        {
            self.finished = true;
        }
        let usage = match self.provider {
            Provider::Codex => match event.get("response") {
                Some(Value::Object(response)) => response.get("usage"),
                _ => None,
            },
            Provider::Claude
                if event.get("type").and_then(Value::as_str) == Some("message_start") =>
            {
                match event.get("message") {
                    Some(Value::Object(message)) => message.get("usage"),
                    _ => None,
                }
            }
            Provider::Claude => event.get("usage"),
            Provider::Antigravity => event.get("usageMetadata"),
        };
        if let Some(Value::Object(usage)) = usage {
            // Claude sends input counts at the start and the final output count at the end.
            for (k, v) in usage {
                self.usage.insert(k.clone(), v.clone());
            }
        }
    }

    /// On a complete non-streaming response, parse the body buffered by feed.
    pub fn finish_json(&mut self) {
        let body = std::mem::take(&mut self.buffer);
        self.parse_json(&body);
    }

    /// Whether the provider's last event of an answer passed (`response.completed` or
    /// `response.incomplete`, `message_stop`): the client has the whole answer, even if the
    /// stream itself did not end yet.
    pub fn finished(&self) -> bool {
        self.finished && !self.failed
    }

    /// A provider error inside HTTP 200 takes precedence over any later completion marker.
    pub fn failed(&self) -> bool {
        self.failed
    }

    /// (input tokens including cached, cached input tokens, output tokens)
    pub fn tokens(&self) -> (i64, i64, i64) {
        let n = |key: &str| py_int(self.usage.get(key)).unwrap_or(0);
        match self.provider {
            Provider::Antigravity => (
                n("promptTokenCount"),
                n("cachedContentTokenCount"),
                n("candidatesTokenCount").saturating_add(n("thoughtsTokenCount")),
            ),
            Provider::Codex => {
                let cached = match self.usage.get("input_tokens_details") {
                    Some(Value::Object(details)) => py_int_cast(details.get("cached_tokens")),
                    _ => 0,
                };
                (n("input_tokens"), cached, n("output_tokens"))
            }
            Provider::Claude => {
                let cached = n("cache_read_input_tokens");
                (
                    n("input_tokens")
                        .saturating_add(cached)
                        .saturating_add(n("cache_creation_input_tokens")),
                    cached,
                    n("output_tokens"),
                )
            }
        }
    }
}

/// `v if isinstance(v, int) else 0`: integers and booleans (a Python bool is an int).
fn py_int(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Number(n) if n.is_i64() => n.as_i64(),
        Value::Number(n) if n.is_u64() => Some(i64::MAX),
        _ => None,
    }
}

/// `int(x or 0)` for Codex's cached count. Python truncates floats and parses numeric
/// strings, and raises on anything else; here anything else counts as 0.
fn py_int_cast(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(n)) if n.is_f64() => {
            let f = n.as_f64().unwrap_or(0.0);
            if f.is_finite() {
                f.trunc() as i64
            } else {
                0
            }
        }
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        other => py_int(other).unwrap_or(0),
    }
}

fn strip(mut s: &[u8]) -> &[u8] {
    let ws = |b: &u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c);
    while s.first().is_some_and(ws) {
        s = &s[1..];
    }
    while s.last().is_some_and(ws) {
        s = &s[..s.len() - 1];
    }
    s
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|w| w[0] == needle[0] && w == needle)
}

/// Replaces `\r\n` with `\n` in `buf[start..]`, left to right, without overlap.
fn normalize_crlf(buf: &mut Vec<u8>, start: usize) {
    let Some(first) = find(&buf[start..], b"\r\n") else {
        return;
    };
    let mut write = start + first;
    let mut read = write;
    while read < buf.len() {
        if buf[read] == b'\r' && buf.get(read + 1) == Some(&b'\n') {
            read += 1;
        }
        buf[write] = buf[read];
        write += 1;
        read += 1;
    }
    buf.truncate(write);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_split_matches_whole_events_and_partial_tail() {
        for (provider, events, tokens) in [
            (
                Provider::Codex,
                r#"data: {"type":"response.output_text.delta","delta":"error"}

data: {"type":"response.completed",
data: "response":{"usage":{"input_tokens":12,"input_tokens_details":{"cached_tokens":4},"output_tokens":3}}}"#,
                (12, 4, 3),
            ),
            (
                Provider::Claude,
                r#"data: {"type":"message_start","message":{"usage":{"input_tokens":7,"cache_read_input_tokens":2,"cache_creation_input_tokens":1}}}

data: {"type":"message_delta","usage":{"output_tokens":5}}

data: {"type":"message_stop"}"#,
                (10, 2, 5),
            ),
            (
                Provider::Antigravity,
                r#"data: {"candidates":[{"finishReason":"STOP"}],
data: "usageMetadata":{"promptTokenCount":10,"cachedContentTokenCount":3,"candidatesTokenCount":4,"thoughtsTokenCount":6}}"#,
                (10, 3, 10),
            ),
        ] {
            for error in ["", "event: error\ndata: {}\n\n"] {
                let stream = format!("{error}{events}\n\ndata: partial").replace('\n', "\r\n");
                let bytes = stream.as_bytes();
                let mut whole = UsageScanner::new(provider);
                whole.feed(bytes);
                assert_eq!(whole.tokens(), tokens);
                assert_eq!(whole.finished(), error.is_empty());
                assert_eq!(whole.failed(), !error.is_empty());
                assert_eq!(whole.buffer, b"data: partial");
                for split in 0..=bytes.len() {
                    let mut s = UsageScanner::new(provider);
                    s.feed(&bytes[..split]);
                    s.feed(&bytes[split..]);
                    assert_eq!(s.usage, whole.usage);
                    assert_eq!(s.finished(), whole.finished());
                    assert_eq!(s.failed(), whole.failed());
                    assert_eq!(s.buffer, whole.buffer);
                }
            }
        }
    }

    #[test]
    fn codex_usage_from_the_completed_event() {
        let mut s = UsageScanner::new(Provider::Codex);
        s.feed(b"event: response.created\ndata: {\"type\":\"response.created\"}\n\n");
        s.feed(
            b"event: response.completed\r\ndata: {\"type\":\"response.completed\",\"response\":",
        );
        assert!(!s.finished());
        s.feed(b"{\"usage\":{\"input_tokens\":100,\"input_tokens_details\":{\"cached_tokens\":40},\"output_tokens\":7}}}\r\n\r\n");
        assert_eq!(s.tokens(), (100, 40, 7));
        assert!(s.finished());
    }

    #[test]
    fn only_the_last_event_finishes_an_answer() {
        // A text that names the event is not the event.
        let mut s = UsageScanner::new(Provider::Codex);
        s.feed(
            b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"response.completed\"}\n\n",
        );
        assert!(!s.finished());
        s.feed(b"data: {\"type\":\"response.incomplete\",\"response\":{}}\n\n");
        assert!(s.finished());
        let mut s = UsageScanner::new(Provider::Claude);
        s.feed(b"event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":4}}\n\n");
        assert!(!s.finished());
        s.feed(b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n");
        assert!(s.finished());
        assert_eq!(s.tokens(), (0, 0, 4));
    }

    #[test]
    fn split_stream_errors_are_sticky_and_do_not_match_generated_text() {
        for (provider, error) in [
            (
                Provider::Codex,
                r#"{"type":"response.failed","response":{"error":{"code":"server_error"}}}"#,
            ),
            (
                Provider::Codex,
                r#"{"type":"error","code":"rate_limit_exceeded"}"#,
            ),
            (
                Provider::Claude,
                r#"{"type":"error","error":{"type":"overloaded_error"}}"#,
            ),
            (Provider::Antigravity, r#"{"error":{"code":503}}"#),
        ] {
            let mut s = UsageScanner::new(provider);
            s.feed(b"data: {\"delta\":\"error response.failed\",\"nested\":{\"error\":{}}}\n\n");
            assert!(!s.failed());
            for byte in format!("data: {error}\r\n\r\n").as_bytes() {
                s.feed(&[*byte]);
            }
            assert!(s.failed());
            s.feed(b"data: {\"type\":\"response.completed\"}\n\n");
            assert!(!s.finished());
        }
        let mut s = UsageScanner::new(Provider::Claude);
        s.feed(b"event: error\ndata: {}\n\n");
        assert!(s.failed());
    }

    #[test]
    fn incomplete_sse_blocks_are_not_terminal() {
        let mut s = UsageScanner::new(Provider::Codex);
        s.feed(b"data: {\"type\":\"response.completed\"}\n");
        assert!(!s.finished());
        let mut s = UsageScanner::new(Provider::Antigravity);
        s.feed(b"data: {\"candidates\":[{\"finishReason\":null}]}\n\n");
        assert!(!s.finished());
        s.feed(b"data: {\"promptFeedback\":{\"blockReason\":\"SAFETY\"}}\n\n");
        assert!(s.finished());
    }

    #[test]
    fn claude_usage_merges_start_and_delta() {
        let mut s = UsageScanner::new(Provider::Claude);
        s.feed(b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"cache_read_input_tokens\":30,\"cache_creation_input_tokens\":5,\"output_tokens\":1}}}\n\n");
        s.feed(b"event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":42}}\n\n");
        assert_eq!(s.tokens(), (45, 30, 42));
    }

    #[test]
    fn an_endless_block_is_dropped() {
        let mut s = UsageScanner::new(Provider::Claude);
        s.feed(&vec![b'x'; UsageScanner::LIMIT + 1]);
        assert!(s.buffer.is_empty());
    }

    #[test]
    fn antigravity_sse_and_unary_usage_include_thoughts_and_finish_reason() {
        let mut sse = UsageScanner::new(Provider::Antigravity);
        sse.feed(b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hi\"}]}}],\"usageMetadata\":{\"promptTokenCount\":120,\"cachedContentTokenCount\":30,\"candidatesTokenCount\":5,\"thoughtsTokenCount\":15}}\n\n");
        assert!(!sse.finished());
        sse.feed(b"data: {\"candidates\":[{\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":120,\"cachedContentTokenCount\":30,\"candidatesTokenCount\":25,\"thoughtsTokenCount\":40}}\n\n");
        assert!(sse.finished());
        assert_eq!(sse.tokens(), (120, 30, 65));

        let mut unary = UsageScanner::new(Provider::Antigravity);
        unary.feed(b"{\"candidates\":[{\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":50,\"cachedContentTokenCount\":10,\"candidatesTokenCount\":8,\"thoughtsTokenCount\":12}}");
        unary.finish_json();
        assert!(unary.finished());
        assert_eq!(unary.tokens(), (50, 10, 20));
    }

    #[test]
    fn large_incomplete_block_above_half_limit_does_not_shrink_thrash() {
        let mut s = UsageScanner::new(Provider::Antigravity);
        let chunk = vec![b'a'; 64 * 1024];
        // Feed 5.5 MiB without a block boundary: buffer stays <= LIMIT without quadratic shrink thrashing.
        for _ in 0..88 {
            s.feed(&chunk);
            assert!(s.buffer.capacity() <= UsageScanner::LIMIT);
        }
        assert_eq!(s.buffer.len(), 88 * 64 * 1024);
        // Crossing LIMIT drops the oversized block and reclaims capacity.
        let tail = vec![b'a'; UsageScanner::LIMIT - s.buffer.len() + 1];
        s.feed(&tail);
        assert!(s.buffer.is_empty());
        assert!(s.buffer.capacity() <= UsageScanner::LIMIT);
    }
}
