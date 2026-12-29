//! 一条 assistant 消息 part 列表的流式模型（Backend Modularization Task 4：从
//! `translate/mod.rs` 搬出，逻辑逐字不变）。
//!
//! Part-stream 规则：相邻同类 text/reasoning 块合并成一个 part（少一次 TUI
//! 渲染抖动）；类型切换先收口前块（补 `time.end`）；``` 开头的输出块永不合并；
//! 工具 part 打断当前文本块；首个真实内容到达时占位 part 被摘掉并以
//! `text:""/ignored` 重新发布。带外 id 来自 `shape::new_id`（严格递增），所以
//! 后插入的工具输出 part 自然落在它的 tool part 与下一个 part 之间。

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::adk::async_trait;
use crate::direct::shape;

use super::text::fence_for;

// ---------------------------------------------------------------- PartStream

/// Publish callback: event type + payload (drops `{"part": ...}` wrapping).
///
/// **为什么是 trait 对象而不是 `Arc<dyn Fn>`（F6）**：背压语义要求「事件队列满
/// 就 await 等空位」（见 `direct/rest/state/events.rs`：为什么不是加容量、不是
/// 合帧）。同步闭包表达不了 await —— 两个看着能用的同步替代都不成立：
/// `Sender::blocking_send` 在 tokio runtime 内**直接 panic**，`thread::sleep`
/// 轮询会挡住驱动 pump 的 worker 线程（pump 与生产者同在一个 runtime 上，挡住
/// worker 等于自己制造背压）。所以发布回调必须是 async 的。
///
/// 用 `async_trait` 而不是裸 `fn(..) -> BoxFuture`：与仓里既有的做法一致
/// （`TurnRuntime`、`ToolConfirmationHandler` 都是 `#[async_trait]`），且不必
/// 在调用点手写生命周期。
#[async_trait]
pub trait Publish: Send + Sync {
    /// 发布一条 part 更新（`message.part.updated`）。
    async fn publish(&self, etype: &str, data: Value);
}

/// Streaming model of one assistant message's parts.
pub struct PartStream {
    message_id: String,
    session_id: String,
    parts: Arc<Mutex<Vec<Value>>>,
    publish: Arc<dyn Publish>,
    content_arrived: bool,
    placeholder: Option<Value>,
    /// The currently-open text/reasoning block (closed on type switch / tool).
    open: Option<Value>,
}

impl PartStream {
    pub fn new(
        message_id: String,
        session_id: String,
        parts: Arc<Mutex<Vec<Value>>>,
        publish: Arc<dyn Publish>,
    ) -> Self {
        Self {
            message_id,
            session_id,
            parts,
            publish,
            content_arrived: false,
            placeholder: None,
            open: None,
        }
    }

    pub fn new_part(&self, ptype: &str) -> Value {
        json!({
            "id": shape::new_id("prt"),
            "messageID": self.message_id,
            "sessionID": self.session_id,
            "type": ptype,
        })
    }

    /// Register a placeholder part the host appended directly (not via `add`).
    pub fn set_placeholder(&mut self, part: Value) {
        self.placeholder = Some(part);
    }

    /// Close the open block (idempotent): fill `time.end` once, publish once.
    pub async fn close(&mut self) {
        let Some(blk) = self.open.take() else {
            return;
        };
        let needs_end = blk
            .get("time")
            .and_then(|t| t.get("end"))
            .is_none_or(Value::is_null);
        if needs_end {
            let ts = shape::now_ms();
            // Write back into the list: the open block is always the last part
            // (guarded by id match), so the TUI's stored copy gets `time.end`.
            {
                let mut parts = self.parts.lock().unwrap();
                let matches = parts
                    .last()
                    .map(|l| l.get("id") == blk.get("id"))
                    .unwrap_or(false);
                if matches {
                    let last = parts.last_mut().unwrap();
                    if !last.get("time").is_some_and(Value::is_object) {
                        last["time"] = json!({});
                    }
                    let time = last.get_mut("time").unwrap();
                    if time.get("end").is_none_or(Value::is_null) {
                        time["end"] = json!(ts);
                    }
                }
            }
            let mut blk = blk;
            blk["time"]["end"] = json!(ts);
            self.publish
                .publish("message.part.updated", json!({ "part": blk }))
                .await;
        }
    }

