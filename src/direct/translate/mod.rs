//! v1 message part modeling (M3 Task 7): translate adk event streams into
//! opencode v1 message parts without changing the UI-facing shapes.
//!
//! Semantics translated line-for-line from the reference
//! `direct/parts.py` (PartStream / ToolPairing / pure functions). The
//! reference tests (`tests/direct/test_parts.py`) are the behavior gold
//! standard; this module pins the same rules in Rust.
//!
//! Part-stream rules: adjacent same-type text/reasoning blocks merge into one
//! part (fewer TUI rendering jitters); type switches close the previous block
//! first (adds `time.end`); output blocks (text starting with ```) never
//! merge; tool parts break the current block; the placeholder part is removed
//! and re-published as `text:""/ignored` when the first real content arrives.
//! Out-of-band IDs come from `shape::new_id`, which is strictly increasing, so
//! an emitted tool-output part naturally falls between its tool part and the
//! next part (the `_id_between` property).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::direct::shape;

// ---------------------------------------------------------------- 纯函数

/// v1 `state.input` must be an object; hosts hand over short labels, JSON
/// strings, or arbitrary text. Empty/malformed → `{}`/`{"raw": args}`.
pub fn tool_input(args: &str) -> Value {
    if args.is_empty() {
        return json!({});
    }
    match serde_json::from_str::<Value>(args) {
        Ok(v) if v.is_object() => v,
        _ => json!({ "raw": args }),
    }
}

/// Strip the LangChain ToolMessage repr shell, keeping only the body text.
///
/// Port of `parts.py::clean_output`: `content=` prefix, quote-scan for a
/// plausible boundary (quote at end of line, or whitespace then `name=`),
/// then decode the quoted literal. Double quotes go through `serde_json`
/// (a JSON string literal); single quotes are decoded by hand — serde_json
/// rejects `'...'` but LangChain reprs are usually single-quoted.
pub fn clean_output(raw: &str) -> String {
    let text = raw;
    if !text.starts_with("content=") {
        return text.to_string();
    }
    let rest = &text["content=".len()..];
    if rest.is_empty() {
        return text.to_string();
    }
    let quote = rest.chars().next().unwrap();
    if quote != '\'' && quote != '"' {
        return text.to_string();
    }
    let mut idx = 1usize;
    loop {
        let Some(rel) = rest[idx..].find(quote) else {
            return text.to_string();
        };
        idx += rel;
        // Boundary check before slicing (port of the免切片筛选 optimization):
        // only a quote followed by line end or (whitespace then) `name=` can
        // be the closing boundary.
        let tail_is_name = if idx + 1 == rest.len() {
            true
        } else {
            let mut j = idx + 1;
            while j < rest.len() && rest.as_bytes()[j].is_ascii_whitespace() {
                j += 1;
            }
            rest[j..].starts_with("name=")
        };
        if tail_is_name {
            let lit = &rest[..=idx];
            let value = if quote == '"' {
                serde_json::from_str::<String>(lit).ok()
            } else {
                unquote_single(lit)
            };
            if let Some(v) = value {
                return v;
            }
        }
        idx += 1;
    }
}

