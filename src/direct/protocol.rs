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
}
