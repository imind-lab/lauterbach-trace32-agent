//! NDJSON direct-protocol codec (FR-5).

use serde_json::Value;

/// Encode a frame as compact JSON followed by `\n`.
///
/// Non-ASCII is preserved as-is (serde_json does not escape it by default).
pub fn encode(frame: &Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(frame).unwrap_or_else(|_| b"null".to_vec());
    bytes.push(b'\n');
    bytes
}

/// Decode a single line into a frame. Empty/failed parses yield `None`.
pub fn decode_line(line: &str) -> Option<Value> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str(trimmed).ok()
}

/// Split a byte buffer into lossy-UTF-8 lines.
///
/// Splits on `\n`, decoding invalid UTF-8 as U+FFFD. A trailing segment without
/// a newline is still emitted; empty lines are dropped.
pub fn split_lines(bytes: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    for chunk in bytes.split(|&b| b == b'\n') {
        if chunk.is_empty() {
            continue;
        }
        out.push(String::from_utf8_lossy(chunk).into_owned());
    }
    out
}

/// Incremental, lossy UTF-8 stdin line reader (FR-8.3).
///
/// `read_line` on a `BufReader<String>` returns `Err(InvalidData)` for malformed
/// UTF-8, which would break the frame loop and strand the TUI. This accumulates
/// raw *bytes* and only decodes once a `\n` arrives, replacing bad bytes with
/// U+FFFD — so one bad byte can never end the frame stream (CLAUDE.md
/// 「stdin 逐行 UTF-8 解码」).
///
/// Returns `true` when a complete line was pulled out, `false` when more bytes
/// are needed. A lone `\r` is not treated as a terminator (it would split a
/// multi-byte sequence); only `\n` ends a line.
pub struct LossyLineReader {
    buf: Vec<u8>,
}

impl LossyLineReader {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Append raw bytes read from stdin.
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Pop the next complete line (newline stripped), decoding lossily.
    ///
    /// `None` means "no full line yet — read more". Empty lines are skipped so
    /// the caller never sees a bare newline.
    pub fn next_line(&mut self) -> Option<String> {
        let nl = self.buf.iter().position(|&b| b == b'\n')?;
        let line: Vec<u8> = self.buf.drain(..=nl).collect();
        let line = &line[..line.len() - 1]; // strip the '\n'
        if line.is_empty() {
            return self.next_line();
        }
        Some(String::from_utf8_lossy(line).into_owned())
    }

    /// Decode and return any trailing partial line at EOF, or `None` if the
    /// buffer is empty. Called once after the reader reports EOF.
    pub fn finish(&mut self) -> Option<String> {
        if self.buf.is_empty() {
            return None;
        }
        let tail = std::mem::take(&mut self.buf);
        Some(String::from_utf8_lossy(&tail).into_owned())
    }
}

impl Default for LossyLineReader {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn encode_compact_newline_and_chinese() {
        let b = encode(&json!({"kind":"event","frame":{"payload":{"text":"寄存器"}}}));
        assert_eq!(*b.last().unwrap(), b'\n');
        let s = String::from_utf8(b).unwrap();
        assert!(s.contains("寄存器")); // not \u escapes
        assert!(!s.contains(": ")); // compact separators
    }

    #[test]
    fn decode_bad_returns_none() {
        assert!(decode_line("").is_none());
        assert!(decode_line("   ").is_none());
        assert!(decode_line("{not json").is_none());
        assert!(decode_line("{\"kind\":\"quit\"}").is_some());
    }

    #[test]
    fn split_lines_handles_tail_and_invalid_utf8() {
        let mut v = b"{\"a\":1}\n{\"b\":2}\n".to_vec();
        v.extend_from_slice(&[0xff, b'\n']); // invalid byte line
        let lines = split_lines(&v);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "{\"a\":1}");
        assert_eq!(lines[1], "{\"b\":2}");
        assert!(lines[2].contains('\u{FFFD}')); // replaced, not panicked

        // A trailing segment with no newline is still yielded.
        let tail = split_lines(b"{\"a\":1}\n{\"b\":2}");
        assert_eq!(tail, vec!["{\"a\":1}".to_string(), "{\"b\":2}".to_string()]);
    }

    #[test]
    fn lossy_reader_survives_gbk_bytes_without_breaking_stream() {
        // CLAUDE.md: the Chinese-system GBK case. A frame whose path carries
        // raw GBK bytes must decode lossily, NOT abort the frame loop.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(br#"{"kind":"rest","id":"1","path":""#);
        bytes.extend_from_slice(&[0xC4, 0xE3, 0xC6, 0xF7]); // 寄存器 in GBK
        bytes.extend_from_slice(b"\"}\n");
        bytes.extend_from_slice(br#"{"kind":"quit"}"#);
        bytes.push(b'\n');

        let mut r = LossyLineReader::new();
        r.push(&bytes);

        let mut lines = Vec::new();
        while let Some(l) = r.next_line() {
            lines.push(l);
        }
        assert_eq!(lines.len(), 2, "both frames must survive the bad bytes");
        assert!(
            lines[0].contains("\u{FFFD}"),
            "bad bytes replaced: {}",
            lines[0]
        );
        assert!(
            lines[0].contains("\"id\":\"1\""),
            "frame intact: {}",
            lines[0]
        );
        assert_eq!(lines[1], "{\"kind\":\"quit\"}", "quit still reachable");
    }

    #[test]
    fn lossy_reader_handles_lines_split_across_reads() {
        // A frame can arrive split across two stdin reads, mid-multibyte-char:
        // chunk 1 ends between 寄 and 存, so the char must be reassembled, not
        // decoded as two U+FFFD.
        let mut r = LossyLineReader::new();
        r.push("{\"path\":\"寄".as_bytes()); // ends mid-UTF-8
        assert_eq!(r.next_line(), None, "no newline yet -> need more bytes");
        r.push("器录\"}\n".as_bytes());
        let line = r.next_line().expect("complete after second chunk");
        assert!(
            line.contains("寄器录"),
            "multibyte chars reassembled, not lossy: {line}"
        );
        assert!(!line.contains('\u{FFFD}'), "no replacement chars: {line}");
    }

    #[test]
    fn lossy_reader_finish_yields_trailing_partial_line() {
        let mut r = LossyLineReader::new();
        r.push(br#"{"kind":"rest","id":"9""#); // no trailing \n
        assert_eq!(r.next_line(), None);
        let tail = r.finish().expect("EOF partial line is still a line");
        assert!(tail.contains("\"id\":\"9\""));
        assert_eq!(r.finish(), None, "finish is idempotent on empty buffer");
    }

    #[test]
    fn lossy_reader_skips_blank_lines() {
        let mut r = LossyLineReader::new();
        r.push(b"\n\n{\"a\":1}\n\n");
        assert_eq!(r.next_line(), Some("{\"a\":1}".to_string()));
        assert_eq!(r.next_line(), None);
    }
}
