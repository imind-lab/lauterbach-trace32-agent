//! Diff-based event translator (M3 Task 9): turns the parts of each adk
//! `Event` into material for the v1 `PartStream` (Task 10's turn loop).
//!
//! Probe-pinned contract (`tests/adk_probe.rs`, defaults `StreamingMode::SSE`):
//! - partial events carry **per-chunk delta** content (one part per SSE
//!   chunk, so each is already incremental);
//! - the terminal event (`partial: false`, `turn_complete`) carries the
//!   **accumulated snapshot** with provider metadata `content_complete: true`.
//!
//! Division of labor that follows from the probe:
//! - the turn loop feeds parts of **partial** events straight into the
//!   `PartStream` — they are already incremental and a diff would only
//!   corrupt them (a delta's text is a fragment, not a prefix of the
//!   previous one);
//! - the loop routes **terminal** (snapshot) parts through `diff_parts`,
//!   which emits only what the diff state has not reported yet: tails of
//!   text/reasoning parts that extend the already-reported prefix, and call
//!   ids not seen before. A replayed snapshot yields nothing.

use std::collections::BTreeSet;

use serde_json::Value;
use serde_json::json;

/// Material extracted from one event's parts, consumed by the turn loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Diff {
    /// Text (or reasoning) delta; the caller decides part type by context.
    Text(String),
    /// A whole new part snapshot (function_call and similar).
    Part(Value),
    /// A tool result surfaced as a FunctionResponse part.
    FunctionResponse {
        call_id: String,
        name: String,
        output: String,
    },
}

/// Seen-state for one assistant message's terminal-snapshot diffs.
#[derive(Debug, Default)]
pub struct DiffState {
    /// Last `text` snapshot content already reported (prefix for tails).
    text_prefix: String,
    /// Last `reasoning` snapshot content already reported.
    reasoning_prefix: String,
    /// Function call ids already reported (terminal replay guard).
    reported_calls: BTreeSet<String>,
    /// Function response ids already reported.
    reported_responses: BTreeSet<String>,
}

/// Convert an adk `Part` into a v1-shaped part map for the TUI.
pub fn part_to_v1(part: &crate::adk::Part) -> Value {
    match part {
        crate::adk::Part::Text { text } => json!({ "type": "text", "text": text }),
        crate::adk::Part::Thinking { thinking, .. } => {
            json!({ "type": "reasoning", "text": thinking })
        }
        crate::adk::Part::FunctionCall { name, args, id, .. } => json!({
            "type": "function_call",
            "id": id.clone().unwrap_or_default(),
            "name": name,
            "args": args,
        }),
        crate::adk::Part::FunctionResponse {
            function_response,
            id,
            ..
        } => json!({
            "type": "function_response",
            "id": id.clone().unwrap_or_default(),
            "name": function_response.name,
            "output": function_response.response.to_string(),
        }),
        _ => json!({ "type": "unknown" }),
    }
}

/// Emit the un-seen tail of a text/reasoning part: parts that start with the
/// already-reported prefix are merges of things we streamed (or a replay) and
/// only their tail is new; anything else is a new segment, emitted in full.
fn emit_text(seen: &mut String, text: &str, out: &mut Vec<Diff>) {
    if text.starts_with(seen.as_str()) {
        let known = seen.chars().count();
        let delta: String = text.chars().skip(known).collect();
        if !delta.is_empty() {
            out.push(Diff::Text(delta));
        }
    } else {
        out.push(Diff::Text(text.to_string()));
    }
    *seen = text.to_string();
}

/// Diff parts of a **terminal** (snapshot) event against `seen`, returning
/// only material not reported yet.
///
/// Partial events must not be routed here (see module docs): their parts are
/// already incremental and are fed straight into the `PartStream`.
pub fn diff_parts(seen: &mut DiffState, parts: &[Value]) -> Vec<Diff> {
    let mut out = Vec::new();
    for part in parts {
        match part.get("type").and_then(Value::as_str) {
            Some("text") => emit_text(&mut seen.text_prefix, text_of(part), &mut out),
            Some("reasoning") => emit_text(&mut seen.reasoning_prefix, text_of(part), &mut out),
            Some("function_call") => {
                let cid = part.get("id").and_then(Value::as_str).unwrap_or("");
                if cid.is_empty() || seen.reported_calls.insert(cid.to_string()) {
                    out.push(Diff::Part(part.clone()));
                }
            }
            Some("function_response") => {
                let cid = part.get("id").and_then(Value::as_str).unwrap_or("");
                if cid.is_empty() || seen.reported_responses.insert(cid.to_string()) {
                    out.push(Diff::FunctionResponse {
                        call_id: cid.to_string(),
                        name: part
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        output: part
                            .get("output")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    });
                }
            }
            _ => {}
        }
    }
    out
}

