//! Permission domain: /permission/* routes (FR-7.2, IF-9).
//!
//! Task 8: replies land on the pending oneshot (the `HitlHandler` awaiting in
//! `decide`); unknown rids stay tolerant (200, normalized reply). The list
//! shows live pending requests from the `Approvals` view so the TUI can
//! repopulate after a reconnect. `permission.replied` is published by the
//! handler side, never here — so the
//! card is taken down even on timeout.
//!
//! Task 2: 状态访问走 `Approvals` 视图（待批表由审批模块写、REST 层读），
//! 不再直接 `.lock()` `Core` 的私有字段。

use serde_json::{Value, json};

use crate::direct::shape;
use crate::safety::hitl::{Reply, parse_reply};

use super::Approvals;
use super::Core;

/// `GET /permission` — envelope with the live pending requests (IF-9).
pub fn permission_list(core: &Core) -> (u16, Value) {
    (200, shape::envelope(json!(core.pending_perm_meta_list())))
}

/// `POST /permission/<rid>[/reply]` — land a decision on the pending oneshot.
pub fn permission_reply(core: &Core, rid: &str, body: &Value) -> (u16, Value) {
    let raw = body
        .get("reply")
        .and_then(|v| v.as_str())
        .or_else(|| body.get("response").and_then(|v| v.as_str()))
        .or_else(|| body.get("action").and_then(|v| v.as_str()))
        .or_else(|| body.get("answer").and_then(|v| v.as_str()))
        .unwrap_or("reject");
    let reply = match parse_reply(raw) {
        Reply::Once => "once",
        Reply::Always => "always",
        Reply::Reject => "reject",
    };
    // Land the reply if the request is still pending; a stale/late reply is
    // acknowledged but ignored (the handler already timed out and cleaned up).
    let landed = match core.pending_perm_take(rid) {
        Some(tx) => {
            let _ = tx.send(reply.to_string());
            true
        }
        None => false,
    };
    if landed {
        core.pending_perm_meta_take(rid);
    }
    (200, json!({ "ok": true, "reply": reply }))
}
