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
use crate::mcp::Error;
use crate::mcp::config::{ServerConfig, Transport, overlap_report};

/// Connect every configured server, one named toolset each.
///
/// Fails closed: any connection error aborts startup (previously connected
/// toolsets are closed), and overlapping tool names across servers reject the
/// whole startup with an actionable message.
///
/// **F7**：「previously connected toolsets are closed」此前只有循环**后**的重叠
/// 校验遵守；循环里每个 `?`（`Error::Spawn` / `Error::Connect` /
/// `Error::HttpUnsupported`）都直接返回，已 push 的 toolset 随 `Vec` 被 drop。
/// 现在清理挂在**唯一出口**上：循环本体 [`connect_servers_inner`] 的错误一律
/// 冒泡，由 [`connect_servers_with`] 统一判断是否要关。单一清理点，加新的
/// 提前返回也漏不掉。
pub async fn connect_servers(
    servers: &[ServerConfig],
) -> Result<Vec<McpToolset<AdkClientHandler>>, Error> {
    connect_servers_with(servers, &mut None).await
}

/// [`connect_servers`] 的可选钩子版本，**只为让「中止时真的关了」可测**。
///
/// `closed` 非 `None` 时，中止路径每关掉一个 toolset 就往里 push 它的名字。
/// 生产路径传 `None`，行为与 [`connect_servers`] 逐字节相同。
///
/// 为什么需要这个钩子：`connect_servers` 在错误路径上**不返回** toolset，
/// 外部拿不到那个对象，所以「关没关」从外面观测不到。而 rmcp 3.12 的
/// `ChildWithCleanup` 有 `Drop` impl（会 kill 子进程），所以「子进程消不消失」
/// 也观测不到差异 —— 两条常见的观测路都被依赖版本堵住了。钩子让断言落在
/// **本仓自己的控制流**上，而不是落在第三方类型的行为上。
pub async fn connect_servers_with(
    servers: &[ServerConfig],
    closed: &mut Option<Vec<String>>,
) -> Result<Vec<McpToolset<AdkClientHandler>>, Error> {
    let mut toolsets: Vec<McpToolset<AdkClientHandler>> = Vec::new();
    let result = connect_servers_inner(servers, &mut toolsets).await;
    if result.is_err() {
        *closed = Some(toolsets.iter().map(|t| t.name().to_string()).collect());
        close_on_abort(&mut toolsets).await;
    }
    result.map(|()| toolsets)
}

/// 连接循环本体。错误一律经 `?` 冒泡，**不在这里清理** —— 清理由
/// [`connect_servers_with`] 的统一出口做（单一清理点，漏不掉）。
async fn connect_servers_inner(
    servers: &[ServerConfig],
    toolsets: &mut Vec<McpToolset<AdkClientHandler>>,
) -> Result<(), Error> {
    for server in servers {
        match &server.transport {
            Transport::Stdio => {
                let cmd = &server.command;
                let mut command = tokio::process::Command::new(&cmd[0]);
                command.args(&cmd[1..]);
                command.envs(&server.env);
                let transport = TokioChildProcess::new(command).map_err(|source| Error::Spawn {
                    name: server.name.clone(),
                    source,
                })?;
                let client = AdkClientHandler::new(Arc::new(AutoDeclineElicitationHandler))
                    .serve_with_lifecycle(transport, ClientLifecycleMode::Initialize)
                    .await
                    .map_err(|source| Error::Connect {
                        name: server.name.clone(),
                        reason: source.to_string(),
                    })?;
                toolsets.push(McpToolset::new(client).with_name(server.name.clone()));
            }
            Transport::StreamableHttp => {
                return Err(Error::HttpUnsupported {
                    name: server.name.clone(),
                });
            }
        }
    }

    // Overlap check needs real tool lists, so it runs after connect.
    check_overlap(toolsets).await
}

/// 关闭已经连上的 toolset，容忍单个失败（启动中止路径 + 关停路径共用）。
///
/// 与 [`close_all`] 同一件事，收在一起免得两份循环各自漂移。
pub async fn close_on_abort(toolsets: &mut Vec<McpToolset<AdkClientHandler>>) {
    for ts in toolsets.iter() {
        ts.close().await;
    }
    toolsets.clear();
}

/// Build `server → tools` map and reject startup on cross-server overlap.
async fn check_overlap(toolsets: &[McpToolset<AdkClientHandler>]) -> Result<(), Error> {
    let ctx = Arc::new(SimpleToolContext::new("connect_servers"));
    let mut per_server: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for ts in toolsets {
        let tools = ts
            .tools(ctx.clone())
            .await
            .map_err(|source| Error::ToolList {
                name: ts.name().to_string(),
                reason: source.to_string(),
            })?;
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
    Err(Error::Overlap {
        tools: tools.join(", "),
        servers: servers.join(", "),
    })
}

/// Close every toolset, tolerating individual failures (shutdown path).
pub async fn close_all(toolsets: &[McpToolset<AdkClientHandler>]) {
    for ts in toolsets {
        ts.close().await;
    }
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;
