//! v1 tool part 状态机：running → completed / error
//! （Backend Modularization Task 4：从 `translate/mod.rs` 搬出，逻辑逐字不变）。
//!
//! `[TOOL FAILED]` 前缀的输出 → error 态；否则 completed 并带 `output`。
//! `input` 沿用上一次的值（除非是 null / `{}` / `""` 这类空值），`time.start`
//! 同理沿用，`time.end` 在完成时补。

use serde_json::{Value, json};

use crate::direct::shape;

use super::text::tool_input;

/// v1 tool part state while the tool is running.
pub fn tool_state_running(name: &str, args: Option<&str>) -> Value {
    json!({
        "status": "running",
        "input": tool_input(args.unwrap_or("")),
        "title": name,
        "metadata": {},
        "time": { "start": shape::now_ms() },
    })
}

/// v1 tool part state after completion; `[TOOL FAILED]` output → error state.
pub fn finished_state(prev: &Value, name: &str, args: Option<&str>, out: &str) -> Value {
    let start = prev
        .get("time")
        .and_then(|t| t.get("start"))
        .and_then(Value::as_u64)
        .unwrap_or_else(shape::now_ms);
    let base_input = match prev.get("input") {
        Some(v) if !v.is_null() && v != &json!({}) && v != &json!("") => v.clone(),
        _ => tool_input(args.unwrap_or("")),
    };
    let mut state = serde_json::Map::new();
    state.insert("input".into(), base_input);
    state.insert(
        "time".into(),
        json!({ "start": start, "end": shape::now_ms() }),
    );
    state.insert("metadata".into(), json!({}));
    if out.starts_with("[TOOL FAILED]") {
        state.insert("status".into(), json!("error"));
        state.insert("error".into(), json!(out));
    } else {
        state.insert("status".into(), json!("completed"));
        state.insert("output".into(), json!(out));
        state.insert("title".into(), json!(name));
    }
    Value::Object(state)
}
