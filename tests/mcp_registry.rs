//! MCP registry integration tests (M3 Task 5): connect stdio toolsets via the
//! stub MCP server (`examples/stub_mcp.rs`), assert with_name origin, startup
//! overlap rejection, and dead-server failure.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};
use trace32_agent::adk::tool::Toolset;
use trace32_agent::mcp::config::parse_servers;
use trace32_agent::mcp::registry::{close_all, connect_servers};

/// `McpToolset` 不实现 `Debug`，`unwrap_err` 用不了：取 Err 内容。
///
/// Task 5 起 `connect_servers` 回 `trace32_agent::mcp::Error`（thiserror 枚举），
/// 所以这里取的是它的 `Display` —— 与旧的 `String` 逐字节相同（枚举模板就是
/// 从旧 `format!` 串搬过来的），断言内容不变。
fn err_text(
    r: Result<
        Vec<
            trace32_agent::adk::tool::mcp::McpToolset<
                trace32_agent::adk::tool::mcp::AdkClientHandler,
            >,
        >,
        trace32_agent::mcp::Error,
    >,
) -> String {
    match r {
        Err(e) => e.to_string(),
        Ok(_) => panic!("expected Err"),
    }
}

/// Path to the stub server binary built with the examples.
///
/// 普通 `cargo test` 会先构建 examples；`cargo test --test x` 不会——缺失时
/// 现场构建一次兜底。
fn stub_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/examples/stub_mcp");
    if !bin.exists() {
        let status = std::process::Command::new(env!("CARGO"))
            .args(["build", "--offline", "--example", "stub_mcp"])
            .status()
            .expect("failed to run cargo");
        assert!(status.success(), "stub_mcp 示例构建失败");
    }
    bin
}

/// Write an `mcpServers.json` for the given server-name → entry map.
/// `tag` 区分同进程并发测试，避免共享路径互相覆盖。
fn write_servers_json(tag: &str, entries: BTreeMap<&str, Value>) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("t32-mcp-registry-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{tag}.json"));
    fs::write(&path, serde_json::to_string_pretty(&entries).unwrap()).unwrap();
    path
}

fn stdio_entry(command: Vec<String>) -> Value {
    json!({"transport": "stdio", "command": command})
}

#[tokio::test]
async fn stdio_connect_lists_tools_with_name() {
    let p = write_servers_json(
        "stdio-connect",
        BTreeMap::from([(
            "stub",
            stdio_entry(vec![stub_bin().to_string_lossy().into_owned()]),
        )]),
    );
    let servers = parse_servers(&p).unwrap();
    let toolsets = connect_servers(&servers).await.unwrap();
    assert_eq!(toolsets.len(), 1);

    let tools = toolsets[0]
        .tools(std::sync::Arc::new(
            trace32_agent::adk::tool::SimpleToolContext::new("overlap-check"),
        ))
        .await
        .unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
    assert!(
        names.contains(&"get_state") && names.contains(&"read_memory"),
        "names: {names:?}"
    );
    // with_name 生效：工具 origin 是 mcp:<name>
    for t in &tools {
        assert_eq!(t.origin(), "mcp:stub", "tool {}", t.name());
    }
    close_all(&toolsets).await;
}

#[tokio::test]
async fn overlapping_tools_rejected_at_startup() {
    // 两个 server 配置同一个 stub 二进制（同名工具）→ 连接成功后重叠校验拒绝
    let bin = stub_bin().to_string_lossy().into_owned();
    let p = write_servers_json(
        "overlap",
        BTreeMap::from([
            ("stub-a", stdio_entry(vec![bin.clone()])),
            ("stub-b", stdio_entry(vec![bin])),
        ]),
    );
    let servers = parse_servers(&p).unwrap();
    let e = err_text(connect_servers(&servers).await);
    assert!(
        e.contains("get_state") && e.contains("拒绝启动"),
        "error: {e}"
    );
}

#[tokio::test]
async fn dead_server_fails_startup() {
    let p = write_servers_json(
        "dead",
        BTreeMap::from([(
            "dead",
            stdio_entry(vec![
                "/nonexistent/t32-mcp-bin".to_string(),
                "x".to_string(),
            ]),
        )]),
    );
    let servers = parse_servers(&p).unwrap();
    let e = err_text(connect_servers(&servers).await);
    // 消息须含 server 名 + 具体原因（接口：任一 server 连接失败 → Err 消息含名 + 原因）
    assert!(e.contains("dead") && e.contains("失败"), "error: {e}");
}

#[tokio::test]
async fn streamable_http_reports_unsupported_with_reason() {
    // mcp-http feature 当前离线不可启用（见 ledger ruling）：HTTP 配置必须给出
    // 显式错误而非静默/崩溃。
    let p = write_servers_json(
        "http",
        BTreeMap::from([(
            "h",
            json!({"transport": "streamable_http", "url": "http://127.0.0.1:8931/mcp"}),
        )]),
    );
    let servers = parse_servers(&p).unwrap();
    let e = err_text(connect_servers(&servers).await);
    assert!(
        e.contains("h") && (e.contains("streamable_http") || e.contains("http")),
        "error: {e}"
    );
}