/// Decode a single-quoted Python literal `'...'`, unescaping `\'` and `\\`.
fn unquote_single(lit: &str) -> Option<String> {
    let inner = lit.strip_prefix('\'')?.strip_suffix('\'')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('\'') => out.push('\''),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => return None,
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// Fence for an output block: at least one backtick longer than the longest
/// backtick run in the body, never shorter than three.
pub fn fence_for(text: &str) -> String {
    let mut longest = 0usize;
    let mut run = 0usize;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat(3.max(longest + 1))
}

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

// ---------------------------------------------------------------- PartStream

/// Publish callback: event type + payload (drops `{"part": ...}` wrapping).
pub type Publish = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// Streaming model of one assistant message's parts.
pub struct PartStream {
    message_id: String,
    session_id: String,
    parts: Arc<Mutex<Vec<Value>>>,
    publish: Publish,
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
        publish: Publish,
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
    pub fn close(&mut self) {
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
            (self.publish)("message.part.updated", json!({ "part": blk }));
        }
    }

    /// Append a part with adjacency merge; first real content retires the
    /// placeholder.
    pub fn add(&mut self, part: Value) {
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
                (self.publish)("message.part.updated", json!({ "part": hidden }));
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
            self.close();
        }

        let is_output_block = ptype == "text"
            && part
                .get("text")
                .and_then(Value::as_str)
                .map(|t| t.trim_start().starts_with("```"))
                .unwrap_or(false);

        // Adjacent same-type merge (output blocks never merge).
        let merged = {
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
                if !last.get("time").is_some_and(Value::is_object) {
                    last["time"] = json!({});
                }
                let time = last.get_mut("time").unwrap();
                if time.get("start").is_none_or(Value::is_null) {
                    time["start"] = json!(shape::now_ms());
                }
                let merged = last.clone();
                self.open = Some(merged.clone());
                (self.publish)("message.part.updated", json!({ "part": merged }));
                true
            } else {
                false
            }
        };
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
            self.close();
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
        (self.publish)("message.part.updated", json!({ "part": part }));
    }

    /// Replace the stored copy of `part` (matched by id) and publish the
    /// update. The Python original mutates the list element in place (parts.py
    /// `prev["state"] = ...`); Rust clones break that aliasing, so the
    /// finished tool state must be written back explicitly or a later
    /// `GET /session/<sid>/message` hydrates a stale running state.
    pub fn update_part(&mut self, part: &Value) {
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
        (self.publish)("message.part.updated", json!({ "part": part }));
    }

    /// Insert a tool output as its own fenced text part right below the tool
    /// part, without depending on TUI-side tool-output visibility.
    pub fn emit_tool_output(&mut self, prev: &Value, out: &str) {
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
        (self.publish)("message.part.updated", json!({ "part": part }));
    }
}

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
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    type PubLog = Arc<Mutex<Vec<(String, Value)>>>;

    fn recorder() -> (PubLog, Publish) {
        let log: PubLog = Arc::new(Mutex::new(Vec::new()));
        let log2 = log.clone();
        (
            log,
            Arc::new(move |t: &str, d: Value| log2.lock().unwrap().push((t.to_string(), d))),
        )
    }

    fn stream(message_id: &str, parts: Arc<Mutex<Vec<Value>>>, publish: Publish) -> PartStream {
        PartStream::new(message_id.into(), "ses1".into(), parts, publish)
    }

    // 1) 相邻同类 text 合并成一个 part 且只发一次更新；跨类型（text→reasoning）
    //    先收口前块补 time.end；``` 开头块不参与合并；工具 part 打断文本块。
    #[test]
    fn partstream_merge_rules() {
        let parts = Arc::new(Mutex::new(Vec::new()));
        let (log, publish) = recorder();
        let mut s = stream("m1", parts.clone(), publish);
        s.add(json!({"id":"p1","type":"text","text":"hel","time":{"start":1}}));
        s.add(json!({"id":"p2","type":"text","text":"lo"}));
        {
            let parts = parts.lock().unwrap();
            assert_eq!(parts.len(), 1);
            assert_eq!(parts[0]["type"], "text");
            assert_eq!(parts[0]["text"], "hello");
            assert_eq!(parts[0]["id"], "p1"); // 保留首 part 的 id
        }
        let guard = log.lock().unwrap();
        // p1 相关更新恰好两次：add 初始 publish + 合并后 publish（都保留首 id）
        let updates: Vec<_> = guard
            .iter()
            .filter(|(t, d)| t == "message.part.updated" && d["part"]["id"] == "p1")
            .collect();
        assert_eq!(updates.len(), 2);
        assert_eq!(
            updates[1].1["part"]["text"], "hello",
            "第二次更新必须携带合并后的文本"
        );
        drop(guard);

        // text → reasoning 跨类型：前块收口补 time.end
        s.add(json!({"id":"p3","type":"reasoning","text":"think"}));
        {
            let parts = parts.lock().unwrap();
            assert_eq!(parts.len(), 2);
        }
        let log = log.lock().unwrap();
        assert!(
            log.iter().any(|(t, d)| {
                t == "message.part.updated"
                    && d["part"]["id"] == "p1"
                    && d["part"]["time"]["end"].is_number()
            }),
            "跨类型必须先给前块补 time.end"
        );
        drop(log);

        // ``` 开头块不参与合并（输出块独立成 part）；独立 parts 隔离消息
        let parts2 = Arc::new(Mutex::new(Vec::new()));
        let mut s2 = stream("m2", parts2.clone(), recorder().1);
        s2.add(json!({"id":"a","messageID":"m2","sessionID":"ses1","type":"text","text":"head"}));
        s2.add(json!({"id":"b","messageID":"m2","sessionID":"ses1","type":"text","text":"```\ncode\n```"}));
        s2.add(json!({"id":"c","messageID":"m2","sessionID":"ses1","type":"text","text":"tail"}));
        let ids: Vec<String> = parts2
            .lock()
            .unwrap()
            .iter()
            .map(|p| p["text"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            ids,
            vec!["head", "```\ncode\n```", "tail"],
            "输出块不得吸收相邻文本"
        );

        // 工具 part 打断文本块：后续 text 不再合并进之前的块
        let parts3 = Arc::new(Mutex::new(Vec::new()));
        let mut s3 = stream("m3", parts3.clone(), recorder().1);
        s3.add(json!({"id":"x","messageID":"m3","sessionID":"ses1","type":"text","text":"one"}));
        s3.add(json!({"id":"y","messageID":"m3","sessionID":"ses1","type":"tool","state":{"status":"running"}}));
        s3.add(json!({"id":"z","messageID":"m3","sessionID":"ses1","type":"text","text":"two"}));
        let blocks: Vec<String> = parts3
            .lock()
            .unwrap()
            .iter()
            .map(|p| p["text"].as_str().unwrap_or("(tool)").to_string())
            .collect();
        assert_eq!(
            blocks,
            vec!["one", "(tool)", "two"],
            "工具 part 必须打断文本块"
        );
    }

    // 2) 占位：首个真实内容到达 → parts 里移除占位 + 发布 text="" ignored=true 副本
    #[test]
    fn placeholder_cleared_on_first_content() {
        let parts = Arc::new(Mutex::new(vec![json!({
            "id": "ph", "messageID": "m1", "sessionID": "ses1",
            "type": "text", "text": "思考中…", "time": {"start": 99},
        })]));
        let (log, publish) = recorder();
        let mut s = stream("m1", parts.clone(), publish);
        s.set_placeholder(parts.lock().unwrap()[0].clone());
        s.add(json!({"id":"r1","type":"text","text":"real"}));
        {
            let parts = parts.lock().unwrap();
            assert_eq!(parts.len(), 1, "占位必须被移除");
            assert_eq!(parts[0]["id"], "r1");
        }
        let log = log.lock().unwrap();
        assert!(log.iter().any(|(t, d)| {
            t == "message.part.updated"
                && d["part"]["id"] == "ph"
                && d["part"]["text"] == ""
                && d["part"]["ignored"] == true
        }));
    }

    // 4) 占位被宿主改写后（events.rs `placeholder_become` 语义：改同 id part
    //    的 text，不经过 add）再 add 首个真实内容，仍必须按 **id** 退役它——
    //    按值匹配会因文本被改写而失联，新 part 会与占位相邻合并、`error` 等
    //    字段被丢弃（M3 场景 5 实锤：错误 part 并进 🤔 且丢 error 键）。
    #[test]
    fn placeholder_retired_by_id_after_host_rewrite() {
        let parts = Arc::new(Mutex::new(vec![json!({
            "id": "ph", "messageID": "m1", "sessionID": "ses1",
            "type": "text", "text": "⏳ 启动中…",
        })]));
        let (log, publish) = recorder();
        let mut s = stream("m1", parts.clone(), publish);
        s.set_placeholder(parts.lock().unwrap()[0].clone());
        // 宿主导表：文本改掉，id 不变（等价 placeholder_become）。
        {
            let mut parts = parts.lock().unwrap();
            parts[0]["text"] = json!("🤔 分析中…");
        }
        let mut err = s.new_part("text");
        err["text"] = json!("\n[agent 错误] boom");
        err["error"] = json!(true);
        s.add(err);
        {
            let parts = parts.lock().unwrap();
            assert_eq!(parts.len(), 1, "改写后的占位同样必须被移除");
            let p = &parts[0];
            assert!(
                p["id"].as_str().unwrap().starts_with("prt_"),
                "残留的必须是新 part"
            );
            assert_eq!(
                p["text"], "\n[agent 错误] boom",
                "错误 part 独立，不得并入占位"
            );
            assert_eq!(p["error"], true, "error 字段不得在合并中丢失");
        }
        // hidden 帧用**当前（改写后）**的占位版本置空，而非登记的旧克隆。
        let log = log.lock().unwrap();
        let hidden = log
            .iter()
            .find(|(t, d)| t == "message.part.updated" && d["part"]["id"] == "ph")
            .expect("占位隐退帧");
        assert_eq!(hidden.1["part"]["ignored"], true);
        assert_eq!(hidden.1["part"]["text"], "");
    }

    // 3) 输出块：emit_tool_output 插到本工具 part 之后（id 排序位）、``` 围栏、正文 strip
    #[test]
    fn tool_output_block_insertion() {
        let parts = Arc::new(Mutex::new(vec![
            json!({"id":"prt_00000000000000001","messageID":"m1","sessionID":"ses1","type":"tool"}),
            json!({"id":"prt_09999999999999999","messageID":"m1","sessionID":"ses1","type":"text","text":"later"}),
        ]));
        let (log, publish) = recorder();
        let mut s = stream("m1", parts.clone(), publish);
        let prev = json!({"id":"prt_00000000000000001","type":"tool"});
        s.emit_tool_output(&prev, "D:0x20000000 data");
        {
            let parts = parts.lock().unwrap();
            assert_eq!(parts.len(), 3);
            assert_eq!(parts[0]["id"], "prt_00000000000000001");
            assert_eq!(parts[1]["type"], "text");
            assert_eq!(parts[1]["text"], "```\nD:0x20000000 data\n```");
            assert_eq!(parts[2]["id"], "prt_09999999999999999");
            // 真实 id 是 prt_<17 位数字>（字典序 == 数值序）：新 id 必须落在 prev 与 next 之间
            let mid = parts[1]["id"].as_str().unwrap();
            assert!(
                mid > "prt_00000000000000001" && mid < "prt_09999999999999999",
                "插入位 id 必须在 prev 与 next 之间（got {mid}）"
            );
        }
        let log = log.lock().unwrap();
        assert_eq!(
            log.iter()
                .filter(|(t, _)| t == "message.part.updated")
                .count(),
            1
        );
    }

    #[test]
    fn emit_tool_output_skips_empty_none_null_and_tail_append() {
        let parts = Arc::new(Mutex::new(vec![json!({"id":"p_tool","type":"tool"})]));
        let (log, publish) = recorder();
        let mut s = stream("m1", parts.clone(), publish);
        let prev = json!({"id":"p_tool","type":"tool"});
        s.emit_tool_output(&prev, "");
        s.emit_tool_output(&prev, "  \n ");
        s.emit_tool_output(&prev, "None");
        s.emit_tool_output(&prev, "  null  ");
        {
            let parts = parts.lock().unwrap();
            assert_eq!(parts.len(), 1, "空/None/null 输出不得插入");
        }
        assert_eq!(log.lock().unwrap().len(), 0);
        // 无 next → 追加到末尾
        s.emit_tool_output(&prev, "tail-out");
        {
            let parts = parts.lock().unwrap();
            assert_eq!(parts.len(), 2);
            assert_eq!(parts[1]["text"], "```\ntail-out\n```");
        }
    }

    // 4) clean_output: "content='abc'" 剥壳、带 name= 尾巴剥、无前缀原样
    #[test]
    fn clean_output_strips_repr() {
        assert_eq!(
            clean_output("content='D:0x20000000 data'"),
            "D:0x20000000 data"
        );
        assert_eq!(clean_output("content='abc' name='read_memory'"), "abc");
        assert_eq!(clean_output("content=\"double quoted\""), "double quoted");
        assert_eq!(clean_output("plain"), "plain");
        assert_eq!(clean_output(""), "");
        // 引号内包含转义引号
        assert_eq!(clean_output(r#"content='it\'s fine'"#), "it's fine");
        // 无边界候选 → 原样
        assert_eq!(clean_output("content=broken"), "content=broken");
    }

    // 5) finished_state: [TOOL FAILED] 前缀 → error 态；否则 completed
    #[test]
    fn finished_state_error_on_tool_failed() {
        let prev =
            json!({"status":"running","input":{"address":"D:0x20000000"},"time":{"start":10}});
        let st = finished_state(&prev, "read_memory", None, "[TOOL FAILED] no response");
        assert_eq!(st["status"], "error");
        assert_eq!(st["error"], "[TOOL FAILED] no response");
        assert_eq!(st["input"]["address"], "D:0x20000000");
        assert_eq!(st["time"]["start"], 10);
        assert!(st["time"]["end"].is_number());

        let st2 = finished_state(&prev, "read_memory", None, "ok data");
        assert_eq!(st2["status"], "completed");
        assert_eq!(st2["output"], "ok data");
        assert_eq!(st2["title"], "read_memory");
        assert_eq!(st2["time"]["start"], 10);
    }

    // 6) ToolPairing: call_id 命中优先；无 call_id 按名字队列 FIFO
    #[test]
    fn toolpairing_callid_then_name_queue() {
        let mut tp = ToolPairing::new();
        tp.register("call1", "break_", json!({"id":"p1"}));
        tp.register("", "go", json!({"id":"p2"}));
        tp.register("", "go", json!({"id":"p3"}));
        assert_eq!(tp.take("call1", "break_").unwrap()["id"], "p1");
        // call_id 无命中 → 名字队列 FIFO
        assert_eq!(tp.take("call2", "go").unwrap()["id"], "p2");
        assert_eq!(tp.take("", "go").unwrap()["id"], "p3");
        assert!(tp.take("", "go").is_none());
    }

    // 7) update_part：按 id 写回 parts 表 + publish（Python 列表元素别名在
    //    Rust 克隆语义下必须显式写回，否则 GET /message 读到过期的 running 态）
    #[test]
    fn update_part_writes_back_and_publishes() {
        let parts = Arc::new(Mutex::new(vec![json!({
            "id": "prt_00000000000000001", "messageID": "m1", "sessionID": "ses1",
            "type": "tool", "state": {"status": "running"},
        })]));
        let (log, publish) = recorder();
        let mut s = stream("m1", parts.clone(), publish);
        let done = json!({
            "id": "prt_00000000000000001", "messageID": "m1", "sessionID": "ses1",
            "type": "tool", "state": {"status": "completed", "output": "ok"},
        });
        s.update_part(&done);
        {
            let parts = parts.lock().unwrap();
            assert_eq!(parts[0]["state"]["status"], "completed");
            assert_eq!(parts[0]["state"]["output"], "ok");
            assert_eq!(parts.len(), 1, "写回不得增删条目");
        }
        let log = log.lock().unwrap();
        assert_eq!(
            log.iter()
                .filter(|(t, _)| t == "message.part.updated")
                .count(),
            1
        );
    }

    // 纯函数其余：tool_input / fence_for / tool_state_running / close 幂等
    #[test]
    fn tool_input_parses_json_object_only() {
        assert_eq!(tool_input(""), json!({}));
        assert_eq!(
            tool_input(r#"{"address":"D:0x20000000","size":16}"#),
            json!({"address":"D:0x20000000","size":16})
        );
        assert_eq!(tool_input("size=16"), json!({"raw":"size=16"}));
        assert_eq!(tool_input("[1,2]"), json!({"raw":"[1,2]"}));
        assert_eq!(tool_input("not 'json'"), json!({"raw":"not 'json'"}));
    }

    #[test]
    fn fence_for_longest_runs_plus_one_min_three() {
        assert_eq!(fence_for("plain"), "```");
        assert_eq!(fence_for("a`b"), "```"); // 最长 1 → max(3, 2) = 3
        assert_eq!(fence_for("a````b"), "`````");
        assert_eq!(fence_for("````` + `"), "``````");
    }

    #[test]
    fn tool_state_running_shape() {
        let st = tool_state_running("read_memory", Some(r#"{"address":"D:0x20000000"}"#));
        assert_eq!(st["status"], "running");
        assert_eq!(st["title"], "read_memory");
        assert_eq!(st["input"]["address"], "D:0x20000000");
        assert!(st["metadata"].is_object());
        assert!(st["time"]["start"].is_number());
        let st2 = tool_state_running("go", None);
        assert_eq!(st2["input"], json!({}));
    }

    // 跨类型收口走 close：幂等、补一次 end、publish 一次
    #[test]
    fn close_idempotent_publishes_end_once() {
        let parts = Arc::new(Mutex::new(Vec::new()));
        let (log, publish) = recorder();
        let mut s = stream("m1", parts.clone(), publish);
        s.add(json!({"id":"p1","type":"text","text":"abc","time":{"start":5}}));
        s.close();
        s.close();
        let log = log.lock().unwrap();
        let end_events: Vec<_> = log
            .iter()
            .filter(|(t, d)| {
                t == "message.part.updated"
                    && d["part"]["id"] == "p1"
                    && d["part"]["time"]["end"].is_number()
            })
            .collect();
        assert_eq!(end_events.len(), 1, "close 补 time.end 只 publish 一次");
        let p1 = parts.lock().unwrap();
        assert!(p1[0]["time"]["end"].is_number());
    }
}
