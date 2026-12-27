//! HITL approval handler (M3 Task 8): bridges adk tool confirmations to the
//! TUI via `permission.asked` / `permission.replied` events, with the reply
//! landing on a oneshot the TUI fills through REST.
//!
//! `decide` awaits the TUI's reply on a oneshot with a timeout, with adk
//! API facts probed from `adk-core-3.0.0/src/context.rs`:
//!
//! - `ToolConfirmationHandler: Debug + Send + Sync`, `async fn decide(&self,
//!   request: &ToolConfirmationRequest) -> Result<ToolConfirmationDecision>`
//!   (context.rs:1525; re-exported at `adk::*`).
//! - `ToolConfirmationRequest { tool_name, function_call_id, args, acting,
//!   origin, evidence }` (context.rs:1203) — **no session id**; this handler
//!   carries it via [`HitlHandler::set_session`] (set once per turn, Task 9).
//! - `ToolConfirmationDecision { Approve, Deny }` (context.rs:988) — no
//!   reason field; a denial's message is adk's default.
//!
//! Divergence from the plan's Step 3 prose, per reference behavior: the
//! `permission.replied` frame is published by `decide` itself (the reference
//! `finally` block) so the TUI card is always taken down — on reply **and**
//! on timeout. The REST reply handler only lands the oneshot.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;

use crate::adk::async_trait;
use crate::adk::{AdkError, ErrorComponent, ToolConfirmationDecision, ToolConfirmationRequest};
use crate::direct::rest::Core;
use crate::direct::shape;

/// Normalized TUI approval answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    Once,
    Always,
    Reject,
}

/// Synonym table shared with the REST layer — reply synonyms:
/// once/allow/approve/approved → Once;
/// always/allow_always/allowed → Always; everything else (reject/deny/
/// rejected/unknown) → Reject.
pub fn parse_reply(raw: &str) -> Reply {
    match raw {
        "once" | "allow" | "approve" | "approved" => Reply::Once,
        "always" | "allow_always" | "allowed" => Reply::Always,
        _ => Reply::Reject,
    }
}

/// adk `ToolConfirmationHandler` that asks the TUI through the
/// `permission.asked` event and waits for the REST reply.
pub struct HitlHandler {
    pub core: Arc<Core>,
    /// How long to wait for the TUI reply before treating it as a denial.
    pub timeout: Duration,
    session_id: Mutex<String>,
}

impl std::fmt::Debug for HitlHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HitlHandler")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl HitlHandler {
    pub fn new(core: Arc<Core>) -> Self {
        Self {
            core,
            timeout: Duration::from_secs(300),
            session_id: Mutex::new(String::new()),
        }
    }

    /// Bind this handler to the session currently being run (called once per
    /// turn; the reference receives `sid` per confirmation).
    pub fn set_session(&self, sid: &str) {
        *self.session_id.lock().unwrap() = sid.to_string();
    }
}

