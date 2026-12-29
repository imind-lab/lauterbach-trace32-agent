//! ToolStarted / ToolFinished part 配对（Backend Modularization Task 4：从
//! `translate/mod.rs` 搬出，逻辑逐字不变）。
//!
//! `call_id` 命中优先；没有 `call_id` 时按工具名 FIFO 排队 —— 模型并行发同名
//! 工具调用时，完成事件回来的顺序不保证与发起顺序一致，只能按名字认。

use std::collections::HashMap;

use serde_json::Value;

// ---------------------------------------------------------------- ToolPairing

/// Pair ToolStarted/ToolFinished parts: call_id wins, else a FIFO queue per
/// tool name.
#[derive(Default)]
pub struct ToolPairing {
    by_call: HashMap<String, Value>,
    by_name: HashMap<String, Vec<Value>>,
}

impl ToolPairing {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, call_id: &str, name: &str, part: Value) {
        if call_id.is_empty() {
            self.by_name.entry(name.to_string()).or_default().push(part);
        } else {
            self.by_call.insert(call_id.to_string(), part);
        }
    }

    pub fn take(&mut self, call_id: &str, name: &str) -> Option<Value> {
        if !call_id.is_empty()
            && let Some(p) = self.by_call.remove(call_id)
        {
            return Some(p);
        }
        let queue = self.by_name.get_mut(name)?;
        if queue.is_empty() {
            None
        } else {
            Some(queue.remove(0))
        }
    }
}
