//! Session domain: /session/* routes (FR-7.2, IF-8, IF-9).
//!
//! M1 stores everything in process memory (`Core`); nothing is persisted and no
//! LLM is driven — a prompt simply records a user message and its text part
//! (FR-7.5 explicit truncation).
//!
//! M3 Task 6: `Core` is shared (`Arc`), so handlers take `&Core` and guard the
//! tables with std `Mutex` short critical sections — never held across an
//! await. Lock acquisition order: `sessions` before `messages` (no path
//! acquires them in the opposite order; future turn code must keep this).
//!
//! Task 2: 会话/消息/part 的访问走 `SessionStore` 视图，在飞回合走
//! `RuntimeCache` 视图，事件走 `Events` 视图 —— `Core` 的字段已私有，本模块
//! 不再直接 `.lock()`。锁仍在视图 impl 里，临界区长度与加锁顺序不变。

use serde_json::{Value, json};

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::providers;
use super::write;
use super::{Events, RuntimeCache, SessionStore, SettingsView};
use crate::direct::shape;
use crate::direct::shape::{MODEL_ID, PROVIDER_ID};

use super::Core;

const DEFAULT_TITLE: &str = "TRACE32 会话";

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Normalize a `body.model` value into `{providerID, modelID}`.
///
/// - `None` / non-object / empty object → `None` (callers keep their default
///   pair; `session_create`/`session_switch_model` fall back, `session_prompt`
///   skips model handling entirely).
/// - A field **present with the wrong JSON type** (e.g. `"modelID": 123`) is
///   **malformed** → `Err`: F13. Coercing it with `.unwrap_or(...)` used to
///   substitute the *virtual* `MODEL_ID` ("trace32") into a real provider —
///   `{"providerID":"p","modelID":123}` became `p/trace32`, got persisted as
///   the global default, and then resolved to a model name that does not exist
///   in provider `p`. A type error must surface as an error response, not as
///   a different valid-looking model.
/// - A field **absent** (or null) still falls back to the virtual default
///   pair — that is the documented `{}`-shape behavior, not a type error.
fn normalize_model(v: Option<&Value>) -> Result<Option<Value>, ()> {
    let Some(obj) = v.and_then(Value::as_object) else {
        return Ok(None);
    };
    if obj.is_empty() {
        return Ok(None);
    }
    let field = |key: &str, alt: Option<&str>, fallback: &str| -> Result<String, ()> {
        let mut val = obj.get(key);
        if val.is_none_or(Value::is_null)
            && let Some(alt_key) = alt
        {
            val = obj.get(alt_key);
        }
        match val {
            None => Ok(fallback.to_string()),
            Some(Value::String(s)) if !s.is_empty() => Ok(s.clone()),
            Some(Value::Null) => Ok(fallback.to_string()),
            Some(_) => Err(()),
        }
    };
    let pid = field("providerID", None, PROVIDER_ID)?;
    let mid = field("modelID", Some("id"), MODEL_ID)?;
    Ok(Some(json!({ "providerID": pid, "modelID": mid })))
}

/// First non-empty line, whitespace-compacted, char-truncated.
fn title_from_text(text: &str, limit: usize) -> String {
    let first = text
        .lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let compact = first.split_whitespace().collect::<Vec<_>>().join(" ");
    compact.chars().take(limit).collect()
}

