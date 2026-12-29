//! Agent assembly (M3 Task 9): `LlmAgent` + `Runner` from settings, plus the
//! system prompt (`prompt`) and the diff-based event translator (`events`).
//!
//! `assemble` is pure wiring: model, identity, policy, HITL handler, toolsets.
//! The model-missing branch is the caller's job (Task 10); `assemble` takes
//! `settings.model` as given.

pub mod events;
pub mod prompt;

#[cfg(test)]
pub mod testing;

/// 回合开始时的占位文本（runtime 装配中）。`events.rs` 与 `turn.rs` 共用。
pub const PLACEHOLDER_START: &str = "⏳ 正在启动 TRACE32 调试智能体（连接 MCP + 目标板）…";
/// runtime 就绪后的占位文本（等模型首个事件）。
pub const PLACEHOLDER_READY: &str = "🤔 智能体正在分析（连接已就绪）…";

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::adk::model::{OpenAICompatible, OpenAICompatibleConfig};
use crate::adk::runner::Runner;
use crate::adk::session::InMemorySessionService;
use crate::adk::tool::McpToolset;
use crate::adk::tool::mcp::AdkClientHandler;
use crate::config::Config;
use crate::safety::hitl::HitlHandler;
use crate::safety::policy::TierPolicy;

/// `agent` 模块的分层错误（Backend Modularization Task 5）。
///
/// **`Display` 输出逐字节复现旧 `String`**：`assemble` 的错误经
/// `agent/events/runtime.rs:137` 的 `agent 装配失败：{e}` 包装后成为
/// `ensure_runtime` 的 `Err`，最终落在 `agent/events/turn.rs:195` 的
/// `❌ agent 启动失败：{err}` part 文本上（用户在 TUI 里看到的就是这串）。
/// 冻结判据：`src/agent/events/turn/tests.rs::error_text_startup_failure_is_byte_frozen`。
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// `TRACE32_MODEL` 未配置。旧串：`TRACE32_MODEL is not configured`。
    #[error("TRACE32_MODEL is not configured")]
    ModelNotConfigured,

    /// OpenAI 兼容模型客户端构建失败。旧串：`model client: {e}`。
    #[error("model client: {0}")]
    ModelClient(#[source] crate::adk::AdkError),

    /// `LlmAgent` 构建失败。旧串：`agent: {e}`。
    #[error("agent: {0}")]
    Agent(#[source] crate::adk::AdkError),

    /// `Runner` 构建失败。旧串：`runner: {e}`。
    #[error("runner: {0}")]
    Runner(#[source] crate::adk::AdkError),
}

/// A running agent: the runner and its connected toolsets (ownership kept so
/// the host can close them on shutdown).
pub struct AgentRuntime {
    pub runner: Runner,
    pub toolsets: Vec<McpToolset<AdkClientHandler>>,
    /// 有效模型指纹（model/baseURL/apiKey），会话选模型变化时据此重建。
    pub model_key: String,
    /// Keep the policy/hitl arms alive: adk holds them as `Arc<dyn ..>`.
    _policy: Arc<TierPolicy>,
    _hitl: Arc<HitlHandler>,
}

/// Stable identity for the effective LLM target.
pub fn model_key(model: &str, base_url: &str, api_key: &str) -> String {
    serde_json::json!([model, base_url, api_key]).to_string()
}

impl AgentRuntime {
    /// Close every connected toolset (shutdown path).
    pub async fn close_all(&self) {
        crate::mcp::registry::close_all(&self.toolsets).await;
    }

    /// Point the HITL handler at the session currently running a turn
    /// (approval requests carry no session id; Task 8 ruling).
    pub fn set_session(&self, sid: &str) {
        self._hitl.set_session(sid);
    }

    /// Start a fresh turn: drop the session's same-turn approval-dedupe table.
    ///
    /// Without this, "same turn" silently becomes "same handler lifetime" —
    /// a repeat write in turn 2 would reuse turn 1's answer with no dialog.
    /// CLAUDE.md scopes decision reuse to 「同一轮内」, so the table has to die
    /// at the turn boundary.
    pub fn begin_turn(&self) {
        self._hitl.begin_turn();
    }
}

/// Wire an OpenAI-compatible model, policy, HITL handler and toolsets into a
/// runner. Returns a human-readable reason on failure.
///
/// `cancel` is the runtime's **root** cancellation token (one per session,
/// never itself cancelled — see `RuntimeCache::agent_root_token`). adk reads
/// it at build time (`Runner::build` snapshots `RunnerConfig::cancellation_token`),
/// so it must outlive any single turn: a runtime built without one gets a
/// token nobody can ever fire, and a runtime built with a *turn* token keeps
/// that token forever (the cache-hit path never re-reads it) — every later
/// turn's cancel would be a no-op adk never sees. adk derives a per-run child
/// from this root and `Runner::interrupt` cancels that child, so the cancel
/// works for every turn without rebuilding the runtime.
pub fn assemble(
    settings: &Config,
    toolsets: Vec<McpToolset<AdkClientHandler>>,
    policy: Arc<TierPolicy>,
    hitl: Arc<HitlHandler>,
    cancel: CancellationToken,
) -> Result<AgentRuntime, Error> {
    let model = settings.model.as_deref().ok_or(Error::ModelNotConfigured)?;
    let llm = OpenAICompatible::new(
        OpenAICompatibleConfig::new(&settings.openai_api_key, model)
            .with_base_url(&settings.openai_base_url),
    )
    .map_err(Error::ModelClient)?;

    let mut builder = crate::adk::agent::LlmAgentBuilder::new("trace32")
        .model(Arc::new(llm))
        .instruction(prompt::system_prompt());
    for toolset in &toolsets {
        builder = builder.toolset(Arc::new(toolset.clone()));
    }
    let agent = builder.build().map_err(Error::Agent)?;

    let runner = Runner::builder()
        .app_name("trace32-agent")
        .agent(Arc::new(agent))
        .session_service(Arc::new(InMemorySessionService::new()))
        .tool_policy(policy.clone())
        // Hand adk the runtime's root token (see the doc comment above):
        // adk snapshots this at build time and derives a per-run child, so
        // `Runner::interrupt` can stop any turn — including turns served by
        // a cached runtime — without rebuilding.
        .cancellation_token(cancel)
        .run_config(crate::adk::RunConfig {
            tool_confirmation_handler: Some(hitl.clone()),
            // Fail-closed: a confirmation that outlives the handler's own
            // 300 s timeout must deny, not fall through undecided.
            deny_on_confirmation_timeout: true,
            ..crate::adk::RunConfig::default()
        })
        .build()
        .map_err(Error::Runner)?;

    Ok(AgentRuntime {
        runner,
        toolsets,
        model_key: model_key(model, &settings.openai_base_url, &settings.openai_api_key),
        _policy: policy,
        _hitl: hitl,
    })
}
