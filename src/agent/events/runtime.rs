//! 懒装配与 adk 会话 get-or-create（Backend Modularization Task 4：从
//! `agent/events.rs` 搬出，逻辑逐字不变）。
//!
//! 这两个函数要的是 `AgentRuntime` 的**具体类型**（`runner.session_service()`、
//! `model_key` 字段、`toolsets` 所有权），不是 `TurnRuntime` 接缝的能力。为此再
//! 抽一层 `AgentFactory` trait 只会多一个没有第二个实现的抽象 —— 编排的可测性
//! 来自接缝，不来自装配。

use std::sync::Arc;

use serde_json::Value;

use crate::adk::session::CreateRequest;
use crate::direct::rest::Core;
use crate::direct::rest::{AgentSlot, Events, RuntimeCache, SettingsView};
use crate::direct::shape;
use crate::safety::hitl::HitlHandler;
use crate::safety::policy::TierPolicy;

use super::placeholder::session_model;

/// 有效模型配置：会话选真实 provider 时按 config.json 的 baseURL/apiKey
/// 构建；否则回落全局设置（env/config.json 默认模型）。
struct EffectiveModel {
    model: String,
    base_url: String,
    api_key: String,
    label: String,
}

fn resolve_effective_model(
    core: &Core,
    sid: &str,
    settings: &crate::config::Config,
) -> EffectiveModel {
    if let Some(m) = session_model(core, sid) {
        let pid = m
            .get("providerID")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let mid = m
            .get("modelID")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !pid.is_empty() && pid != shape::PROVIDER_ID {
            let cfg = crate::config_json::load_config_json(&settings.home);
            let opts = cfg
                .get("provider")
                .and_then(Value::as_object)
                .and_then(|p| p.get(pid))
                .and_then(Value::as_object)
                .and_then(|e| e.get("options"))
                .and_then(Value::as_object);
            let base = opts
                .and_then(|o| o.get("baseURL"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            if let (Some(base), Some(mid)) = (base, (!mid.is_empty()).then(|| mid.to_string())) {
                let key = opts
                    .and_then(|o| o.get("apiKey"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("none")
                    .to_string();
                return EffectiveModel {
                    label: format!("{pid}/{mid}"),
                    model: mid,
                    base_url: base,
                    api_key: key,
                };
            }
            eprintln!(
                "[direct] config.json 无 provider.{pid} 可用段（缺 baseURL 或段不存在），保持当前默认"
            );
        }
    }
    EffectiveModel {
        model: settings.model.clone().unwrap_or_default(),
        base_url: settings.openai_base_url.clone(),
        api_key: settings.openai_api_key.clone(),
        label: settings
            .model
            .clone()
            .unwrap_or_else(|| "未配置模型".to_string()),
    }
}

/// Lazily build (and cache per sid) the agent runtime: MCP toolsets +
/// policy + HITL handler + runner. Failures are not cached so the next
/// prompt can retry. 缓存按会话 + 有效模型键校验，模型切换时关闭旧 toolset
/// 并重建。
pub async fn ensure_runtime(
    core: &Arc<Core>,
    sid: &str,
) -> Result<Arc<crate::agent::AgentRuntime>, String> {
    let settings = core.settings();
    let effective = resolve_effective_model(core, sid, &settings);
    let desired_key =
        crate::agent::model_key(&effective.model, &effective.base_url, &effective.api_key);
    // 缓存命中直接返回；未命中（或模型指纹变了）则拿到旧 runtime 交给下面
    // 关闭重建 —— `close_all` 要 await，不能在持锁期间做，所以「取」与
    // 「存」是两次视图调用。
    match core.agent_take(sid, &desired_key) {
        AgentSlot::Hit(rt) => return Ok(rt),
        AgentSlot::Miss(Some(old)) => old.close_all().await,
        AgentSlot::Miss(None) => {}
    }
    let mut servers =
        crate::mcp::config::parse_servers_with_home(&settings.servers, &settings.home)
            .map_err(|e| format!("MCP 配置加载失败：{e}"))?;
    crate::mcp::config::apply_connection_env_defaults(&mut servers, &settings);
    // `connect_servers` 回 `mcp::Error`（Task 5 的分层错误），但本函数的
    // `Result<_, String>` 是 Task 3 定下的 `TurnRuntime::ensure` 接缝形状，
    // Task 5 不改它（见 task-5-dispatch-notes.md 第 4 节）。所以这里把
    // `Display` 转成 `String` —— 与上面 `parse_servers_with_home` 的
    // `format!("MCP 配置加载失败：{e}")` 同一条边界，逐字节等价于改前的
    // `?`（旧 `connect_servers` 直接回 `String`）。
    let toolsets = crate::mcp::registry::connect_servers(&servers)
        .await
        .map_err(|e| e.to_string())?;
    let policy = Arc::new(TierPolicy::new(settings.profile, settings.regions.clone()));
    // 审批模块只拿它真正需要的两项能力（Task 2）：待批表 + 发事件。
    let hitl = Arc::new(HitlHandler::new(
        core.clone() as Arc<dyn crate::direct::rest::Approvals>,
        core.clone() as Arc<dyn Events>,
    ));
    let mut effective_settings = settings;
    effective_settings.model = Some(effective.model.clone());
    effective_settings.openai_base_url = effective.base_url.clone();
    effective_settings.openai_api_key = effective.api_key.clone();
    let rt = crate::agent::assemble(
        &effective_settings,
        toolsets,
        policy,
        hitl,
        // **会话根令牌，不是在飞回合的令牌**（F2）。adk 在 `Runner::build` 时把
        // `RunnerConfig::cancellation_token` 快照下来，而上面
        // `AgentSlot::Hit` 分支在 `assemble` 之前就返回了 —— 把回合令牌交给
        // adk，缓存命中的那一轮拿到的就是**建 runtime 那一轮**的令牌：`model_key`
        // 不含回合成分，所以第二轮起取消的是一个 adk 再也看不到的陈旧令牌，
        // Esc 之后 MCP 调用照跑到底。根令牌按会话存活、自身从不取消，adk 每次
        // run 派生 child，`Runner::interrupt` 取消那个 child —— 取消对每一轮都
        // 有效，而 runtime 不必重建（重建 = 每轮重开 MCP 连接，正是缓存要避开的）。
        core.agent_root_token(sid),
    )
    .map_err(|e| format!("agent 装配失败：{e}"))?;
    eprintln!("[direct] 会话模型 → {}", effective.label);
    let rt = Arc::new(rt);
    core.agent_insert(sid, rt.clone());
    Ok(rt)
}

/// adk requires the session to exist before `runner.run` (probe: a missing
/// session surfaces as a stream error). Get-or-create; a conflicting create
/// changes nothing and is the expected second-turn outcome.
pub async fn ensure_adk_session(
    runtime: &crate::agent::AgentRuntime,
    sid: &str,
) -> Result<(), String> {
    let svc = runtime.runner.session_service().clone();
    let req = CreateRequest {
        app_name: runtime.runner.app_name().to_string(),
        user_id: "user".to_string(),
        session_id: Some(sid.to_string()),
        state: Default::default(),
    };
    match svc.create(req).await {
        Ok(_) => Ok(()),
        Err(e) if e.code == "session.already_exists" => Ok(()),
        Err(e) => Err(format!("会话创建失败：{e}")),
    }
}

#[cfg(test)]
mod tests;
