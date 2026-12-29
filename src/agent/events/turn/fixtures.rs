//! 回合编排测试的共享夹具（Backend Modularization Task 5：从
//! `agent/events/turn/tests.rs` 搬出，函数体逐字不变）。
//!
//! Task 5 给 `turn/tests.rs` 加了两条冻结文本测试后整文件超过 500 行门禁
//! （`tests/source_size.rs`），所以把夹具抽出来。`pub(crate)` 让同级的
//! `tests` 模块能用，但 `agent` 外部碰不到。

use super::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) static NEXT: AtomicU64 = AtomicU64::new(0);

/// 隔离 home + 隔离 `mcpServers.json`：「runtime 装配失败」这条分支的原因
/// 必须可复现，而不是取决于开发者机器上有没有装 broker。
/// 返回 `(home, core, 帧接收端)` —— 断言要看帧，所以通道必须交给测试。
pub(crate) fn tmp(tag: &str, config: Value, mcp: Value) -> (PathBuf, Arc<Core>, Frames) {
    let dir = std::env::temp_dir().join(format!(
        "t32-turn-{tag}-{}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join(".trace32-agent")).unwrap();
    std::fs::write(
        dir.join(".trace32-agent").join("config.json"),
        serde_json::to_string_pretty(&config).unwrap(),
    )
    .unwrap();
    std::fs::write(dir.join("mcpServers.json"), mcp.to_string()).unwrap();
    let cfg = crate::config::load(&|_| None, &dir, &dir).unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(4096);
    (dir, Arc::new(Core::new(cfg, tx)), Frames(rx))
}

/// 收帧消费者：`Core::publish` 走 `tx.try_send`，没有 receiver 时帧会被丢掉，
/// 所以每条断言都要有一个真把帧收进 `Vec` 的消费者。
pub(crate) struct Frames(tokio::sync::mpsc::Receiver<Value>);

impl Frames {
    /// 收到 `pred` 命中的帧为止。行数护栏防挂死：「等不到」必须是显式失败。
    pub(crate) async fn wait_for(&mut self, pred: impl Fn(&Value) -> bool, what: &str) -> Value {
        for _ in 0..MAX_FRAMES {
            let f = self
                .0
                .recv()
                .await
                .unwrap_or_else(|| panic!("等不到 {what}：帧通道已关闭"));
            if pred(&f) {
                return f;
            }
        }
        panic!("等不到 {what}：{MAX_FRAMES} 帧内未出现");
    }
}

pub(crate) const MAX_FRAMES: usize = 400;

pub(crate) fn frame_type(f: &Value) -> &str {
    f["frame"]["payload"]["type"].as_str().unwrap_or("")
}

pub(crate) fn part_of(f: &Value) -> Value {
    f["frame"]["payload"]["properties"]["part"].clone()
}

pub(crate) fn part_text(p: &Value) -> String {
    p["text"].as_str().unwrap_or("").to_string()
}

/// 一条会话 + 在飞回合令牌（`session_prompt` spawn 回合前的两个动作）。
pub(crate) fn open_session(core: &Arc<Core>, sid: &str) {
    core.session_ensure(sid, || crate::direct::shape::make_session(Some(sid), None));
    core.running_insert(sid, CancellationToken::new());
}

/// 配好模型的 config（`mcp` 段由调用方给，用来制造装配失败）。
pub(crate) fn cfg_with_mcp(mcp: Value) -> Value {
    json!({ "model": "probe", "mcp": mcp })
}

/// 空 mcp 配置：`connect_servers` 拿到空表 → 不连任何东西 → 装配成功。
pub(crate) fn empty_mcp() -> Value {
    json!({})
}

/// 装配失败：`mcpServers.json` 里一条 stdio server 指向不存在的二进制。
pub(crate) fn broken_mcp() -> Value {
    json!({ "bad": { "transport": "stdio", "command": ["/nonexistent/t32-broker"] } })
}
