//! adk 的 `ToolConfirmationHandler`：向 TUI 发 `permission.asked`、等回执
//! （源码行数门禁拆分时从 `hitl.rs` 搬出，逐字不变）。
//!
//! adk API 事实（`adk-core-3.0.0/src/context.rs` 探得）：
//!
//! - `ToolConfirmationHandler: Debug + Send + Sync`，`async fn decide(&self,
//!   request: &ToolConfirmationRequest) -> Result<ToolConfirmationDecision>`
//!   （context.rs:1525；`adk::*` 重导出）。
//! - `ToolConfirmationRequest { tool_name, function_call_id, args, acting,
//!   origin, evidence }`（context.rs:1203）—— **没有 session id**；本 handler
//!   经 [`HitlHandler::set_session`] 自己带（每回合设一次）。
//! - `ToolConfirmationDecision { Approve, Deny }`（context.rs:988）—— 没有
//!   reason 字段，拒绝的消息是 adk 的默认串。
//!
//! 与计划 Step 3 的散文有分歧（按参考实现的行为）：`permission.replied` 由
//! `decide` 自己发（参考实现的 `finally` 块），所以 TUI 的卡片一定被摘掉 ——
//! **回执到达时和超时时都是**。REST 回执处理器只负责落 oneshot。

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use crate::adk::async_trait;
use crate::adk::{AdkError, ErrorComponent, ToolConfirmationDecision, ToolConfirmationRequest};
use crate::direct::rest::{Approvals, Events};
use crate::direct::shape;
use crate::safety::hitl::reply::{Reply, parse_reply, standing_key};

/// adk `ToolConfirmationHandler` that asks the TUI through the
/// `permission.asked` event and waits for the REST reply.
///
/// Task 2: 只拿两项能力 —— [`Approvals`]（待批表 + standing always 名单）与
/// [`Events`]（发 `permission.asked` / `permission.replied`）。原先这里拿的是
/// 整个 `Arc<Core>`，于是「审批模块」在类型上能改会话、读设置、动 runtime
/// 缓存 —— 边界只写在注释里。现在它拿不到，也写不出来。
/// `Clone` is cheap and shares the same two `Arc` views plus the same
/// session binding, so a cloned handler observes the same standing-rule and
/// same-turn tables. Production holds one; tests clone one to drive two
/// sessions off a single `Core`.
#[derive(Clone)]
pub struct HitlHandler {
    approvals: Arc<dyn Approvals>,
    events: Arc<dyn Events>,
    /// How long to wait for the TUI reply before treating it as a denial.
    pub timeout: Duration,
    session_id: Arc<std::sync::Mutex<String>>,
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
            session_id: Arc::new(std::sync::Mutex::new(String::new())),
        }
    }

    /// Bind this handler to the session currently being run (called once per
    /// turn; the reference receives `sid` per confirmation).
    pub fn set_session(&self, sid: &str) {
        *self.session_id.lock().unwrap() = sid.to_string();
    }

    /// Drop the same-turn dedupe table for the bound session. Called at the
    /// start of every turn: without it "same turn" silently becomes "same
    /// handler lifetime", and a repeat write in turn 2 would reuse turn 1's
    /// answer with no dialog.
    pub fn begin_turn(&self) {
        let sid = self.session_id.lock().unwrap().clone();
        self.approvals.turn_perm_clear(&sid);
    }
}

#[async_trait]
impl crate::adk::ToolConfirmationHandler for HitlHandler {
    async fn decide(
        &self,
        request: &ToolConfirmationRequest,
    ) -> crate::adk::Result<ToolConfirmationDecision> {
        let tool = request.tool_name.clone();
        let sid = self.session_id.lock().unwrap().clone();
        // Scope is (tool, canonical args), never the bare tool name: a
        // different argument set must still prompt.
        let key = standing_key(&tool, &request.args);
        // Standing "always" approval: no dialog, no event. Scoped to this
        // session — one session's "always" never releases another's.
        if self.approvals.always_allowed_contains(&sid, &key) {
            return Ok(ToolConfirmationDecision::Approve);
        }
        // Same-turn dedupe: an identical tool + args repeat inside one turn must
        // not re-prompt. Separate table from the standing rule — this one dies
        // at `begin_turn`.
        if self.approvals.turn_perm_contains(&sid, &key) {
            return Ok(ToolConfirmationDecision::Approve);
        }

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
        self.events.publish("permission.asked", asked).await;

        let decision = match tokio::time::timeout(self.timeout, rx).await {
            Ok(Ok(reply)) => match parse_reply(&reply) {
                Reply::Once => {
                    self.approvals.turn_perm_insert(&sid, &key);
                    ToolConfirmationDecision::Approve
                }
                Reply::Always => {
                    self.approvals.always_allowed_insert(&sid, &key);
                    ToolConfirmationDecision::Approve
                }
                Reply::Reject => ToolConfirmationDecision::Deny,
            },
            // Timeout (or dropped sender): treat as denial, take the card down.
            Ok(Err(_)) | Err(_) => {
                eprintln!("[direct] permission {rid} timeout");
                self.events
                    .publish(
                        "permission.replied",
                        json!({ "sessionID": sid, "requestID": rid }),
                    )
                    .await;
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
        self.events
            .publish(
                "permission.replied",
                json!({ "sessionID": sid, "requestID": rid }),
            )
            .await;
        self.approvals.pending_perm_take(&rid);
        self.approvals.pending_perm_meta_take(&rid);
        Ok(decision)
    }
}
