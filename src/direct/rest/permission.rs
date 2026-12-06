//! Permission domain: /permission/* routes (FR-7.2, IF-9).
//!
//! M1 has no live HITL requests, so the list is empty and every reply is
//! acknowledged with the normalized decision (once/always/reject).

use serde_json::{Value, json};

use crate::direct::shape;

/// `GET /permission` — envelope with an empty pending list (IF-9).
pub fn permission_list() -> (u16, Value) {
    (200, shape::envelope(json!([])))
}

/// `POST /permission/<rid>[/reply]` — acknowledge a decision (IF-9).
pub fn permission_reply(body: &Value) -> (u16, Value) {
    let raw = body
        .get("reply")
        .and_then(|v| v.as_str())
        .or_else(|| body.get("response").and_then(|v| v.as_str()))
        .or_else(|| body.get("action").and_then(|v| v.as_str()))
        .or_else(|| body.get("answer").and_then(|v| v.as_str()))
        .unwrap_or("reject");
    let reply = match raw {
        "once" | "allow" | "approve" | "approved" => "once",
        "always" | "allow_always" | "allowed" => "always",
        _ => "reject",
    };
    (200, json!({ "ok": true, "reply": reply }))
}
