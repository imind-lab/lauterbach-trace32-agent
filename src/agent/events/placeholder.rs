//! 占位 part 的改写与发布（Backend Modularization Task 4：从
//! `agent/events.rs` 搬出，逻辑逐字不变）。
//!
//! 占位 part 是回合生命周期的可见状态：启动中 → 就绪 → 错误。它住在 part 表里，
//! 所以改写要就地替换那一条并发布 `message.part.updated`（参考实现改的是同一个
//! 别名字典；这里 cell 里的副本是后续 hydrate 的事实来源）。

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::direct::rest::{Core, Events, SessionStore};

/// The session's model selection (`{providerID, modelID}`), if any.
pub(crate) fn session_model(core: &Core, sid: &str) -> Option<Value> {
    core.session_model(sid)
}

/// Mutate the placeholder part in the parts table and publish the update
/// (the reference mutates the single aliased dict; here the cell copy is the
/// source of truth for later hydrations).
pub async fn placeholder_become(
    core: &Core,
    cell: &Arc<Mutex<Vec<Value>>>,
    ph: &Value,
    text: &str,
    error: bool,
) {
    let id = ph.get("id").and_then(Value::as_str).unwrap_or("");
    let mut updated = ph.clone();
    updated["text"] = json!(text);
    if error {
        updated["error"] = json!(true);
    }
    if let Some(p) = cell
        .lock()
        .unwrap()
        .iter_mut()
        .find(|p| p.get("id").and_then(Value::as_str) == Some(id))
    {
        *p = updated.clone();
    }
    core.publish("message.part.updated", json!({ "part": updated }))
        .await;
}
