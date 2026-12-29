//! F7：`connect_servers` 的失败路径必须关掉已经连上的 toolset。
//!
//! 函数文档承诺「any connection error aborts startup (previously connected
//! toolsets are closed)」。改前只有循环**后**的重叠校验遵守了它；循环里每个
//! `?`（`Error::Spawn` / `Error::Connect` / `Error::HttpUnsupported`）都直接
//! 返回，已 push 的 `McpToolset` 随 `Vec` 被 drop。
//!
//! **观测手段的诚实边界**：从外面观测「关没关」有两条常见路，都被堵住了 ——
//! - `connect_servers` 在错误路径上**不返回** toolset（返回 `Err`），外部拿不到
//!   那个对象；
//! - 「子进程消不消失」也观测不到差异：rmcp 3.12 的 `ChildWithCleanup` 有
//!   `Drop` impl，会 `tokio::spawn` 一个 kill（实测 2026-12-29，macOS：连上
//!   stub 后直接 `drop`，子进程同样消失）。所以 brief 的 F7 Impact 段那步
//!   「drop 会孤儿化 broker 子进程」的推断，在当前依赖版本上**不成立**。
//!
//! 所以断言落在 `registry::connect_servers_with` 的 `closed` 钩子上 —— 它记的
//! 是**本仓自己的控制流**（中止前 Vec 里有哪些 toolset），而不是第三方类型
//! 的行为。`close()` 与 `drop` 仍不等价（优雅关闭 vs 直接 kill、在飞任务的
//! 取消、toolset 标记 closed），文档的承诺因此依然值得遵守；依赖版本一变
//! （rmcp 去掉那个 Drop，或换 http transport）前提就翻。

use std::collections::BTreeMap;

use super::*;
use crate::adk::tool::Toolset;
use crate::mcp::config::{ServerConfig, Transport};

/// stub server 二进制（`tests/mcp_registry.rs` 用同一个）。缺失时现场构建。
fn stub_bin() -> std::path::PathBuf {
    let bin =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/examples/stub_mcp");
    if !bin.exists() {
        let status = std::process::Command::new(env!("CARGO"))
            .args(["build", "--offline", "--example", "stub_mcp"])
            .status()
            .expect("failed to run cargo");
        assert!(status.success(), "stub_mcp 示例构建失败");
    }
    bin
}

fn stdio(name: &str, command: Vec<String>) -> ServerConfig {
    ServerConfig {
        name: name.to_string(),
        transport: Transport::Stdio,
        command,
        url: None,
        env: BTreeMap::new(),
        headers: BTreeMap::new(),
    }
}

fn http(name: &str) -> ServerConfig {
    ServerConfig {
        name: name.to_string(),
        transport: Transport::StreamableHttp,
        command: Vec::new(),
        url: Some("http://127.0.0.1:8931/mcp".to_string()),
        env: BTreeMap::new(),
        headers: BTreeMap::new(),
    }
}

/// F7：第一个 server 连得上、第二个 fail-closed 时，**第一个必须被关**。
///
/// 三条断言一起才闭合：
/// 1. `connect_servers` 回 Err 且指名失败的 server（接口不变）；
/// 2. `closed` 钩子记下了那个已连上的 toolset —— 证明中止路径**确实**走了清理，
///    而不是像改前那样把 Vec 直接 drop 掉；
/// 3. 清理钩子本身对一个真连上的 toolset 生效（close 后 `tools()` 必失败），
///    证明它做的事是对的，不是空转。
#[tokio::test]
async fn abort_path_closes_previously_connected_toolsets() {
    let bin = stub_bin().to_string_lossy().into_owned();

    // 断言 1 + 2：中止路径关掉了已连上的 toolset。
    let mut closed: Option<Vec<String>> = None;
    let e = match connect_servers_with(
        &[stdio("ok-a", vec![bin.clone()]), http("bad-b")],
        &mut closed,
    )
    .await
    {
        Ok(ts) => {
            close_all(&ts).await;
            panic!("http 条目必须 fail-closed");
        }
        Err(e) => e.to_string(),
    };
    assert!(e.contains("bad-b"), "错误须指名失败的 server：{e}");
    assert!(e.contains("streamable_http"), "错误须说明原因：{e}");
    let closed = closed.unwrap_or_else(|| {
        panic!("中止路径没有记录任何被关的 toolset —— 清理钩子没挂上（F7 回归）")
    });
    assert_eq!(
        closed,
        vec!["ok-a".to_string()],
        "已连上的 ok-a 必须被关；实际记录 = {closed:?}"
    );

    // 断言 3：清理钩子对一个真连上的 toolset 确实生效。
    let mut toolsets = connect_servers(&[stdio("stub", vec![bin])]).await.unwrap();
    assert_eq!(toolsets.len(), 1);
    let ctx = Arc::new(SimpleToolContext::new("f7-test"));
    // `McpToolset` 是 clone 语义（内部 `Arc`），先留句柄再让钩子清空 Vec。
    let held = toolsets[0].clone();
    assert!(
        !held.tools(ctx.clone()).await.unwrap().is_empty(),
        "close 前必须列得到工具（否则下面的 closed 断言是空跑）"
    );
    close_on_abort(&mut toolsets).await;
    assert!(
        toolsets.is_empty(),
        "清理后 Vec 必须清空（防止调用方再拿它去用）"
    );
    let err = held
        .tools(ctx)
        .await
        .err()
        .expect("close 之后 tools() 必须失败");
    let text = err.to_string();
    assert!(
        text.contains("closed") || text.contains("close"),
        "close 后的错误应说明 toolset 已关：{text}"
    );
}

/// F7 的第二个失败臂：`Error::Spawn`（二进制不存在）同样要走清理。
///
/// 与 http 臂分开钉，因为两者的失败点不同：http 在**循环里直接 return**，
/// spawn 在 `?` 处冒泡。改前两个臂都不清理，现在共用同一个出口。
#[tokio::test]
async fn spawn_failure_also_closes_previously_connected_toolsets() {
    let bin = stub_bin().to_string_lossy().into_owned();
    let mut closed: Option<Vec<String>> = None;
    let e = match connect_servers_with(
        &[
            stdio("ok-a", vec![bin]),
            stdio(
                "dead-b",
                vec!["/nonexistent/t32-mcp-bin".to_string(), "x".to_string()],
            ),
        ],
        &mut closed,
    )
    .await
    {
        Ok(ts) => {
            close_all(&ts).await;
            panic!("不存在的二进制必须 fail-closed");
        }
        Err(e) => e.to_string(),
    };
    assert!(e.contains("dead-b"), "错误须指名失败的 server：{e}");
    assert_eq!(
        closed.as_deref(),
        Some(["ok-a".to_string()].as_slice()),
        "spawn 失败臂也必须关掉已连上的 ok-a；实际 = {closed:?}"
    );
}
