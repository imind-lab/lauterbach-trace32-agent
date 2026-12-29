//! adk `Event` → v1 part 的纯转换（Backend Modularization Task 4：从
//! `agent/events.rs` 搬出，逻辑逐字不变）。
//!
//! Probe 钉住的契约（`tests/adk_probe.rs`，默认 `StreamingMode::SSE`）：
//! - partial 事件带**每块增量**内容（每个 SSE chunk 一个 part，所以本身就是增量；
//!   工具调用只在 terminal 事件里发出）；
//! - terminal 事件（`partial: false`, `turn_complete`）带**累积快照**；工具结果
//!   以 `FunctionResponse` part 出现在后续事件上。
//!
//! 分工由此而来：partial（增量）part 直接进 `PartStream` 同时**推进 diff 状态的
//! 已报告前缀**（增量是片段，不是前一份的前缀，对增量做差分会毁掉状态）；
//! terminal（快照）part 走 `diff_parts`，只发状态还没报告过的部分。

use std::collections::BTreeSet;

use serde_json::Value;
use serde_json::json;

/// Material extracted from one event's parts, consumed by the turn loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Diff {
    /// Text (or reasoning) delta; `kind` is the v1 part type
    /// ("text" | "reasoning"), so the loop can pick the part type.
    Text { kind: &'static str, text: String },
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
fn emit_text(seen: &mut String, kind: &'static str, text: &str, out: &mut Vec<Diff>) {
    if text.starts_with(seen.as_str()) {
        let known = seen.chars().count();
        let delta: String = text.chars().skip(known).collect();
        if !delta.is_empty() {
            out.push(Diff::Text { kind, text: delta });
        }
    } else {
        out.push(Diff::Text {
            kind,
            text: text.to_string(),
        });
    }
    *seen = text.to_string();
}

/// Diff parts of a **terminal** (snapshot) event against `seen`, returning
/// only material not reported yet.
///
/// Partial events must not be routed here (see module docs): their parts are
/// already incremental and are fed straight into the `PartStream` via
/// [`route_parts`].
pub fn diff_parts(seen: &mut DiffState, parts: &[Value]) -> Vec<Diff> {
    let mut out = Vec::new();
    for part in parts {
        match part.get("type").and_then(Value::as_str) {
            Some("text") => emit_text(&mut seen.text_prefix, "text", text_of(part), &mut out),
            Some("reasoning") => emit_text(
                &mut seen.reasoning_prefix,
                "reasoning",
                text_of(part),
                &mut out,
            ),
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

/// Route one event's parts through the diff state, returning the material
/// for the PartStream.
///
/// Partial (delta) events: each part is emitted in full **and** the seen
/// prefixes advance — otherwise the terminal snapshot of the same stream
/// re-emits everything (an empty prefix matches any text). Function call ids
/// are recorded too, so a terminal replay of a partial-emitted call is
/// deduplicated.
///
/// Terminal (snapshot) events: delegate to [`diff_parts`].
pub fn route_parts(seen: &mut DiffState, partial: bool, parts: &[Value]) -> Vec<Diff> {
    if !partial {
        return diff_parts(seen, parts);
    }
    let mut out = Vec::new();
    for part in parts {
        match part.get("type").and_then(Value::as_str) {
            Some("text") => {
                let t = text_of(part);
                seen.text_prefix.push_str(t);
                out.push(Diff::Text {
                    kind: "text",
                    text: t.to_string(),
                });
            }
            Some("reasoning") => {
                let t = text_of(part);
                seen.reasoning_prefix.push_str(t);
                out.push(Diff::Text {
                    kind: "reasoning",
                    text: t.to_string(),
                });
            }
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
