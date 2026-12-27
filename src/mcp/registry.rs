//! Toolset registry (M3 Task 5): connect configured MCP servers with
//! `McpToolset` (one toolset per server, named), and reject startup when two
//! servers expose the same tool (Q1 decision — a single broker needs one
//! transport).
//!
//! adk API facts (probed from `adk-tool-3.0.0/src/mcp/`):
//! - stdio: `rmcp::transport::TokioChildProcess` + `AdkClientHandler` +
//!   `ClientServiceExt::serve_with_lifecycle` → `McpToolset::new(client).with_name(name)`;
//!   `ClientLifecycleMode::Initialize` is the default and the safest mode (reaches
//!   both 2024/2025 and 2026 protocol generations).
//! - `Toolset::tools(ctx)` needs an `Arc<dyn ReadonlyContext>` — use
//!   `adk::tool::SimpleToolContext::new(caller)` for non-agent callers.
//! - tool origin is `mcp:<toolset name>`; tool names via `Tool::name(&self) -> &str`.
//!
//! streamable_http is deferred: the `mcp-http` feature cannot be resolved
//! offline (missing `android_system_properties` in the cargo cache, see ledger
//! ruling) — HTTP configs fail closed with an explicit reason.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::adk::tool::mcp::{
    AdkClientHandler, AutoDeclineElicitationHandler, ClientLifecycleMode, ClientServiceExt,
    McpToolset, rmcp::transport::TokioChildProcess,
};
use crate::adk::tool::{SimpleToolContext, Toolset};
use crate::mcp::config::{ServerConfig, Transport, overlap_report};

/// Connect every configured server, one named toolset each.
///
/// Fails closed: any connection error aborts startup (previously connected
/// toolsets are closed), and overlapping tool names across servers reject the
/// whole startup with an actionable message.
pub async fn connect_servers(
    servers: &[ServerConfig],
) -> Result<Vec<McpToolset<AdkClientHandler>>, String> {
    let mut toolsets: Vec<McpToolset<AdkClientHandler>> = Vec::new();
    for server in servers {
        match &server.transport {
            Transport::Stdio => {
                let cmd = &server.command;
                let mut command = tokio::process::Command::new(&cmd[0]);
                command.args(&cmd[1..]);
                command.envs(&server.env);
                let transport = TokioChildProcess::new(command)
                    .map_err(|e| format!("server {}: 拉起子进程失败: {e}", server.name))?;
                let client = AdkClientHandler::new(Arc::new(AutoDeclineElicitationHandler))
                    .serve_with_lifecycle(transport, ClientLifecycleMode::Initialize)
                    .await
                    .map_err(|e| format!("server {}: 连接失败: {e}", server.name))?;
                toolsets.push(McpToolset::new(client).with_name(server.name.clone()));
            }
            Transport::StreamableHttp => {
                return Err(format!(
                    "server {}: streamable_http 传输当前不可用（mcp-http feature 离线无法解析），请改用 stdio 配置同一 broker",
                    server.name
                ));
            }
        }
    }

    // Overlap check needs real tool lists, so it runs after connect.
    if let Err(e) = check_overlap(&toolsets).await {
        for t in &toolsets {
            t.close().await;
        }
        return Err(e);
    }
    Ok(toolsets)
}

/// Build `server → tools` map and reject startup on cross-server overlap.
async fn check_overlap(toolsets: &[McpToolset<AdkClientHandler>]) -> Result<(), String> {
    let ctx = Arc::new(SimpleToolContext::new("connect_servers"));
    let mut per_server: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for ts in toolsets {
        let tools = ts
            .tools(ctx.clone())
            .await
            .map_err(|e| format!("server {}: 工具列表获取失败: {e}", ts.name()))?;
        per_server.insert(
            ts.name().to_string(),
            tools.iter().map(|t| t.name().to_string()).collect(),
        );
    }
    let overlaps = overlap_report(&per_server);
    if overlaps.is_empty() {
        return Ok(());
    }
    let mut tools: Vec<String> = Vec::new();
    let mut servers: Vec<String> = Vec::new();
    for (tool, owners) in &overlaps {
        tools.push(tool.clone());
        for o in owners {
            if !servers.contains(o) {
                servers.push(o.clone());
            }
        }
    }
    Err(format!(
        "工具 [{}] 被多个 server 暴露（{}），已拒绝启动。同一 broker 只需配一个 transport。",
        tools.join(", "),
        servers.join(", ")
    ))
}

/// Close every toolset, tolerating individual failures (shutdown path).
pub async fn close_all(toolsets: &[McpToolset<AdkClientHandler>]) {
    for ts in toolsets {
        ts.close().await;
    }
}
