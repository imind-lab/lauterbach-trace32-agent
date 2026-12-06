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

use serde_json::{Value, json};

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

/// Normalize a `body.model` value into `{providerID, modelID}` (or None).
fn normalize_model(v: Option<&Value>) -> Option<Value> {
    let obj = v?.as_object()?;
    let pid = obj
        .get("providerID")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(PROVIDER_ID);
    let mid = obj
        .get("modelID")
        .and_then(|x| x.as_str())
        .or_else(|| obj.get("id").and_then(|x| x.as_str()))
        .filter(|s| !s.is_empty())
        .unwrap_or(MODEL_ID);
    Some(json!({ "providerID": pid, "modelID": mid }))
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
    let sessions = core.sessions.lock().unwrap();
    (200, Value::Array(sessions.values().cloned().collect()))
}

/// `POST /session` — create; duplicate id → 400. Emits session.created +
/// session.updated (FR-7.4).
pub fn session_create(core: &Core, body: &Value) -> (u16, Value) {
    let raw_id = body
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    let mut sessions = core.sessions.lock().unwrap();
    let sid = match raw_id {
        Some(id) => {
            if sessions.contains_key(id) {
                return (
                    400,
                    json!({ "error": format!("session already exists: {id}") }),
                );
            }
            id.to_string()
        }
        None => shape::new_id("ses"),
    };
    let title = body
        .get("title")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TITLE);
    let mut sess = shape::make_session(Some(&sid), Some(title));
    if let Some(agent) = body
        .get("agent")
        .or_else(|| body.get("agentID"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        sess["agent"] = json!(agent);
    }
    if let Some(model) = normalize_model(body.get("model")) {
        sess["model"] = model;
    }
    sessions.insert(sid.clone(), sess.clone());
    core.messages
        .lock()
        .unwrap()
        .entry(sid.clone())
        .or_default();
    drop(sessions);
    core.publish(
        "session.created",
        json!({ "sessionID": sid, "info": sess.clone() }),
    );
    core.publish(
        "session.updated",
        json!({ "sessionID": sid, "info": sess.clone() }),
    );
    (200, sess)
}

/// `GET /session/status` — `{sid: {"type":"idle"}}`.
pub fn session_status(core: &Core) -> (u16, Value) {
    let sessions = core.sessions.lock().unwrap();
    let mut out = serde_json::Map::new();
    for sid in sessions.keys() {
        out.insert(sid.clone(), json!({ "type": "idle" }));
    }
    (200, Value::Object(out))
}

/// `GET /session/<sid>` — the session (or a fresh shell if unknown).
pub fn session_get(core: &Core, sid: &str) -> (u16, Value) {
    let sessions = core.sessions.lock().unwrap();
    let sess = sessions
        .get(sid)
        .cloned()
        .unwrap_or_else(|| shape::make_session(Some(sid), None));
    (200, sess)
}

/// `PATCH /session/<sid>` — rename; unknown sid → 404 (FR-7.6).
pub fn session_update(core: &Core, sid: &str, body: &Value) -> (u16, Value) {
    let updated = {
        let mut sessions = core.sessions.lock().unwrap();
        let Some(sess) = sessions.get_mut(sid) else {
            return (404, json!({ "error": "session not found" }));
        };
        if let Some(title) = body.get("title").and_then(|v| v.as_str()) {
            let t = title.trim();
            if !t.is_empty() {
                sess["title"] = json!(t);
            }
        }
        sess["time"]["updated"] = json!(now_ms());
        sess.clone()
    };
    core.publish(
        "session.updated",
        json!({ "sessionID": sid, "info": updated.clone() }),
    );
    (200, updated)
}

/// `GET /session/<sid>/message` — `[{"info": <v1 Message>, "parts": [...]}]`.
pub fn session_messages(core: &Core, sid: &str) -> (u16, Value) {
    let messages = core.messages.lock().unwrap();
    let list = messages.get(sid).cloned().unwrap_or_default();
    (200, Value::Array(list))
}

/// `POST /session/<sid>/{prompt,message}` — record a user message; empty text
/// → 400 (IF-9). M1 does not drive an LLM.
pub fn session_prompt(core: &Core, sid: &str, body: &Value) -> (u16, Value) {
    let text = extract_prompt_text(body);
    if text.is_empty() {
        return (400, json!({ "error": "empty prompt" }));
    }
    {
        let mut sessions = core.sessions.lock().unwrap();
        sessions
            .entry(sid.to_string())
            .or_insert_with(|| shape::make_session(Some(sid), None));
    }

    let user_id = shape::new_id("msg");
    let now = now_ms();
    let mut user_raw = json!({
        "id": user_id,
        "sessionID": sid,
        "role": "user",
        "time": { "created": now, "completed": now },
    });
    if let Some(model) = normalize_model(body.get("model")) {
        user_raw["model"] = model;
    }
    let user_info = shape::v1_message_info(&user_raw);
    let part = json!({
        "id": shape::new_id("prt"),
        "messageID": user_id,
        "sessionID": sid,
        "type": "text",
        "text": text,
    });

    let entry = json!({ "info": user_info.clone(), "parts": [part.clone()] });
    core.messages
        .lock()
        .unwrap()
        .entry(sid.to_string())
        .or_default()
        .push(entry);

    core.publish("message.updated", json!({ "info": user_info.clone() }));
    core.publish("message.part.updated", json!({ "part": part }));

    // First prompt names the session (first line, 30 chars) when it still
    // carries the placeholder title.
    let info = {
        let mut sessions = core.sessions.lock().unwrap();
        sessions.get_mut(sid).map(|sess| {
            let title = sess.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let placeholder = title.is_empty() || title == DEFAULT_TITLE;
            if placeholder {
                let t = title_from_text(&text, 30);
                if !t.is_empty() {
                    sess["title"] = json!(t);
                }
            }
            sess["time"]["updated"] = json!(now_ms());
            sess.clone()
        })
    };
    core.publish("session.updated", json!({ "sessionID": sid, "info": info }));
    (200, user_info)
}

/// `POST /session/<sid>/abort` — M1 has no running turns; always idle.
pub fn session_abort() -> (u16, Value) {
    (200, json!({ "ok": true, "aborted": false }))
}

/// `GET /session/<sid>/{todo,diff,children}` — M1 empty lists (IF-9).
pub fn empty_list() -> (u16, Value) {
    (200, json!([]))
}