#[async_trait]
impl crate::adk::ToolConfirmationHandler for HitlHandler {
    async fn decide(
        &self,
        request: &ToolConfirmationRequest,
    ) -> crate::adk::Result<ToolConfirmationDecision> {
        let tool = request.tool_name.clone();
        // Standing "always" approval: no dialog, no event.
        if self.core.always_allowed.lock().unwrap().contains(&tool) {
            return Ok(ToolConfirmationDecision::Approve);
        }

        let sid = self.session_id.lock().unwrap().clone();
        let args_str = request.args.to_string();
        let rid = shape::new_id("per");
        let asked = json!({
            "id": rid,
            "sessionID": sid,
            "permission": tool,
            "patterns": [args_str],
            "metadata": { "message": "", "args": args_str },
            "always": [args_str],
        });
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.core
            .pending_perm
            .lock()
            .unwrap()
            .insert(rid.clone(), tx);
        self.core
            .pending_perm_meta
            .lock()
            .unwrap()
            .insert(rid.clone(), asked.clone());
        self.core.publish("permission.asked", asked);

        let decision = match tokio::time::timeout(self.timeout, rx).await {
            Ok(Ok(reply)) => match parse_reply(&reply) {
                Reply::Once => ToolConfirmationDecision::Approve,
                Reply::Always => {
                    self.core.always_allowed.lock().unwrap().insert(tool);
                    ToolConfirmationDecision::Approve
                }
                Reply::Reject => ToolConfirmationDecision::Deny,
            },
            // Timeout (or dropped sender): treat as denial, take the card down.
            Ok(Err(_)) | Err(_) => {
                eprintln!("[direct] permission {rid} timeout");
                self.core.publish(
                    "permission.replied",
                    json!({ "sessionID": sid, "requestID": rid }),
                );
                self.core.pending_perm.lock().unwrap().remove(&rid);
                self.core.pending_perm_meta.lock().unwrap().remove(&rid);
                return Err(AdkError::timeout(
                    ErrorComponent::Tool,
                    "PERM_TIMEOUT",
                    format!("permission {rid} timeout"),
                ));
            }
        };
        // Take the card down (idempotent cleanup).
        self.core.publish(
            "permission.replied",
            json!({ "sessionID": sid, "requestID": rid }),
        );
        self.core.pending_perm.lock().unwrap().remove(&rid);
        self.core.pending_perm_meta.lock().unwrap().remove(&rid);
        Ok(decision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adk::ToolConfirmationHandler; // trait must be in scope for `decide(&self, ...)` calls
    use crate::config::Config;
    use crate::direct::rest::{Core, handle_rest};
    use crate::safety::SafetyProfile;
    use crate::safety::regions::ProtectedRegions;
    use serde_json::{Value, json};
    use std::sync::Arc;
    use tokio::sync::mpsc;

    fn cfg() -> Config {
        Config {
            profile: SafetyProfile::Readonly,
            regions: ProtectedRegions::defaults(),
            host: "localhost".into(),
            port: 20000,
            protocol: "TCP".into(),
            t32sys: std::path::PathBuf::from("/tmp/t32"),
            hints: None,
            log_dir: None,
            model: Some("m".into()),
            model_provider: "openai".into(),
            openai_base_url: "http://localhost:8000/v1".into(),
            openai_api_key: "local".into(),
            provider_display_name: None,
            model_display_name: None,
            servers: std::path::PathBuf::from("/tmp/mcpServers.json"),
            cwd: std::path::PathBuf::from("/tmp"),
            home: std::path::PathBuf::from("/tmp/t32-test-home"),
        }
    }

    fn test_core() -> (Arc<Core>, mpsc::Receiver<Value>) {
        let (tx, rx) = mpsc::channel(1024);
        (Arc::new(Core::new(cfg(), tx)), rx)
    }

    fn req(tool: &str, args: Value) -> ToolConfirmationRequest {
        ToolConfirmationRequest {
            tool_name: tool.into(),
            function_call_id: None,
            args,
            acting: None,
            origin: None,
            evidence: Vec::new(),
        }
    }

    /// Wait for the next `permission.asked` event frame (with a safety cap).
    async fn next_asked(rx: &mut mpsc::Receiver<Value>) -> Value {
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("expected an event frame")
                .expect("channel closed");
            let payload = &frame["frame"]["payload"];
            if payload["type"] == "permission.asked" {
                return payload["properties"].clone();
            }
        }
    }

    async fn reply_via_rest(core: &Arc<Core>, rid: &str, reply: &str) -> (u16, Value) {
        handle_rest(
            core,
            "POST",
            &format!("/permission/{rid}/reply"),
            &json!({}),
            &json!({ "reply": reply }),
        )
        .await
    }

    /// Wait for the `permission.replied` frame carrying `rid`.
    async fn next_replied(rx: &mut mpsc::Receiver<Value>, rid: &str) {
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("expected a replied frame")
                .expect("channel closed");
            let payload = &frame["frame"]["payload"];
            if payload["type"] == "permission.replied" && payload["properties"]["requestID"] == rid
            {
                return;
            }
        }
    }

    #[test]
    fn parse_reply_synonyms() {
        assert!(matches!(parse_reply("once"), Reply::Once));
        assert!(matches!(parse_reply("allow"), Reply::Once));
        assert!(matches!(parse_reply("approve"), Reply::Once));
        assert!(matches!(parse_reply("approved"), Reply::Once));
        assert!(matches!(parse_reply("always"), Reply::Always));
        assert!(matches!(parse_reply("allow_always"), Reply::Always));
        assert!(matches!(parse_reply("allowed"), Reply::Always));
        assert!(matches!(parse_reply("reject"), Reply::Reject));
        assert!(matches!(parse_reply("deny"), Reply::Reject));
        assert!(matches!(parse_reply("rejected"), Reply::Reject));
        assert!(matches!(parse_reply("whatever"), Reply::Reject));
    }