    /// Append a part with adjacency merge; first real content retires the
    /// placeholder.
    pub async fn add(&mut self, part: Value) {
        if !self.content_arrived {
            self.content_arrived = true;
            if let Some(ph) = self.placeholder.take() {
                // 按 id 退役，不按值：宿主可能已改写过占位文本（events.rs
                // `placeholder_become`），登记的克隆是旧值；id 不变。
                let ph_id = ph.get("id").and_then(Value::as_str).map(str::to_string);
                let live = {
                    let mut parts = self.parts.lock().unwrap();
                    ph_id.as_deref().and_then(|pid| {
                        parts
                            .iter()
                            .position(|p| p.get("id").and_then(Value::as_str) == Some(pid))
                            .map(|pos| parts.remove(pos))
                    })
                };
                let mut hidden = live.unwrap_or(ph);
                hidden["text"] = json!("");
                hidden["ignored"] = json!(true);
                self.publish
                    .publish("message.part.updated", json!({ "part": hidden }))
                    .await;
            }
        }

        let ptype = part
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        // Non-text parts break the stream: close the open text block first so
        // the TUI spinner stops.
        if ptype != "text" && ptype != "reasoning" {
            self.close().await;
        }

        let is_output_block = ptype == "text"
            && part
                .get("text")
                .and_then(Value::as_str)
                .map(|t| t.trim_start().starts_with("```"))
                .unwrap_or(false);

        // Adjacent same-type merge (output blocks never merge).
        //
        // **锁不跨 await（F6）**：合并分支要把改好的 part 发布出去，而发布现在是
        // async 的（背压）。所以先在锁里算出要发布的克隆并**离开锁作用域**，再
        // await —— 否则 `MutexGuard` 会被编译器判为跨 await 存活，`run_turn` 的
        // future 就不是 `Send`，`tokio::spawn` 直接编译不过（这条是真被编译器抓
        // 到的，不是假想的约束）。
        let (merged, merged_part) = {
            let mut parts = self.parts.lock().unwrap();
            let candidate = ptype == "text" || ptype == "reasoning";
            let can_merge = candidate
                && !parts.is_empty()
                && !is_output_block
                && parts
                    .last()
                    .map(|last| {
                        last.get("type").and_then(Value::as_str) == Some(ptype.as_str())
                            && !last
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .trim_start()
                                .starts_with("```")
                    })
                    .unwrap_or(false);
            if can_merge {
                let last = parts.last_mut().unwrap();
                let text = part.get("text").and_then(Value::as_str).unwrap_or("");
                let prev_text = last.get("text").and_then(Value::as_str).unwrap_or("");
                last["text"] = json!(format!("{prev_text}{text}"));
                // F11: the error flag must survive the merge. `turn.rs` marks
                // a mid-stream model error with `error: true` on its part;
                // dropping it here rendered the error as ordinary assistant
                // prose (no retry button, no error colouring). Only an
                // incoming flag is propagated — the stored part never gains
                // an `error` key on its own.
                if part.get("error").is_some_and(|e| !e.is_null()) {
                    last["error"] = part["error"].clone();
                }
                if !last.get("time").is_some_and(Value::is_object) {
                    last["time"] = json!({});
                }
                let time = last.get_mut("time").unwrap();
                if time.get("start").is_none_or(Value::is_null) {
                    time["start"] = json!(shape::now_ms());
                }
                let merged = last.clone();
                self.open = Some(merged.clone());
                (true, Some(merged))
            } else {
                (false, None)
            }
        };
        if let Some(merged) = merged_part {
            self.publish
                .publish("message.part.updated", json!({ "part": merged }))
                .await;
        }
        if merged {
            return;
        }

        // Type switch: close the previous block before appending a new one.
        if (ptype == "text" || ptype == "reasoning")
            && self
                .open
                .as_ref()
                .map(|o| o.get("type").and_then(Value::as_str) != Some(ptype.as_str()))
                .unwrap_or(false)
        {
            self.close().await;
        }

        let mut part = part;
        {
            if !part.get("time").is_some_and(Value::is_object) {
                part["time"] = json!({});
            }
            let time = part.get_mut("time").unwrap();
            if time.get("start").is_none_or(Value::is_null) {
                time["start"] = json!(shape::now_ms());
            }
        }
        if ptype == "text" || ptype == "reasoning" {
            self.open = Some(part.clone());
        }
        self.parts.lock().unwrap().push(part.clone());
        self.publish
            .publish("message.part.updated", json!({ "part": part }))
            .await;
    }

    /// Replace the stored copy of `part` (matched by id) and publish the
    /// update. The list element is mutated in place (`prev["state"] = ...`);
    /// Rust clones break that aliasing, so the
    /// finished tool state must be written back explicitly or a later
    /// `GET /session/<sid>/message` hydrates a stale running state.
    pub async fn update_part(&mut self, part: &Value) {
        let id = part.get("id").and_then(Value::as_str).unwrap_or("");
        if id.is_empty() {
            return;
        }
        {
            let mut parts = self.parts.lock().unwrap();
            if let Some(p) = parts
                .iter_mut()
                .find(|p| p.get("id").and_then(Value::as_str) == Some(id))
            {
                *p = part.clone();
            }
        }
        self.publish
            .publish("message.part.updated", json!({ "part": part }))
            .await;
    }

    /// Insert a tool output as its own fenced text part right below the tool
    /// part, without depending on TUI-side tool-output visibility.
    pub async fn emit_tool_output(&mut self, prev: &Value, out: &str) {
        let body = out.trim_end_matches('\n').trim_start_matches('\n');
        let trimmed = body.trim();
        if trimmed.is_empty() || trimmed == "None" || trimmed == "null" {
            return;
        }
        let fence = fence_for(body);
        let prev_id = prev.get("id").and_then(Value::as_str).unwrap_or("");
        let idx = {
            let parts = self.parts.lock().unwrap();
            let mut idx = parts.len();
            for (i, p) in parts.iter().enumerate() {
                let pid = p.get("id").and_then(Value::as_str).unwrap_or("");
                if pid > prev_id {
                    idx = i;
                    break;
                }
            }
            idx
        };
        let ts = shape::now_ms();
        let part = json!({
            "id": shape::new_id("prt"),
            "messageID": self.message_id,
            "sessionID": self.session_id,
            "type": "text",
            "text": format!("{fence}\n{body}\n{fence}"),
            "time": { "start": ts, "end": ts },
        });
        self.parts.lock().unwrap().insert(idx, part.clone());
        self.publish
            .publish("message.part.updated", json!({ "part": part }))
            .await;
    }
}
