//! Agent assembly (M3 Task 9): `LlmAgent` + `Runner` from settings, plus the
//! system prompt (`prompt`) and the diff-based event translator (`events`).
//!
//! `assemble` is pure wiring: model, identity, policy, HITL handler, toolsets.
//! The model-missing branch is the caller's job (Task 10); `assemble` takes
//! `settings.model` as given.

pub mod events;
pub mod prompt;

use std::sync::Arc;

use crate::adk::model::{OpenAICompatible, OpenAICompatibleConfig};
use crate::adk::runner::Runner;
use crate::adk::session::InMemorySessionService;
use crate::adk::tool::McpToolset;
use crate::adk::tool::mcp::AdkClientHandler;
use crate::config::Config;
use crate::safety::hitl::HitlHandler;
use crate::safety::policy::TierPolicy;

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
}

/// Wire an OpenAI-compatible model, policy, HITL handler and toolsets into a
/// runner. Returns a human-readable reason on failure.
pub fn assemble(
    settings: &Config,
    toolsets: Vec<McpToolset<AdkClientHandler>>,
    policy: Arc<TierPolicy>,
    hitl: Arc<HitlHandler>,
) -> Result<AgentRuntime, String> {
    let model = settings
        .model
        .as_deref()
        .ok_or_else(|| "TRACE32_MODEL is not configured".to_string())?;
    let llm = OpenAICompatible::new(
        OpenAICompatibleConfig::new(&settings.openai_api_key, model)
            .with_base_url(&settings.openai_base_url),
    )
    .map_err(|e| format!("model client: {e}"))?;

    let mut builder = crate::adk::agent::LlmAgentBuilder::new("trace32")
        .model(Arc::new(llm))
        .instruction(prompt::system_prompt());
    for toolset in &toolsets {
        builder = builder.toolset(Arc::new(toolset.clone()));
    }
    let agent = builder.build().map_err(|e| format!("agent: {e}"))?;

    let runner = Runner::builder()
        .app_name("trace32-agent")
        .agent(Arc::new(agent))
        .session_service(Arc::new(InMemorySessionService::new()))
        .tool_policy(policy.clone())
        .run_config(crate::adk::RunConfig {
            tool_confirmation_handler: Some(hitl.clone()),
            // Fail-closed: a confirmation that outlives the handler's own
            // 300 s timeout must deny, not fall through undecided.
            // (`tool_confirmation_timeout` stays at the adk default 300 s,
            // which equals `HitlHandler::new`'s own timeout — both are the
            // denial point, the handler's Err wins the race either way.)
            deny_on_confirmation_timeout: true,
            ..crate::adk::RunConfig::default()
        })
        .build()
        .map_err(|e| format!("runner: {e}"))?;

    Ok(AgentRuntime {
        runner,
        toolsets,
        model_key: model_key(model, &settings.openai_base_url, &settings.openai_api_key),
        _policy: policy,
        _hitl: hitl,
    })
}
