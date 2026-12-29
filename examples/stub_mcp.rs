//! Minimal stdio MCP server used as a test fixture (M3 Task 5).
//!
//! Tool table mirrors the lauterbach-trace32-mcp error/tool shapes:
//! - `get_state` → `{"state": 0}` (stopped)
//! - `get_slow_state` — param `ms`; sleeps, then `{"state": 0}`. `get_` 前缀
//!   分类为 Read（全档位放行），所以它给 e2e 提供一个「可放行、可拖慢、
//!   完成后必然触发续跑模型请求」的窗口（`tests/e2e_m3.rs` 场景 4b）。
//! - `read_memory` — param `address`; without `D:`/`P:` prefix → error shape
//!   `{"error","message","suggestion"}` (single text block, isError); valid → `{"data","length"}`
//! - `write_memory_typed` → fixed `{"ok": true}`
//! - `error_tool` → fixed error shape
//! - `slow_tool` — param `ms`, sleeps, then `{"ok": true}`
//!
//! Spawned by `tests/mcp_registry.rs` via `target/debug/examples/stub_mcp`.

use std::sync::Arc;

use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    },
    service::{RequestContext, serve_server},
};

fn schema(v: serde_json::Value) -> Arc<serde_json::Map<String, serde_json::Value>> {
    Arc::new(serde_json::from_value(v).expect("stub schema must be an object"))
}

fn tool(name: &str, description: &str, properties: serde_json::Value) -> Tool {
    Tool::new(
        name.to_string(),
        description.to_string(),
        schema(serde_json::json!({
            "type": "object",
            "properties": properties,
            "additionalProperties": false,
        })),
    )
}

fn error_result(message: &str, suggestion: &str) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(
        serde_json::json!({
            "error": "stub_error",
            "message": message,
            "suggestion": suggestion,
        })
        .to_string(),
    )])
}

fn success_result(v: serde_json::Value) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(v.to_string())])
}

#[derive(Debug, Default)]
struct StubMcpServer;

impl ServerHandler for StubMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(vec![
            tool(
                "get_state",
                "Get the target state (0=stopped)",
                serde_json::json!({}),
            ),
            tool(
                "get_slow_state",
                "Get the target state after sleeping `ms` milliseconds",
                serde_json::json!({"ms": {"type": "number"}}),
            ),
            tool(
                "read_memory",
                "Read memory at an address; address needs D:/P: prefix",
                serde_json::json!({
                    "address": {"type": "string"},
                    "length": {"type": "number", "description": "optional length in bytes"},
                }),
            ),
            tool(
                "write_memory_typed",
                "Write memory (typed); always succeeds in the stub",
                serde_json::json!({
                    "address": {"type": "string"},
                    "type": {"type": "number"},
                }),
            ),
            tool(
                "error_tool",
                "Always returns the fixed error shape",
                serde_json::json!({}),
            ),
            tool(
                "slow_tool",
                "Sleeps `ms` milliseconds then returns ok",
                serde_json::json!({"ms": {"type": "number"}}),
            ),
        ]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let args = request.arguments.as_ref();
        let result = match request.name.as_ref() {
            "get_state" => success_result(serde_json::json!({"state": 0})),
            "get_slow_state" => {
                let ms = args
                    .and_then(|m| m.get("ms"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                success_result(serde_json::json!({"state": 0}))
            }
            "read_memory" => {
                let Some(address) = args.and_then(|m| m.get("address")).and_then(|a| a.as_str())
                else {
                    return Ok(error_result("缺少 address 参数", "例如 D:0x20000000").into());
                };
                if !(address.starts_with("D:") || address.starts_with("P:")) {
                    return Ok(error_result("地址需要 D:/P: 前缀", "例如 D:0x20000000").into());
                }
                let data = "deadbeef";
                let length = args
                    .and_then(|m| m.get("length"))
                    .and_then(|l| l.as_u64())
                    .unwrap_or((data.len() / 2) as u64);
                success_result(serde_json::json!({"data": data, "length": length}))
            }
            "write_memory_typed" => success_result(serde_json::json!({"ok": true})),
            "error_tool" => error_result("固定错误：stub error_tool", "无建议"),
            "slow_tool" => {
                let ms = args
                    .and_then(|m| m.get("ms"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                success_result(serde_json::json!({"ok": true}))
            }
            other => {
                return Ok(error_result(&format!("未知工具 {other}"), "检查工具名").into());
            }
        };
        Ok(result.into())
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (reader, writer) = rmcp::transport::stdio();
    let running = serve_server(StubMcpServer, (reader, writer)).await?;
    running.waiting().await?;
    Ok(())
}
