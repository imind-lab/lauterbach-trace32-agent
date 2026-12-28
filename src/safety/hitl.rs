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

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use crate::adk::async_trait;
use crate::adk::{AdkError, ErrorComponent, ToolConfirmationDecision, ToolConfirmationRequest};
use crate::direct::rest::{Approvals, Events};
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
///
/// Task 2: 只拿两项能力 —— [`Approvals`]（待批表 + standing always 名单）与
/// [`Events`]（发 `permission.asked` / `permission.replied`）。原先这里拿的是
/// 整个 `Arc<Core>`，于是「审批模块」在类型上能改会话、读设置、动 runtime
/// 缓存 —— 边界只写在注释里。现在它拿不到，也写不出来。
pub struct HitlHandler {
    approvals: Arc<dyn Approvals>,
    events: Arc<dyn Events>,
    /// How long to wait for the TUI reply before treating it as a denial.
    pub timeout: Duration,
    session_id: std::sync::Mutex<String>,
}

impl std::fmt::Debug for HitlHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HitlHandler")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl HitlHandler {
    pub fn new(approvals: Arc<dyn Approvals>, events: Arc<dyn Events>) -> Self {
        Self {
            approvals,
            events,
            timeout: Duration::from_secs(300),
            session_id: std::sync::Mutex::new(String::new()),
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
        if self.approvals.always_allowed_contains(&tool) {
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
        self.approvals.pending_perm_insert(&rid, tx);
        self.approvals.pending_perm_meta_insert(&rid, asked.clone());
        self.events.publish("permission.asked", asked);

        let decision = match tokio::time::timeout(self.timeout, rx).await {
            Ok(Ok(reply)) => match parse_reply(&reply) {
                Reply::Once => ToolConfirmationDecision::Approve,
                Reply::Always => {
                    self.approvals.always_allowed_insert(&tool);
                    ToolConfirmationDecision::Approve
                }
                Reply::Reject => ToolConfirmationDecision::Deny,
            },
            // Timeout (or dropped sender): treat as denial, take the card down.
            Ok(Err(_)) | Err(_) => {
                eprintln!("[direct] permission {rid} timeout");
                self.events.publish(
                    "permission.replied",
                    json!({ "sessionID": sid, "requestID": rid }),
                );
                self.approvals.pending_perm_take(&rid);
                self.approvals.pending_perm_meta_take(&rid);
                return Err(AdkError::timeout(
                    ErrorComponent::Tool,
                    "PERM_TIMEOUT",
                    format!("permission {rid} timeout"),
                ));
            }
        };
        // Take the card down (idempotent cleanup).
        self.events.publish(
            "permission.replied",
            json!({ "sessionID": sid, "requestID": rid }),
        );
        self.approvals.pending_perm_take(&rid);
        self.approvals.pending_perm_meta_take(&rid);
        Ok(decision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adk::ToolConfirmationHandler; // trait must be in scope for `decide(&self, ...)` calls
    use crate::config::Config;
    use crate::direct::rest::{Approvals, Core, Events, handle_rest};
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

    /// `HitlHandler` 的两项能力都来自同一个 `Core`（`Core` 同时实现
    /// `Approvals` 与 `Events`）—— 生产代码在 `ensure_runtime` 里也是这么拆的，
    /// 只是拆成两个 trait object。测试里共用一个 `Core` 才能继续用
    /// `reply_via_rest` 走真实 REST 路径落回执（断言不变，只换取材方式）。
    fn handler(core: &Arc<Core>) -> HitlHandler {
        HitlHandler::new(
            core.clone() as Arc<dyn Approvals>,
            core.clone() as Arc<dyn Events>,
        )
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
    fn hitl_constructor_takes_views_not_core() {
        // 类型不符则此赋值编译失败 —— 这就是断言。它钉住两件事：
        // ① `HitlHandler::new` 不再接受 `Arc<Core>`（暴露面过宽）；
        // ② 审批模块只能拿到「审批」与「发事件」两项能力，拿不到会话、
        //    设置或 runtime 缓存。
        //
        // 反面（刻意不可编译，靠类型检查而非运行时断言）：
        //   let _: fn(Arc<Core>) -> HitlHandler = HitlHandler::new;
        //
        // 注意：不要试图用运行时测试断言「trait 方法集合恰好等于职责表」——
        // Rust 无法在运行时反射 trait 方法，那样写出来是恒真断言。方法集的
        // 正确性由设计文档的职责表 + 代码评审保证。
        let _: fn(Arc<dyn Approvals>, Arc<dyn Events>) -> HitlHandler = HitlHandler::new;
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
        let mut handler = handler(&core);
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
        let mut handler = handler(&core);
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
        assert!(core.always_allowed_contains("write_register"));
    }

    #[tokio::test]
    async fn reject_maps_to_deny() {
        let (core, mut rx) = test_core();
        let mut handler = handler(&core);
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
        let mut handler = handler(&core);
        handler.timeout = Duration::from_millis(50);
        let task = tokio::spawn(async move { handler.decide(&req("break_", json!({}))).await });
        let asked = next_asked(&mut rx).await;
        let rid = asked["id"].as_str().unwrap().to_string();
        let result = task.await.unwrap();
        assert!(result.is_err(), "超时必须返回 Err（拒绝语义）");
        next_replied(&mut rx, &rid).await;
        // 超时路径把两张表都清干净，改前是两条断言（`pending_perm` 与
        // `pending_perm_meta` 各自 `.lock().unwrap().is_empty()`）；两条都留着，
        // 否则删掉 `decide` 里的 oneshot 清理不会有测试变红（清理是两条独立
        // 语句，`unknown_rid_reply_is_tolerated` 不走超时路径）。为此
        // `Approvals` 加了只读的 `pending_perm_len` —— 与 `running_len` 同理：
        // 那个方法也是为保住改前断言才加的，只读长度不扩大 `Approvals` 的能力
        // 类（它本来就允许往这张表插入与取走）。
        assert!(core.pending_perm_len() == 0, "超时后 oneshot 表必须清空");
        assert!(core.pending_perm_meta_list().is_empty());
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
        let mut handler = handler(&core);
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
        let mut handler = handler(&core);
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