/// Extract prompt text from `{text}` or the first `type=="text"` part.
fn extract_prompt_text(body: &Value) -> String {
    if let Some(t) = body.get("text").and_then(|v| v.as_str()) {
        let t = t.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    if let Some(parts) = body.get("parts").and_then(|v| v.as_array()) {
        for p in parts {
            if p.get("type").and_then(|v| v.as_str()) == Some("text")
                && let Some(t) = p.get("text").and_then(|v| v.as_str())
                && !t.trim().is_empty()
            {
                return t.trim().to_string();
            }
        }
    }
    String::new()
}

/// `GET /session` — all sessions, insertion/lexicographic order.
pub fn session_list(core: &Core) -> (u16, Value) {
    (
        200,
        Value::Array(core.session_list().into_iter().map(|(_, v)| v).collect()),
    )
}

/// `POST /session` — create; duplicate id → 400. Emits session.created +
/// session.updated (FR-7.4).
pub async fn session_create(core: &Core, body: &Value) -> (u16, Value) {
    let raw_id = body
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    let sid = match raw_id {
        Some(id) => id.to_string(),
        None => shape::new_id("ses"),
    };
    let title = body
        .get("title")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TITLE);
    let mut sess = shape::make_session(Some(&sid), Some(title));
    sess["model"] = providers::default_model_pair_for(core);
    if let Some(agent) = body
        .get("agent")
        .or_else(|| body.get("agentID"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        sess["agent"] = json!(agent);
    }
    // F13: a wrong-typed `model` field is a malformed body → 400, not a
    // coerced default pair.
    let model = match normalize_model(body.get("model")) {
        Ok(m) => m,
        Err(()) => {
            return (
                400,
                json!({ "error": "invalid model: providerID/modelID must be non-empty strings" }),
            );
        }
    };
    if let Some(model) = model {
        sess["model"] = model;
    }
    // 查重 + 插入 + 建空消息表在一次加锁里完成（`session_create` 视图方法）。
    if core.session_create(&sid, &sess).is_none() {
        return (
            400,
            json!({ "error": format!("session already exists: {sid}") }),
        );
    }
    core.publish(
        "session.created",
        json!({ "sessionID": sid, "info": sess.clone() }),
    )
    .await;
    core.publish(
        "session.updated",
        json!({ "sessionID": sid, "info": sess.clone() }),
    )
    .await;
    (200, sess)
}

/// `GET /session/status` — `{sid: {"type":"idle"}}`.
pub fn session_status(core: &Core) -> (u16, Value) {
    let mut out = serde_json::Map::new();
    for (sid, _sess) in core.session_list() {
        out.insert(sid, json!({ "type": "idle" }));
    }
    (200, Value::Object(out))
}

/// `GET /session/<sid>` — the session (or a fresh shell if unknown).
pub fn session_get(core: &Core, sid: &str) -> (u16, Value) {
    let sess = core.session_get(sid).unwrap_or_else(|| {
        let mut s = shape::make_session(Some(sid), None);
        s["model"] = providers::default_model_pair_for(core);
        s
    });
    (200, sess)
}

/// `PATCH /session/<sid>` — rename; unknown sid → 404 (FR-7.6).
pub async fn session_update(core: &Core, sid: &str, body: &Value) -> (u16, Value) {
    let title = body.get("title").and_then(|v| v.as_str()).unwrap_or("");
    let Some(updated) = core.session_update(sid, |sess| {
        let t = title.trim();
        if !t.is_empty() {
            sess["title"] = json!(t);
        }
        sess["time"]["updated"] = json!(now_ms());
    }) else {
        return (404, json!({ "error": "session not found" }));
    };
    core.publish(
        "session.updated",
        json!({ "sessionID": sid, "info": updated.clone() }),
    )
    .await;
    (200, updated)
}

/// `GET /session/<sid>/message` — `[{"info": <v1 Message>, "parts": [...]}]`.
/// Parts come from the part table, so streamed assistant parts survive
/// re-hydration.
pub fn session_messages(core: &Core, sid: &str) -> (u16, Value) {
    let list = core.messages_of(sid);
    let out: Vec<Value> = list
        .into_iter()
        .map(|info| {
            let pid = info.get("id").and_then(Value::as_str).unwrap_or("");
            json!({ "info": info, "parts": core.parts_of(pid) })
        })
        .collect();
    (200, Value::Array(out))
}

/// `POST /session/<sid>/{prompt,message}` — record a user message; empty text
/// → 400 (IF-9).
///
/// M3 Task 10: with a configured model the turn is spawned as a background
/// task (`run_turn`); without one, a `/connect` guide is published and the
/// session idles without recording anything — an unconfigured model is a
/// guide, not an error. A prompt while the same
/// session already has an in-flight turn echoes the user message but does not
/// spawn a second turn (busy guard, stderr audit line).
pub async fn session_prompt(core: &Arc<Core>, sid: &str, body: &Value) -> (u16, Value) {
    let text = extract_prompt_text(body);
    if text.is_empty() {
        return (400, json!({ "error": "empty prompt" }));
    }
    // F13: a wrong-typed `model` field is a malformed body → 400 before any
    // side effect (no message, no persisted default, no session update).
    let model_override = match normalize_model(body.get("model")) {
        Ok(m) => m,
        Err(()) => {
            return (
                400,
                json!({ "error": "invalid model: providerID/modelID must be non-empty strings" }),
            );
        }
    };
    if let Some(model) = &model_override {
        write::persist_default_if_unconfigured(core, model);
        let updated_info = core.session_ensure_and_update(
            sid,
            || {
                let mut s = shape::make_session(Some(sid), None);
                s["model"] = providers::default_model_pair_for(core);
                s
            },
            |sess| {
                let changed = sess.get("model") != Some(model);
                if changed {
                    sess["model"] = model.clone();
                    sess["time"]["updated"] = json!(now_ms());
                }
                changed.then(|| sess.clone())
            },
        );
        if let Some(info) = updated_info {
            core.publish("session.updated", json!({ "sessionID": sid, "info": info }))
                .await;
        }
    }
    if !core.settings().model_configured() {
        // 未配置模型：不落 user/assistant 消息、不建 agent —— 弹 /connect
        // 引导后直接 idle（不挂起）。
        core.publish(
            "tui.command.execute",
            json!({ "command": "provider.connect" }),
        )
        .await;
        core.publish(
            "session.status",
            json!({ "sessionID": sid, "status": { "type": "idle" } }),
        )
        .await;
        core.publish("session.idle", json!({ "sessionID": sid }))
            .await;
        return (200, json!({ "ok": true }));
    }
    core.session_ensure(sid, || {
        let mut s = shape::make_session(Some(sid), None);
        s["model"] = providers::default_model_pair_for(core);
        s
    });

    // 在飞回合：busy 守卫**必须在记录之前**（F9）。
    //
    // 改前这里在记录并发布 user 消息之后，于是两个后果：(a) 这条 prompt 被丢掉、
    // 只留一行 stderr，用户以为指令被执行了；(b) 更严重的是消息表被污染 —— busy
    // prompt 把 user 消息 append 到 assistant 消息**之后**，在飞回合结束时
    // `writeback_message` → `message_replace_last` 看到 `list.last_mut()` 是那条
    // user 消息，id 比对失败、写回静默 no-op，assistant 消息永远拿不到
    // `time.completed`，`GET /session/S/message` 重建出一条卡在未完成渲染态的消息。
    //
    // 丢弃路径必须让 TUI 有东西可反应：静默 200 是最坏结果。这里发一条
    // `session.error`（TUI 的错误通道）说明这条没被受理，并且**不动消息表** ——
    // 在飞回合的写回因此不受影响。
    //
    // `name` 用 `UnknownError` 而**不是** `MessageAbortedError`：TUI 对后者是
    // **静默**的 —— `app.tsx:1042` 见到 `MessageAbortedError` 直接 return，
    // toast 不弹（那个名字留给「用户自己按了 Esc」，那里静默是对的）。这条是
    // 「你的指令没被受理」，用户必须看得见，所以走 TUI 会显示的那条路。
    if core.running_contains(sid) {
        eprintln!("[direct] turn busy {sid}");
        core.publish(
            "session.error",
            json!({
                "sessionID": sid,
                "error": {
                    "name": "UnknownError",
                    "data": { "message": "会话忙：上一条指令仍在执行，本条未受理" },
                },
            }),
        )
        .await;
        return (
            409,
            json!({ "error": "session busy: previous turn still running" }),
        );
    }

    let user_id = shape::new_id("msg");
    let now = now_ms();
    let mut user_raw = json!({
        "id": user_id,
        "sessionID": sid,
        "role": "user",
        "time": { "created": now, "completed": now },
    });
    if let Some(model) = &model_override {
        user_raw["model"] = model.clone();
    }
    let user_info = shape::v1_message_info(&user_raw);
    let part = json!({
        "id": shape::new_id("prt"),
        "messageID": user_id,
        "sessionID": sid,
        "type": "text",
        "text": text,
    });

    // 消息记录 info-only；parts 走 part 表。
    core.message_append(sid, user_info.clone());
    core.part_insert(
        &user_id,
        Arc::new(std::sync::Mutex::new(vec![part.clone()])),
    );

    core.publish("message.updated", json!({ "info": user_info.clone() }))
        .await;
    core.publish("message.part.updated", json!({ "part": part }))
        .await;

    // First prompt names the session (first line, 30 chars) when it still
    // carries the placeholder title.
    let info = core.session_update(sid, |sess| {
        let title = sess.get("title").and_then(|v| v.as_str()).unwrap_or("");
        let placeholder = title.is_empty() || title == DEFAULT_TITLE;
        if placeholder {
            let t = title_from_text(&text, 30);
            if !t.is_empty() {
                sess["title"] = json!(t);
            }
        }
        sess["time"]["updated"] = json!(now_ms());
    });
    core.publish("session.updated", json!({ "sessionID": sid, "info": info }))
        .await;

    // busy 守卫已移到记录之前（F9）—— 这里不再需要第二次检查。
    let token = CancellationToken::new();
    core.running_insert(sid, token);
    // Task 3: 回合编排走 `TurnRuntime` 接缝。生产实现是 `AgentRuntimeSeam`：
    // 装配（`ensure_runtime` + adk 会话 get-or-create）与跑一轮都推迟到 `run_turn`
    // 内部，按 sid 缓存的仍是具体 `AgentRuntime`（shutdown 要对它 `close_all`），
    // 所以这里传的是一个薄壳而不是 runtime 实例 —— 懒装配语义不变。
    let rt = Arc::new(crate::agent::events::AgentRuntimeSeam::new(core.clone()));
    tokio::spawn(crate::agent::events::run_turn(
        rt,
        core.clone(),
        sid.to_string(),
        text,
    ));
    (200, user_info)
}

/// `POST /session/<sid>/model` — 切换会话模型；真实 provider 且未配默认时
/// 固化全局默认；已有会话即时更新并发布 `session.updated`。
pub async fn session_switch_model(core: &Core, sid: &str, body: &Value) -> (u16, Value) {
    // F13: a wrong-typed `model` field is a malformed body → 400, not a
    // coerced default pair.
    let model = match normalize_model(body.get("model")) {
        Ok(Some(m)) => m,
        Ok(None) => json!({ "providerID": PROVIDER_ID, "modelID": MODEL_ID }),
        Err(()) => {
            return (
                400,
                json!({ "error": "invalid model: providerID/modelID must be non-empty strings" }),
            );
        }
    };
    write::persist_default_if_unconfigured(core, &model);
    let existing = core.session_update(sid, |sess| {
        sess["model"] = model.clone();
        sess["time"]["updated"] = json!(now_ms());
    });
    if let Some(sess) = existing {
        core.publish(
            "session.updated",
            json!({ "sessionID": sid, "info": sess.clone() }),
        )
        .await;
        (200, sess)
    } else {
        (200, json!({ "id": sid, "model": model }))
    }
}

/// `POST /session/<sid>/abort` — cancel the in-flight turn (opencode abort
/// semantics; the TUI sends this on Esc / leaving the session). The turn
/// finishes with its own aborted-message contract; no turn → idempotent
/// `aborted:false`.
///
/// 取消要同时打在**两层**（F2）：
/// 1. `running_cancel` —— 我们在飞回合的令牌。`run_turn` 的 `select!` 靠它
///    立刻收口（⏹ 文本 + aborted 完结帧）。
/// 2. `Runner::interrupt` —— adk 侧那一轮派生的 child 令牌。只取消第 1 层时
///    `run_turn` 立刻收口，但 adk 的 run 继续跑：在飞工具做完后**下一个模型
///    请求照常发出**，写硬件的操作就这样在「已取消」之后执行。`interrupt` 按
///    session_id 过滤在飞 run 并取消它的 child（同步、无在飞 run 时返回
///    false），正是缺的那一半。
pub fn session_abort(core: &Core, sid: &str) -> (u16, Value) {
    let cancelled = core.running_cancel(sid).is_some();
    for rt in core.agent_all() {
        rt.runner.interrupt(sid);
    }
    (200, json!({ "ok": true, "aborted": cancelled }))
}

/// `GET /session/<sid>/{todo,diff,children}` — M1 empty lists (IF-9).
pub fn empty_list() -> (u16, Value) {
    (200, json!([]))
}

#[cfg(test)]
mod tests;
// F13 的测试拆在独立文件（500 行门禁，`tests/source_size.rs`）。
#[cfg(test)]
mod session_model_f13;