    #[tokio::test]
    async fn asked_shape_once_approves_and_replied() {
        let (core, mut rx) = test_core();
        let mut handler = HitlHandler::new(core.clone());
        handler.timeout = Duration::from_secs(5);

        let task = tokio::spawn(async move {
            let h = handler;
            h.decide(&req(
                "write_register",
                json!({"register": "R0", "value": 1}),
            ))
            .await
        });

        let asked = next_asked(&mut rx).await;
        assert!(
            asked["id"].as_str().unwrap().starts_with("per_"),
            "id: {asked}"
        );
        assert_eq!(asked["permission"], "write_register");
        assert_eq!(asked["sessionID"], "");
        assert_eq!(asked["patterns"][0], r#"{"register":"R0","value":1}"#);
        assert_eq!(asked["metadata"]["args"], asked["patterns"][0]);
        assert!(asked["always"].is_array());
        let rid = asked["id"].as_str().unwrap().to_string();

        let (st, rep) = reply_via_rest(&core, &rid, "once").await;
        assert_eq!(st, 200);
        assert_eq!(rep["reply"], "once");
        let decision = task.await.unwrap().unwrap();
        assert!(matches!(decision, ToolConfirmationDecision::Approve));

        next_replied(&mut rx, &rid).await;
    }

    #[tokio::test]
    async fn always_reply_memorizes_and_skips_dialog() {
        let (core, mut rx) = test_core();
        let mut handler = HitlHandler::new(core.clone());
        handler.timeout = Duration::from_secs(5);

        let task = tokio::spawn(async move {
            let h = handler;
            let first = h
                .decide(&req("write_register", json!({"register": "R0"})))
                .await;
            let second = h
                .decide(&req("write_register", json!({"register": "R1"})))
                .await;
            (first, second)
        });

        let asked = next_asked(&mut rx).await;
        let rid = asked["id"].as_str().unwrap().to_string();
        let (st, rep) = reply_via_rest(&core, &rid, "always").await;
        assert_eq!(st, 200);
        assert_eq!(rep["reply"], "always");

        let (first, second) = task.await.unwrap();
        assert!(matches!(first.unwrap(), ToolConfirmationDecision::Approve));
        assert!(
            matches!(second.unwrap(), ToolConfirmationDecision::Approve),
            "always 记忆后放行"
        );
        assert!(
            core.always_allowed
                .lock()
                .unwrap()
                .contains("write_register")
        );
    }

    #[tokio::test]
    async fn reject_maps_to_deny() {
        let (core, mut rx) = test_core();
        let mut handler = HitlHandler::new(core.clone());
        handler.timeout = Duration::from_secs(5);
        let task = tokio::spawn(async move { handler.decide(&req("go", json!({}))).await });
        let asked = next_asked(&mut rx).await;
        let rid = asked["id"].as_str().unwrap().to_string();
        let _ = reply_via_rest(&core, &rid, "reject").await;
        let decision = task.await.unwrap().unwrap();
        assert!(matches!(decision, ToolConfirmationDecision::Deny));
        next_replied(&mut rx, &rid).await;
    }

    #[tokio::test]
    async fn timeout_errors_and_still_replied() {
        let (core, mut rx) = test_core();
        let mut handler = HitlHandler::new(core.clone());
        handler.timeout = Duration::from_millis(50);
        let task = tokio::spawn(async move { handler.decide(&req("break_", json!({}))).await });
        let asked = next_asked(&mut rx).await;
        let rid = asked["id"].as_str().unwrap().to_string();
        let result = task.await.unwrap();
        assert!(result.is_err(), "超时必须返回 Err（拒绝语义）");
        next_replied(&mut rx, &rid).await;
        // pending 已清理
        assert!(core.pending_perm.lock().unwrap().is_empty());
        assert!(core.pending_perm_meta.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn unknown_rid_reply_is_tolerated() {
        let (core, _rx) = test_core();
        let (st, rep) = reply_via_rest(&core, "per_nope", "always").await;
        assert_eq!(st, 200);
        assert_eq!(rep["ok"], true);
        assert_eq!(rep["reply"], "always");
    }

    #[tokio::test]
    async fn session_id_flows_into_asked() {
        let (core, mut rx) = test_core();
        let mut handler = HitlHandler::new(core.clone());
        handler.timeout = Duration::from_secs(5);
        handler.set_session("ses_abc");
        let task = tokio::spawn(async move { handler.decide(&req("go", json!({}))).await });
        let asked = next_asked(&mut rx).await;
        assert_eq!(asked["sessionID"], "ses_abc");
        let rid = asked["id"].as_str().unwrap().to_string();
        let _ = reply_via_rest(&core, &rid, "once").await;
        next_replied(&mut rx, &rid).await;
        drop(task);
    }

    #[tokio::test]
    async fn permission_list_lists_pending() {
        let (core, mut rx) = test_core();
        let mut handler = HitlHandler::new(core.clone());
        handler.timeout = Duration::from_secs(5);
        let task = tokio::spawn(async move { handler.decide(&req("go", json!({}))).await });
        let _asked = next_asked(&mut rx).await;
        let (st, list) = handle_rest(&core, "GET", "/permission", &json!({}), &json!({})).await;
        assert_eq!(st, 200);
        let data = list["data"].as_array().unwrap();
        assert_eq!(data.len(), 1);
        let rid = data[0]["id"].as_str().unwrap().to_string();
        let _ = reply_via_rest(&core, &rid, "once").await;
        next_replied(&mut rx, &rid).await;
        drop(task);
        // 回执后列表清空
        let (_, list) = handle_rest(&core, "GET", "/permission", &json!({}), &json!({})).await;
        assert!(list["data"].as_array().unwrap().is_empty());
    }
}
