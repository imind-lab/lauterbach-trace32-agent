//! 把差分出来的 material 喂进 `PartStream`（Backend Modularization Task 4：从
//! `agent/events.rs` 搬出，逻辑逐字不变）。
//!
//! text/reasoning → 流；function call → 一个 running tool part（按 call id 配对，
//! 无 call id 按名字 FIFO）；function response → 收口配对的那个 part（配不到就地
//! 建一个已完成的）+ 工具输出块。

use crate::adk::Event;
use serde_json::Value;
use serde_json::json;

use crate::direct::shape;
use crate::direct::translate::{
    PartStream, ToolPairing, clean_output, finished_state, tool_state_running,
};

use super::shape::{Diff, DiffState, part_to_v1, route_parts};

/// Consume one material item: text/reasoning → stream; function call → a
/// running tool part (paired by call id, FIFO by name); function response →
/// finish the paired part (or build a standalone completed part) + tool
/// output block.
async fn consume_material(stream: &mut PartStream, pairing: &mut ToolPairing, m: Diff) {
    match m {
        Diff::Text { kind, text } => {
            let mut p = stream.new_part(kind);
            p["text"] = json!(text);
            stream.add(p).await;
        }
        Diff::Part(part) => {
            let name = part
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let call_id = part
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let args = part.get("args").map(|v| v.to_string()).unwrap_or_default();
            let mut tp = stream.new_part("tool");
            tp["callID"] = json!(shape::new_id("call"));
            // 图标与工具名之间保留一个空格（`⚙ get_state`）。
            tp["tool"] = json!(format!(" {name}"));
            tp["state"] = tool_state_running(&name, Some(&args));
            pairing.register(&call_id, &name, tp.clone());
            stream.add(tp).await;
        }
        Diff::FunctionResponse {
            call_id,
            name,
            output,
        } => {
            let out = clean_output(&output);
            let prev = match pairing.take(&call_id, &name) {
                Some(mut prev) => {
                    let st = prev.get("state").cloned().unwrap_or_else(|| json!({}));
                    prev["state"] = finished_state(&st, &name, None, &out);
                    stream.update_part(&prev).await;
                    prev
                }
                None => {
                    // 配不到 → 就地建一个已完成 tool part。
                    let mut tp = stream.new_part("tool");
                    tp["callID"] = json!(shape::new_id("call"));
                    tp["tool"] = json!(format!(" {name}"));
                    tp["state"] =
                        finished_state(&tool_state_running(&name, None), &name, None, &out);
                    stream.add(tp.clone()).await;
                    tp
                }
            };
            stream.emit_tool_output(&prev, &out).await;
        }
    }
}

/// Translate one adk event into PartStream material and consume it.
pub async fn consume_event(
    stream: &mut PartStream,
    pairing: &mut ToolPairing,
    seen: &mut DiffState,
    event: &Event,
) {
    let parts: Vec<Value> = event
        .llm_response
        .content
        .as_ref()
        .map(|c| c.parts.iter().map(part_to_v1).collect())
        .unwrap_or_default();
    let material = route_parts(seen, event.llm_response.partial, &parts);
    for m in material {
        consume_material(stream, pairing, m).await;
    }
}