fn text_of(part: &Value) -> &str {
    part.get("text").and_then(Value::as_str).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_part(text: &str) -> Value {
        json!({ "type": "text", "text": text })
    }

    fn call_part(id: &str, name: &str) -> Value {
        json!({ "type": "function_call", "id": id, "name": name, "args": {} })
    }

    fn response_part(id: &str, name: &str, output: &str) -> Value {
        json!({ "type": "function_response", "id": id, "name": name, "output": output })
    }

    #[test]
    fn diff_parts_only_reports_new_content() {
        let mut seen = DiffState::default();
        let parts = json!([{ "type": "text", "text": "ab" }]);
        let parts: Vec<Value> = parts.as_array().unwrap().clone();
        let d1 = diff_parts(&mut seen, &parts);
        assert_eq!(d1, vec![Diff::Text("ab".into())]);

        // 累积快照 2：文本增量 "cd" + 新 function_call。
        let parts2 = json!([
            { "type": "text", "text": "abcd" },
            { "type": "function_call", "id": "call_1", "name": "get_state", "args": {} }
        ]);
        let parts2: Vec<Value> = parts2.as_array().unwrap().clone();
        let d2 = diff_parts(&mut seen, &parts2);
        assert_eq!(
            d2,
            vec![Diff::Text("cd".into()), Diff::Part(parts2[1].clone())]
        );
        // 只报变更：文本增量 + 新 function_call。
    }

    #[test]
    fn diff_parts_new_segment_after_reported_text_emits_whole() {
        // 工具轮之后的新文本段：不与旧前缀衔接 → 全量报，prefix 切换。
        let mut seen = DiffState::default();
        let _ = diff_parts(&mut seen, &[text_part("第一段")]);
        let d = diff_parts(&mut seen, &[text_part("第二段开头")]);
        assert_eq!(d, vec![Diff::Text("第二段开头".into())]);
        // 第二段的后续快照按新前缀截尾。
        let d3 = diff_parts(&mut seen, &[text_part("第二段开头详细")]);
        assert_eq!(d3, vec![Diff::Text("详细".into())]);
    }

    #[test]
    fn diff_parts_snapshot_replay_is_idempotent_after_deltas() {
        // 终端快照重放（或与增量已报内容一致）→ 不重报。
        let mut seen = DiffState::default();
        let _ = diff_parts(&mut seen, &[text_part("ab")]);
        let d = diff_parts(&mut seen, &[text_part("ab")]);
        assert_eq!(d, Vec::<Diff>::new(), "相同快照重放不重报");
    }

    #[test]
    fn diff_parts_snapshot_tail_after_longer_text() {
        // 快照文本比已报前缀更长 → 只报尾增量。
        let mut seen = DiffState::default();
        let _ = diff_parts(&mut seen, &[text_part("ab")]);
        let d = diff_parts(&mut seen, &[text_part("abcd")]);
        assert_eq!(d, vec![Diff::Text("cd".into())]);
    }

    #[test]
    fn diff_parts_function_call_id_dedupes_in_snapshot() {
        // 同一 function_call 在快照里重放 → 只报一次。
        let mut seen = DiffState::default();
        let parts = vec![call_part("call_1", "get_state")];
        let d1 = diff_parts(&mut seen, &parts);
        assert_eq!(d1, vec![Diff::Part(parts[0].clone())]);
        let d2 = diff_parts(&mut seen, &parts);
        assert_eq!(d2, Vec::<Diff>::new(), "同一 call id 不重复报");
    }

    #[test]
    fn diff_parts_function_response_maps_to_material() {
        let mut seen = DiffState::default();
        let parts = vec![response_part("call_1", "get_state", "1")];
        let d = diff_parts(&mut seen, &parts);
        assert_eq!(
            d,
            vec![Diff::FunctionResponse {
                call_id: "call_1".into(),
                name: "get_state".into(),
                output: "1".into(),
            }]
        );
        // 重放 → 空。
        let d2 = diff_parts(&mut seen, &parts);
        assert_eq!(d2, Vec::<Diff>::new());
    }

    #[test]
    fn diff_parts_mixed_snapshot_first_visit_reports_all() {
        let mut seen = DiffState::default();
        let parts = vec![
            call_part("call_1", "go"),
            text_part("正在执行…"),
            response_part("call_1", "go", "ok"),
        ];
        let d = diff_parts(&mut seen, &parts);
        assert_eq!(
            d,
            vec![
                Diff::Part(parts[0].clone()),
                Diff::Text("正在执行…".into()),
                Diff::FunctionResponse {
                    call_id: "call_1".into(),
                    name: "go".into(),
                    output: "ok".into(),
                },
            ]
        );
    }

    #[test]
    fn diff_parts_reasoning_and_text_keep_separate_prefixes() {
        let mut seen = DiffState::default();
        let part = |t: &str| json!({ "type": "reasoning", "text": t });
        let _ = diff_parts(&mut seen, &[part("想"), text_part("话")]);
        let d = diff_parts(&mut seen, &[part("想到"), text_part("话多")]);
        assert_eq!(
            d,
            vec![Diff::Text("到".into()), Diff::Text("多".into())],
            "reasoning 与 text 各自截尾"
        );
    }

    #[test]
    fn part_to_v1_converts_adk_parts() {
        use crate::adk::Part;
        let p = part_to_v1(&Part::Text { text: "hi".into() });
        assert_eq!(p["type"], "text");
        assert_eq!(p["text"], "hi");

        let p = part_to_v1(&Part::Thinking {
            thinking: "想".into(),
            signature: None,
        });
        assert_eq!(p["type"], "reasoning");
        assert_eq!(p["text"], "想");

        let p = part_to_v1(&Part::FunctionCall {
            name: "get_state".into(),
            args: json!({}),
            id: Some("call_1".into()),
            thought_signature: None,
        });
        assert_eq!(p["type"], "function_call");
        assert_eq!(p["id"], "call_1");
        assert_eq!(p["name"], "get_state");

        let p = part_to_v1(&Part::FunctionResponse {
            function_response: crate::adk::FunctionResponseData::new("get_state", json!(1)),
            id: Some("call_1".into()),
            annotations: None,
        });
        assert_eq!(p["type"], "function_response");
        assert_eq!(p["name"], "get_state");
        assert_eq!(p["output"], "1");
    }
}
